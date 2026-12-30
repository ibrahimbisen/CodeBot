import { toast } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createEffect, createMemo, createSignal, createStore, onSettled, untrack } from "solid-js";
import { actionToast } from "../../action-toast";
import { useComputerUsage } from "../../computer-usage-preference";
import { usePlatform } from "../../platform";
import { useAdvancedFeatures } from "../advanced/advanced-features-context";
import { useAgents } from "../agents/agents-context";
import { useRemoteDesktop } from "../remote-desktop/remote-desktop-context";
import { remoteStreamSettings } from "../remote-desktop/remote-stream-preference";
import { isGuestChatServer } from "../servers/server-capabilities";
import { useServerSettings } from "../servers/server-settings";
import { useServers } from "../servers/servers-context";
import { useUpdates } from "../updates/updates-context";
import { createPageHeaderFrame } from "../window/page-header-frame";
import { useWindowPage } from "../window/window-page-context";
import { ComputersPageView } from "./ComputersPageView";
import { COMPUTER_UPDATE_FAILURES, computerUpdate, newestVersion, startComputerUpdate } from "./computer-update";
import { type ComputerUsageReading, computersToMeasure, computerUsageState } from "./computer-usage-model";
import {
  COMPUTER_STATS_REFRESH_MS,
  type ComputerPlatform,
  type ComputerReading,
  type ComputerRow,
  computerAdvancedFeaturesReadable,
  computerSettings,
  computerStats,
  computerStatsReadable,
  computersToAsk,
  isThisComputer,
  orderComputers,
  remoteDesktopBlock,
} from "./computers-model";
import { computersPort } from "./computers-port";

const READING_TIMEOUT_MS = 20_000;

function withTimeout<T>(promise: Promise<T>): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = window.setTimeout(() => reject(new Error("timeout")), READING_TIMEOUT_MS);
    promise.then(
      (value) => {
        window.clearTimeout(timer);
        resolve(value);
      },
      (error: unknown) => {
        window.clearTimeout(timer);
        reject(error);
      },
    );
  });
}

