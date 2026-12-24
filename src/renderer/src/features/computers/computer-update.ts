import type { HostUpdateStatus, ServerSummary } from "@codebot/contracts/ipc";
import { createStore } from "solid-js";
import { olderAppSide, serverCanAdminister } from "../servers/server-capabilities";
import { isThisComputer } from "./computers-model";

/** How often the row reads the update status of the other computer while it downloads. */
export const COMPUTER_UPDATE_POLL_MS = 2_000;
/** After this time without an answer the row stops to wait and shows the server state again. */
const COMPUTER_UPDATE_LIMIT_MS = 10 * 60_000;

/** What the row of another computer shows instead of its connection state. */
type ComputerUpdateStage = "updating" | "restarting";

export interface ComputerUpdate {
  /** The CodeBot version of that computer, when known. */
  version: string | null;
  /** The newest release is newer than that computer's version, and this user can update it. */
  canUpdate: boolean;
  /** This user can restart CodeBot on that computer. */
  canRestart: boolean;
  stage: ComputerUpdateStage | null;
  /** The download progress in percent while it downloads. */
  progress: number | null;
}

export type ComputerUpdateFailure =
  | { reason: "refused"; error: unknown }
  | { reason: "check" | "download" | "install" | "unknown" }
  /** That computer found no newer release: for example, a Linux server gets no new versions. */
  | { reason: "current" };

export const COMPUTER_UPDATE_FAILURES = {
  check: "server.update.status.checkFailed",
  download: "server.update.status.downloadFailed",
  install: "server.update.status.installFailed",
  unknown: "remoteDesktop.computers.update.failed",
} as const satisfies Record<Exclude<ComputerUpdateFailure["reason"], "refused" | "current">, string>;

export interface ComputerUpdateCalls {
  startUpdate: (mode: "now", serverId: string) => Promise<HostUpdateStatus>;
  getUpdateStatus: (serverId: string) => Promise<HostUpdateStatus>;
}

interface UpdateRun {
  /** The version that the computer updates to, when known. */
  target: string | null;
  stage: ComputerUpdateStage;
  progress: number | null;
  /** The computer went away (it quit to restart) after the update started. */
  wentAway: boolean;
}

const [runs, setRuns] = createStore<Record<string, UpdateRun | undefined>>({});
const timers = new Map<string, ReturnType<typeof setTimeout>>();
const limits = new Map<string, ReturnType<typeof setTimeout>>();

/** The CodeBot version of a computer: its host version, or this app's own version for this computer. */
function computerVersion(server: ServerSummary, ownVersion: string | null): string | null {
  if (isThisComputer(server)) return ownVersion;
  return server.compatibility?.hostAppVersion ?? null;
}

/** The newest release this app knows: the update it found, else its own version. */
export function newestVersion(status: { currentVersion: string; availableVersion: string | null } | null) {
  if (!status) return null;
  return status.availableVersion ?? status.currentVersion;
}

export function computerUpdate(
  server: ServerSummary,
  newest: string | null,
  ownVersion: string | null,
): ComputerUpdate {
  const version = computerVersion(server, ownVersion);
  const remote = !isThisComputer(server) && server.kind === "remote";
  const run = runs[server.id];
  const stage = updateStage(server, run);
  const online = server.state === "online";
  const older = version !== null && newest !== null && olderAppSide(newest, version) === "host";
  return {
    version,
    canUpdate: remote && online && stage === null && older && serverCanAdminister(server, "host-update-v1"),
    canRestart: remote && online && stage === null && serverCanAdminister(server, "host-restart-v1"),
    stage,
    progress: stage === "updating" ? (run?.progress ?? null) : null,
  };
}

function updateStage(server: ServerSummary, run: UpdateRun | undefined): ComputerUpdateStage | null {
  if (server.hostRestart?.state === "restarting") return "restarting";
  if (run) {
    if (server.state !== "online") return "restarting";
    return run.stage;
  }
  if (server.hostRestart?.state === "waiting") return "updating";
  return null;
}

function stopPolling(serverId: string): void {
  const timer = timers.get(serverId);
  if (timer !== undefined) clearTimeout(timer);
  timers.delete(serverId);
}

function endRun(serverId: string): void {
  stopPolling(serverId);
  clearTimeout(limits.get(serverId));
  limits.delete(serverId);
  setRuns((state) => {
    delete state[serverId];
  });
}

