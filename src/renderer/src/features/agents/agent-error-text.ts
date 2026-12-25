import { agentProviderName, isAgentProvider } from "@codebot/contracts/ipc";
import { matchingSourceKeys } from "@codebot/i18n";
import { sourceText } from "@codebot/i18n/source";
import { redactText } from "@codebot/logging";
import { currentText } from "@codebot/ui/text";
import { folderAccessError } from "./folder-access";

const RETRY_NOTICE_KEYS: ReadonlySet<string> = new Set([
  "error.backend.providerRetrying",
  "error.backend.providerRetryingLargeContext",
  "error.backend.providerModelAtCapacity",
  "error.backend.turnStartUnconfirmed",
  "status.provider.claudeCloudFilesDownloading",
]);

const QUIET_NOTE_KEYS: ReadonlySet<string> = new Set([
  ...RETRY_NOTICE_KEYS,
  "status.provider.claudeCloudFilesSkipped",
  "status.provider.claudeBackgroundWorkStopped",
]);

const CLOUD_FILE_KEYS: ReadonlySet<string> = new Set([
  "error.provider.claudeCloudFiles",
  "status.provider.claudeCloudFilesDownloading",
  "status.provider.claudeCloudFilesSkipped",
]);

export function isRetryNotice(message: string): boolean {
  return hasSourceKey(message, RETRY_NOTICE_KEYS);
}

export function isQuietNote(message: string): boolean {
  return hasSourceKey(message, QUIET_NOTE_KEYS);
}

export function isCloudFilesError(message: string | null | undefined): boolean {
  return Boolean(message) && matchingSourceKeys(message?.trim() ?? "").includes("error.provider.claudeCloudFiles");
}

function hasSourceKey(message: string, keys: ReadonlySet<string>): boolean {
  return matchingSourceKeys(message.trim()).some((sourceKey) => keys.has(sourceKey));
}

export function createTurnErrorBanners() {
  const retryNotices = new Map<string, string>();
  const errors = new Map<string, string>();
  const errorsBeforeTurn = new Map<string, string>();
  return {
    noteError(key: string, message: string, readable: string): void {
      errors.set(key, readable);
      errorsBeforeTurn.delete(key);
      if (isRetryNotice(message)) retryNotices.set(key, readable);
      else retryNotices.delete(key);
    },
    noteTurnStarted(key: string): void {
      const error = errors.get(key);
      if (error !== undefined) errorsBeforeTurn.set(key, error);
    },
    clearAfterOutput<Run extends { message: string }>(
      key: string,
      setErrors: BannerUpdate<string>,
      setRuns: BannerUpdate<Run>,
    ): void {
      const notice = retryNotices.get(key);
      if (notice === undefined) return;
      retryNotices.delete(key);
      if (errors.get(key) === notice) errors.delete(key);
      setErrors((current) => (current[key] === notice ? withoutBanner(current, key) : current));
      setRuns((current) => (current[key]?.message === notice ? withoutBanner(current, key) : current));
    },
    clearAtTurnEnd<Run extends { message: string }>(
      key: string,
      newerTurnSucceeded: boolean,
      setErrors: BannerUpdate<string>,
      setRuns: BannerUpdate<Run>,
    ): void {
      const stale = new Set<string>();
      const notice = retryNotices.get(key);
      if (notice !== undefined) stale.add(notice);
      retryNotices.delete(key);
      const earlierError = newerTurnSucceeded ? errorsBeforeTurn.get(key) : undefined;
      if (earlierError !== undefined) {
        stale.add(earlierError);
        errorsBeforeTurn.delete(key);
        if (errors.get(key) === earlierError) errors.delete(key);
      }
      if (stale.size === 0) return;
      setErrors((current) => (stale.has(current[key] ?? "") ? withoutBanner(current, key) : current));
      setRuns((current) => (stale.has(current[key]?.message ?? "") ? withoutBanner(current, key) : current));
    },
  };
}

type BannerUpdate<T> = (update: (current: Record<string, T>) => Record<string, T>) => unknown;

function withoutBanner<T>(banners: Record<string, T>, key: string): Record<string, T> {
  const { [key]: _removed, ...rest } = banners;
  return rest;
}

const ERROR_DESCRIPTION_LIMIT = 300;
const ERROR_DETAILS_LIMIT = 2_000;
const ERROR_TOAST_DEDUPE_MS = 30_000;
const lastErrorToastAt = new Map<string, number>();

export function remoteAgentError(message: string): string {
  return matchingSourceKeys(message.trim()).includes("error.provider.opencodeOutputLimitEndpoint")
    ? sourceText("error.provider.opencodeOutputLimit")
    : message;
}

export function readableAgentError(message: string): string {
  const { t, errorMessage } = currentText();
  // The folder texts name a path and the fix; the generic copy of a file permission error would hide both.
  if (folderAccessError(message) || hasSourceKey(message, CLOUD_FILE_KEYS)) return message.trim();
  const readable = errorMessage(message, t("agent.error.continueFailed"));
  if (readable.length <= ERROR_DESCRIPTION_LIMIT) return readable;
  return `${readable.slice(0, ERROR_DESCRIPTION_LIMIT - 1).trimEnd()}…`;
}

export function agentErrorDetails(message: string, readable: string): string | null {
  const { t } = currentText();
  const raw = message.trim();
  if (!raw || readable !== t("agent.error.continueFailed")) return null;
  return redactText(raw).slice(0, ERROR_DETAILS_LIMIT);
}

export function providerErrorTitle(code: string): string {
  const { t } = currentText();
  const provider = code.split("_", 1)[0];
  return isAgentProvider(provider)
    ? t("agent.error.providerNamed", { provider: agentProviderName(provider) })
    : t("agent.error.provider");
}

export function claimErrorToast(text: string): boolean {
  const now = Date.now();
  if ((lastErrorToastAt.get(text) ?? 0) + ERROR_TOAST_DEDUPE_MS >= now) return false;
  lastErrorToastAt.set(text, now);
  return true;
}
