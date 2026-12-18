import type { ServerSummary } from "@codebot/contracts/ipc";
import { createEffect, createMemo, createSignal } from "solid-js";

/** A server that is offline, with no failed try on record, turns gray only after this time. */
export const SERVER_UNREACHABLE_GRACE_MS = 10_000;

export type ServerReachabilityInput = Pick<ServerSummary, "kind" | "state" | "thisComputer" | "issue">;

function isRemote(server: ServerReachabilityInput): boolean {
  return server.kind === "remote" && !server.thisComputer;
}

/** A connection try failed: the main process recorded that the host cannot be reached. */
function hasFailedTry(server: ServerReachabilityInput): boolean {
  return server.issue?.code === "network_unavailable";
}

/** True while the server is offline and no try has failed yet: wait for the grace time. */
export function isServerWaitingForGrace(server: ServerReachabilityInput): boolean {
  return isRemote(server) && server.state === "offline" && !hasFailedTry(server);
}

/**
 * Gray when a try failed (offline, or connecting again after the failure), or when the server
 * stayed offline for the grace time. Never for this computer, for "online", or for an "error" or
 * "incompatible" server (it answers, so it is reachable).
 */
export function isServerUnreachable(server: ServerReachabilityInput, graceOver: boolean): boolean {
  if (!isRemote(server)) return false;
  if (server.state === "offline") return hasFailedTry(server) || graceOver;
  if (server.state === "connecting") return hasFailedTry(server);
  return false;
}

/** Reactive version: starts the grace timer when the server goes offline and stops it when the state changes. */
export function createServerUnreachable(server: () => ServerReachabilityInput): () => boolean {
  const [graceOver, setGraceOver] = createSignal(false);
  const waiting = createMemo(() => isServerWaitingForGrace(server()));
  createEffect(waiting, (isWaiting) => {
    if (!isWaiting) {
      setGraceOver(false);
      return;
    }
    const timer = setTimeout(() => setGraceOver(true), SERVER_UNREACHABLE_GRACE_MS);
    return () => clearTimeout(timer);
  });
  return () => isServerUnreachable(server(), graceOver());
}