function changeRun(serverId: string, change: (run: UpdateRun) => void): void {
  setRuns((state) => {
    const run = state[serverId];
    if (run) change(run);
  });
}

function failureOf(status: HostUpdateStatus): ComputerUpdateFailure | null {
  if (status.restart !== null || status.phase === "installing" || status.phase === "up-to-date") return null;
  if (status.phase === "error" && status.errorCode === "check_failed") return { reason: "check" };
  if (status.phase === "error" && status.errorCode === "download_failed") return { reason: "download" };
  return { reason: status.phase === "ready" || status.errorCode === "install_failed" ? "install" : "unknown" };
}

/**
 * Asks the other computer to download the newest release and restart into it at once. The row shows "Updating…"
 * while it downloads and "Restarting…" while it restarts. `onFailed` gets the reason when that computer refuses the
 * start, finds no newer release or does not finish the update.
 */
export async function startComputerUpdate(
  server: ServerSummary,
  newest: string | null,
  calls: ComputerUpdateCalls,
  onFailed: (failure: ComputerUpdateFailure) => void,
): Promise<void> {
  const serverId = server.id;
  if (runs[serverId]) return;
  setRuns((state) => {
    state[serverId] = { target: newest, stage: "updating", progress: null, wentAway: false };
  });
  limits.set(
    serverId,
    setTimeout(() => endRun(serverId), COMPUTER_UPDATE_LIMIT_MS),
  );
  try {
    const status = await calls.startUpdate("now", serverId);
    follow(serverId, status, calls, onFailed);
  } catch (error) {
    endRun(serverId);
    onFailed({ reason: "refused", error });
  }
}

/** Failed status reads in a row that end the "Updating…" row with an error. */
const COMPUTER_UPDATE_MAX_FAILED_READS = 3;

function follow(
  serverId: string,
  status: HostUpdateStatus,
  calls: ComputerUpdateCalls,
  onFailed: (failure: ComputerUpdateFailure) => void,
  failedReads = 0,
): void {
  const run = runs[serverId];
  if (!run) return;
  const failure = failureOf(status);
  if (failure) {
    endRun(serverId);
    onFailed(failure);
    return;
  }
  if (status.phase === "up-to-date" && status.restart === null) {
    endRun(serverId);
    onFailed({ reason: "current" });
    return;
  }
  changeRun(serverId, (current) => {
    current.target = status.availableVersion ?? current.target;
    current.progress = status.phase === "downloading" ? status.progress : null;
    if (status.phase === "installing") current.stage = "restarting";
  });
  stopPolling(serverId);
  timers.set(
    serverId,
    setTimeout(() => {
      timers.delete(serverId);
      if (!runs[serverId] || runs[serverId]?.wentAway) return;
      calls.getUpdateStatus(serverId).then(
        (next) => follow(serverId, next, calls, onFailed),
        (error: unknown) => {
          const current = runs[serverId];
          // The computer can be restarting already: the row follows its connection state.
          if (!current || current.wentAway) return;
          if (current.stage !== "restarting" && failedReads + 1 >= COMPUTER_UPDATE_MAX_FAILED_READS) {
            endRun(serverId);
            onFailed({ reason: "refused", error });
            return;
          }
          // One failed read does not stop the row: the next poll can recover.
          follow(serverId, status, calls, onFailed, failedReads + 1);
        },
      );
    }, COMPUTER_UPDATE_POLL_MS),
  );
}

/**
 * Follows the connection state of the computers with an update run: a computer that went away and came back shows its
 * normal state again.
 */
export function followComputerUpdates(servers: readonly ServerSummary[]): void {
  for (const server of servers) {
    const run = runs[server.id];
    if (!run) continue;
    const away = server.state !== "online" || server.hostRestart?.state === "restarting";
    if (away) {
      if (!run.wentAway) {
        stopPolling(server.id);
        changeRun(server.id, (current) => {
          current.wentAway = true;
          current.stage = "restarting";
        });
      }
      continue;
    }
    // Back online: the row shows the version it came back with (and "Update" again if the install did not work).
    if (run.wentAway) endRun(server.id);
  }
  for (const serverId of Object.keys(runs)) {
    if (!servers.some((server) => server.id === serverId)) endRun(serverId);
  }
}

/** Test helper: forgets every run. */
export function resetComputerUpdates(): void {
  for (const serverId of Object.keys(runs)) endRun(serverId);
}
