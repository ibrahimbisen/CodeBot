import type { BusyMessageMode, ServerSummary } from "@codebot/contracts/ipc";

/**
 * The busy message choice that goes with a send. A chat on another computer uses this computer's setting, so a
 * message sent while the agent answers queues (or steers) as in a local chat. A local send keeps the host setting.
 */
export function remoteBusyMessageMode(
  server: Pick<ServerSummary, "kind"> | undefined,
  mode: BusyMessageMode,
): { busyMessageMode?: BusyMessageMode } {
  return server?.kind === "remote" ? { busyMessageMode: mode } : {};
}