export function ComputersPage(): JSX.Element {
  const { t, errorMessage } = useText();
  const platform = usePlatform();
  const windowPage = useWindowPage();
  const advanced = useAdvancedFeatures();
  const { agentList } = useAgents();
  const { servers, activeServer, refreshServers, setServerUsageHandoff } = useServers();
  const {
    openRemoteDesktopWorkspace,
    openRemoteDesktopWindow,
    remoteDesktopConnectingServerId,
    changeRemoteStreamSettings,
  } = useRemoteDesktop();
  const { openServerSettings, requestLeaveServer, requestRestartServer } = useServerSettings();
  const updates = useUpdates();
  const headerFrame = createPageHeaderFrame();
  const [readings, setReadings] = createStore<Record<string, ComputerReading>>({});
  const [usages, setUsages] = createStore<Record<string, ComputerUsageReading>>({});
  const usageShown = useComputerUsage();
  const pendingUsages = new Set<string>();
  const [remoteDesktopAllowed, setRemoteDesktopAllowed] = createStore<Record<string, boolean>>({});
  const [turningOn, setTurningOn] = createSignal(false);
  const [checking, setChecking] = createSignal(false);
  const pending = new Map<string, Promise<void>>();
  // Failed readings in a row, per computer. Old bars stay for a few failures only, then the row says the read failed.
  const failures = new Map<string, number>();
  const usageFailures = new Map<string, number>();
  const FAILURES_BEFORE_UNAVAILABLE = 3;
  let lastRefreshAt = 0;

  const remoteDesktopOn = () => !platform.landingPreview && advanced.enabled("remoteDesktop");
  const localPlatform = (): ComputerPlatform | null => platform.appInfo()?.platform ?? null;
  const readableIds = createMemo(() =>
    servers()
      .filter(computerStatsReadable)
      .map((server) => server.id),
  );

  const usageIds = createMemo(() => computersToMeasure(servers(), usageShown()));

  function readUsage(serverId: string): void {
    if (pendingUsages.has(serverId)) return;
    pendingUsages.add(serverId);
    void withTimeout(computersPort().storage.getComputerUsage(serverId))
      .then(
        (usage) => usage ?? "none",
        () => null,
      )
      .then((next) => {
        pendingUsages.delete(serverId);
        const failed = next === null ? (usageFailures.get(serverId) ?? 0) + 1 : 0;
        usageFailures.set(serverId, failed);
        if (next === null && failed < FAILURES_BEFORE_UNAVAILABLE) return;
        setUsages((state) => {
          state[serverId] = next ?? "none";
        });
      });
  }

  function read(serverId: string): Promise<void> {
    const running = pending.get(serverId);
    if (running) return running;
    const reading = withTimeout(computersPort().storage.getMachineMetrics(serverId))
      .then(
        (metrics) => metrics ?? "unsupported",
        () => "failed" as const,
      )
      .then((next: ComputerReading) => {
        pending.delete(serverId);
        const failed = next === "failed" ? (failures.get(serverId) ?? 0) + 1 : 0;
        if (failed > 0) failures.set(serverId, failed);
        else failures.delete(serverId);
        setReadings((state) => {
          // A failed reading keeps the last bars for a few tries (the next one comes in a few seconds), then drops them.
          const last = state[serverId];
          if (
            next !== "failed" ||
            last === undefined ||
            typeof last === "string" ||
            failed >= FAILURES_BEFORE_UNAVAILABLE
          ) {
            state[serverId] = next;
          }
        });
      });
    pending.set(serverId, reading);
    return reading;
  }

  function refresh(): void {
    if (document.hidden) return;
    lastRefreshAt = Date.now();
    for (const serverId of untrack(readableIds)) void read(serverId);
    for (const serverId of untrack(usageIds)) readUsage(serverId);
  }

  async function askAgain(unreachable: boolean): Promise<void> {
    const asked = computersToAsk(
      untrack(servers).filter((server) => !isGuestChatServer(server)),
      unreachable,
    );
    await Promise.all(
      asked.map((server) =>
        computersPort()
          .servers.retryConnection(server.id)
          .catch(() => undefined),
      ),
    );
  }

  async function checkAgain(): Promise<void> {
    if (checking()) return;
    setChecking(true);
    try {
      const port = computersPort();
      await port.auth.refreshServers().catch(() => undefined);
      await askAgain(true);
      await refreshServers();
      lastRefreshAt = Date.now();
      await Promise.all(untrack(readableIds).map(read));
    } finally {
      setChecking(false);
    }
  }

  createEffect(readableIds, (ids) => {
    for (const serverId of ids) if (untrack(() => readings[serverId]) === undefined) void read(serverId);
  });

  createEffect(usageIds, (ids) => {
    if (document.hidden) return;
    for (const serverId of ids) readUsage(serverId);
  });

  onSettled(() => {
    refresh();
    void askAgain(false);
    const refreshWhenDue = () => {
      if (Date.now() - lastRefreshAt >= COMPUTER_STATS_REFRESH_MS / 2) refresh();
    };
    const timer = window.setInterval(refreshWhenDue, COMPUTER_STATS_REFRESH_MS);
    document.addEventListener("visibilitychange", refreshWhenDue);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", refreshWhenDue);
    };
  });

  const ownVersion = () => platform.appInfo()?.version ?? updates.status().currentVersion ?? null;
  const newest = () => newestVersion(updates.status());

  function updateComputer(serverId: string): void {
    const server = untrack(servers).find((item) => item.id === serverId);
    if (!server) return;
    const { name } = server;
    void startComputerUpdate(server, untrack(newest), computersPort().hostAdmin, (failure) => {
      if (failure.reason === "current") toast.info(t("server.update.status.upToDate", { name }));
      else if (failure.reason === "refused")
        actionToast.error(errorMessage(failure.error, t("remoteDesktop.computers.update.failed", { name })));
      else actionToast.error(t(COMPUTER_UPDATE_FAILURES[failure.reason], { name }));
    });
  }

  const computers = createMemo((): ComputerRow[] =>
    orderComputers(
      servers()
        .filter((server) => !isGuestChatServer(server))
        .map((server) => {
          const thisComputer = isThisComputer(server);
          return {
            server,
            thisComputer,
            platform: thisComputer ? localPlatform() : (server.platform ?? null),
            stats: computerStats(server, readings[server.id]),
            usage: computerUsageState(server, usageShown(), usages[server.id]),
            block: remoteDesktopBlock(server, remoteDesktopOn()),
            settings: computerSettings(server, remoteDesktopAllowed[server.id], remoteDesktopOn()),
            update: computerUpdate(server, newest(), ownVersion()),
          };
        }),
    ),
  );

  function loadSettings(serverId: string): void {
    const server = untrack(servers).find((item) => item.id === serverId);
    if (!server || !computerAdvancedFeaturesReadable(server)) return;
    computersPort()
      .hostAdmin.getAdvancedFeatures(serverId)
      .then(
        (settings) =>
          setRemoteDesktopAllowed((state) => {
            state[serverId] = settings.remoteDesktop;
          }),
        () => undefined,
      );
  }

  async function turnOn(): Promise<void> {
    setTurningOn(true);
    try {
      await advanced.change("remoteDesktop", true);
    } catch (error) {
      actionToast.error(errorMessage(error, t("advanced.saveFailed")));
    } finally {
      setTurningOn(false);
    }
  }

  async function rename(serverId: string, serverName: string): Promise<void> {
    const server = untrack(servers).find((item) => item.id === serverId);
    if (!server) return;
    if (server.kind === "local") await computersPort().host.updateIdentity({ serverName });
    else await computersPort().hostAdmin.updateIdentity({ serverName }, serverId);
    await refreshServers();
  }

  async function allowRemoteDesktop(serverId: string, enabled: boolean): Promise<void> {
    try {
      if (untrack(activeServer)?.id === serverId) {
        await advanced.change("remoteDesktop", enabled);
        setRemoteDesktopAllowed((state) => {
          state[serverId] = enabled;
        });
        return;
      }
      const settings = await computersPort().hostAdmin.setAdvancedFeature(
        { feature: "remoteDesktop", enabled },
        serverId,
      );
      setRemoteDesktopAllowed((state) => {
        state[serverId] = settings.remoteDesktop;
      });
    } catch (error) {
      actionToast.error(errorMessage(error, t("remoteDesktop.computers.settings.saveFailed")));
    }
  }

  return (
    <ComputersPageView
      computers={computers()}
      remoteDesktopOn={remoteDesktopOn()}
      canTurnOn={advanced.canChange()}
      turningOn={turningOn()}
      checking={checking()}
      onCheckAgain={() => void checkAgain()}
      opening={remoteDesktopConnectingServerId()}
      frame={headerFrame()}
      agentPicture={(serverId, agentId) =>
        serverId === activeServer()?.id ? (agentList().find((agent) => agent.id === agentId)?.avatarUrl ?? null) : null
      }
      onBack={windowPage.closeComputers}
      onOpen={(serverId, trigger) => void openRemoteDesktopWorkspace(serverId, trigger)}
      onOpenWindow={openRemoteDesktopWindow ? (serverId) => void openRemoteDesktopWindow(serverId) : undefined}
      onTurnOn={() => void turnOn()}
      onUsageHandoff={(serverId, on) =>
        void setServerUsageHandoff(serverId, on).catch((error: unknown) =>
          actionToast.error(errorMessage(error, t("advanced.saveFailed"))),
        )
      }
      onSettingsOpen={loadSettings}
      onRename={rename}
      onRemoteDesktopAllowed={(serverId, on) => void allowRemoteDesktop(serverId, on)}
      streamSettings={remoteStreamSettings}
      onStreamSettings={(serverId, settings) => void changeRemoteStreamSettings(serverId, settings)}
      onOpenSettings={(serverId, trigger) => openServerSettings(serverId, trigger)}
      onRemove={(serverId, trigger) => requestLeaveServer(serverId, trigger)}
      onUpdate={updateComputer}
      onRestart={(serverId, trigger) => requestRestartServer(serverId, trigger)}
    />
  );
}
