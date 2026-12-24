import type { ServerSummary } from "@codebot/contracts/ipc";

/**
 * Why the remote desktop connects again: the other computer restarts CodeBot to update (`update`) or only restarts it
 * (`restart`), or the connection dropped (`drop`).
 */
export type RemoteDesktopReconnectReason = "update" | "restart" | "drop";

export interface RemoteDesktopReconnect {
  serverId: string;
  reason: RemoteDesktopReconnectReason;
  /** When the connection was lost (ms). */
  since: number;
  /** The attempts made so far. */
  attempt: number;
}

/** The waits between the attempts; the last one repeats. */
const RECONNECT_DELAYS_MS = [1_000, 2_000, 4_000, 8_000, 15_000] as const;
/** How long the viewer tries to connect again after a dropped connection. */
export const RECONNECT_LIMIT_MS = 2 * 60_000;
/** A restart for an update can take longer (install, start, sign-in, then serving again). */
export const RESTART_RECONNECT_LIMIT_MS = 3 * 60_000;

/** The longest that one attempt and its wait count. A longer gap is a sleep of this computer. */
const RECONNECT_STEP_LIMIT_MS = 45_000;

/** The time of one attempt and its wait that counts for the limit: a sleep of this computer does not use it up. */
export function reconnectStep(elapsed: number): number {
  return Math.min(Math.max(elapsed, 0), RECONNECT_STEP_LIMIT_MS);
}

export function reconnectDelay(attempt: number): number {
  return RECONNECT_DELAYS_MS[Math.min(attempt, RECONNECT_DELAYS_MS.length - 1)] ?? 15_000;
}

export function reconnectLimit(reason: RemoteDesktopReconnectReason): number {
  return reason === "drop" ? RECONNECT_LIMIT_MS : RESTART_RECONNECT_LIMIT_MS;
}

/** The reason that the server's restart event gives, else `fallback`. */
export function reconnectReason(
  server: ServerSummary | undefined,
  fallback: RemoteDesktopReconnectReason,
): RemoteDesktopReconnectReason {
  const restart = server?.hostRestart;
  if (!restart) return fallback;
  return restart.version ? "update" : fallback === "update" ? "update" : "restart";
}

/** The other computer cannot take a new session now: it is offline or restarting. */
export function serverAway(server: ServerSummary | undefined): boolean {
  return server?.state !== "online" || server.hostRestart?.state === "restarting";
}
