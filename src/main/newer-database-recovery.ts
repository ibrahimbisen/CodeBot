import { existsSync } from "node:fs";
import { join } from "node:path";
import type { UpdateStatus } from "@codebot/contracts/ipc";
import { isNewerRelease, isValidSemver } from "@codebot/contracts/release-version";
import type { AppTranslate } from "@codebot/i18n";
import { createCodeBotLogger, toLogValue } from "@codebot/logging";
import { Effect } from "effect";
import { app, type BrowserWindow, dialog, shell } from "electron";
import { runCauseEffect } from "../backend/effect-boundary";
import { hasDownloadSource, openDownload, openUpdateFolder, updateFolderUrl } from "./download-url";
import { UPDATE_HANDOVER_FILE } from "./update-install-guard";
import { readUpdatePreference, UPDATE_PREFERENCE_FILE } from "./update-preference-store";
import {
  electronUpdaterCacheDirectory,
  isNixStoreInstall,
  loadElectronUpdater,
  supportsInstalledUpdates,
  UPDATE_INSTALL_TIMEOUT_MS,
  UpdateService,
} from "./update-service";
import { listSiblingCodeBotInstances } from "./update-sibling-instances";

const logger = createCodeBotLogger("update");
const STALLED_INSTALL_DIALOG_MS = 10 * 60_000;
const GUIDE_URL =
  "https://github.com/ibrahimbisen/CodeBot/blob/main/docs/TROUBLESHOOTING.md#codebot-says-a-newer-version-saved-your-data";

interface NewerDatabaseRecoveryOptions {
  window: BrowserWindow | null;
  translate: AppTranslate;
  beforeInstall: (deadlineMs: number) => Promise<void>;
  loopVersion: string | null;
}

export async function recoverFromNewerDatabase(options: NewerDatabaseRecoveryOptions): Promise<void> {
  const loopVersion =
    options.loopVersion && isNewerRelease(options.loopVersion, app.getVersion()) ? options.loopVersion : null;
  const updater = await createRecoveryUpdater(options.beforeInstall);
  if (updater) {
    const progress = new AbortController();
    const quit = { chosen: false };
    void showUpdating(options, progress.signal, quit);
    await installLatest(updater, quit, loopVersion);
    progress.abort();
    if (quit.chosen) return;
    await Effect.runPromise(updater.stop());
  }
  if (loopVersion) {
    logger.warn(
      `An older CodeBot started over newer data, and CodeBot ${loopVersion} did not start. Not installing it.`,
    );
    await showLatestDidNotStart(options.translate, loopVersion);
  } else {
    await showUpdateRequired(options.translate);
  }
  app.quit();
}

async function createRecoveryUpdater(
  beforeInstall: NewerDatabaseRecoveryOptions["beforeInstall"],
): Promise<UpdateService | null> {
  const currentVersion = app.getVersion();
  const feedUrl = updateFolderUrl();
  if (
    !app.isPackaged ||
    isNixStoreInstall() ||
    !supportsInstalledUpdates(process.platform) ||
    !existsSync(join(process.resourcesPath, "app-update.yml")) ||
    !isValidSemver(currentVersion) ||
    feedUrl === null
  ) {
    return null;
  }
  const preference = await runCauseEffect(
    readUpdatePreference(join(app.getPath("userData"), UPDATE_PREFERENCE_FILE)),
  ).catch(() => null);
  if (!preference?.autoDownload) return null;
  const adapter = await loadElectronUpdater();
  if (!adapter) return null;
  adapter.setFeedURL?.({ provider: "generic", url: feedUrl });
  return new UpdateService(adapter, {
    currentVersion,
    enabled: true,
    autoDownload: true,
    beforeInstall: () => beforeInstall(UPDATE_INSTALL_TIMEOUT_MS + STALLED_INSTALL_DIALOG_MS),
    checkSiblingInstances: () =>
      listSiblingCodeBotInstances({
        executablePath: app.getPath("exe"),
        currentPid: process.pid,
        platform: process.platform,
      }),
    ...(typeof process.getuid === "function" ? { currentUid: process.getuid() } : {}),
    platform: process.platform,
    logDirectory: join(app.getPath("userData"), "logs", "update"),
    appImagePath: process.env.APPIMAGE?.trim() || undefined,
    ...(process.platform === "darwin" ? { handoverPath: join(app.getPath("userData"), UPDATE_HANDOVER_FILE) } : {}),
    updaterCacheDirectory: electronUpdaterCacheDirectory(),
  });
}

