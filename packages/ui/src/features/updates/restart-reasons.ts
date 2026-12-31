import type { AppFormat, AppTextKey, AppTranslate } from "@codebot/i18n";

const RESTART_REASON_LABELS: Record<string, AppTextKey> = {
  "agent-turn": "server.update.reason.agentTurn",
  "queued-delivery": "server.update.reason.queuedDelivery",
  "drain-task": "server.update.reason.drainTask",
  "routine-run": "server.update.reason.routineRun",
  "channel-work": "server.update.reason.channelWork",
  "provider-process": "server.update.reason.providerProcess",
  "remote-desktop": "server.update.reason.remoteDesktop",
  "browser-view": "server.update.reason.browserView",
  "file-transfer": "server.update.reason.fileTransfer",
  "browser-control": "server.update.reason.browserControl",
  voice: "server.update.reason.voice",
  terminal: "server.update.reason.terminal",
  "update-operation": "server.update.reason.updateOperation",
  initialization: "server.update.reason.initialization",
};

export function restartReasonKey(reason: string): AppTextKey {
  return RESTART_REASON_LABELS[reason] ?? "server.update.reason.other";
}

/**
 * The text of a scheduled update restart: what happens, and for a restart when idle the work that it waits for. So the
 * user sees why an automatic update does not install, and can restart from the update settings.
 */
export function scheduledRestartText(
  restart: { mode: "when-idle" | "now"; waitingFor: readonly string[] },
  text: { t: AppTranslate; list: AppFormat["list"] },
): string {
  if (restart.mode === "now") return text.t("update.scheduled.now");
  const idle = text.t("update.scheduled.whenIdle");
  if (restart.waitingFor.length === 0) return idle;
  const reasons = text.list(restart.waitingFor.map((reason) => text.t(restartReasonKey(reason))));
  return `${idle} ${text.t("update.idleRestart.waitingFor", { reasons })}`;
}