function nextPhase(updater: UpdateService, phases: readonly UpdateStatus["phase"][]) {
  let cancel = () => {};
  const status = new Promise<UpdateStatus>((resolve) => {
    const listener = (next: UpdateStatus) => {
      if (!phases.includes(next.phase)) return;
      cancel();
      resolve(next);
    };
    cancel = () => updater.off("status", listener);
    updater.on("status", listener);
  });
  return { status, cancel };
}

async function installLatest(
  updater: UpdateService,
  quit: { readonly chosen: boolean },
  loopVersion: string | null,
): Promise<void> {
  updater.start(false);
  const downloaded = nextPhase(updater, ["ready", "up-to-date", "unsupported", "error"]);
  const checked = await Effect.runPromise(updater.checkForUpdates());
  logger.info(`An older CodeBot started over newer data. Update check: ${checked.phase}.`);
  if (checked.phase !== "available" && checked.phase !== "downloading" && checked.phase !== "ready") {
    downloaded.cancel();
    return;
  }
  const startsAgain = (version: string | null) =>
    !loopVersion || (version !== null && isNewerRelease(version, loopVersion));
  if (checked.availableVersion !== null && !startsAgain(checked.availableVersion)) {
    downloaded.cancel();
    return;
  }
  const outcome = checked.phase === "ready" ? checked : await downloaded.status;
  downloaded.cancel();
  if (outcome.phase !== "ready" || quit.chosen) return;
  if (!startsAgain(outcome.availableVersion ?? checked.availableVersion)) return;
  const installFailed = nextPhase(updater, ["error"]);
  try {
    await Effect.runPromise(updater.installUpdate());
  } catch (error) {
    installFailed.cancel();
    logger.error("The update over newer data did not install:", toLogValue(error));
    return;
  }
  await installFailed.status;
}

async function showUpdating(
  options: NewerDatabaseRecoveryOptions,
  signal: AbortSignal,
  quit: { chosen: boolean },
): Promise<void> {
  const { window, translate } = options;
  const box = {
    type: "info" as const,
    message: translate("startup.newerDataUpdatingTitle"),
    detail: translate("startup.newerDataUpdatingBody"),
    buttons: [translate("startup.newerDataQuit")],
    signal,
  };
  if (process.platform === "darwin") {
    if (!window || window.isDestroyed()) return;
    window.show();
    await dialog.showMessageBox(window, box);
  } else {
    await dialog.showMessageBox(box);
  }
  if (signal.aborted) return;
  quit.chosen = true;
  app.quit();
}

interface RecoveryLink {
  label: string;
  open: () => Promise<unknown>;
}

async function showRecoveryLinks(message: string, detail: string, links: RecoveryLink[], quit: string): Promise<void> {
  const { response } = await dialog.showMessageBox({
    type: "warning",
    message,
    detail,
    buttons: [...links.map((link) => link.label), quit],
    defaultId: 0,
    cancelId: links.length,
  });
  await links[response]?.open();
}

function guideLink(translate: AppTranslate): RecoveryLink {
  return { label: translate("startup.newerDataGuide"), open: () => shell.openExternal(GUIDE_URL) };
}

async function showUpdateRequired(translate: AppTranslate): Promise<void> {
  const download = { label: translate("startup.newerDataDownload"), open: () => openDownload() };
  await showRecoveryLinks(
    translate("startup.newerDataTitle"),
    translate("startup.newerDataBody", { version: app.getVersion() }),
    [...(hasDownloadSource() ? [download] : []), guideLink(translate)],
    translate("startup.newerDataQuit"),
  );
}

async function showLatestDidNotStart(translate: AppTranslate, loopVersion: string): Promise<void> {
  const releases = { label: translate("startup.newerDataReleases"), open: () => openUpdateFolder() };
  await showRecoveryLinks(
    translate("startup.newerDataLoopTitle"),
    translate("startup.newerDataLoopBody", { version: app.getVersion(), loopVersion }),
    [...(hasDownloadSource() ? [releases] : []), guideLink(translate)],
    translate("startup.newerDataQuit"),
  );
}
