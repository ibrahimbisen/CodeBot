// Adapter for the Rust workspace services (crate codebot-workspace): file explorer, git, file watching,
// the project file map and local server processes. Off unless CODEBOT_RUST_WORKSPACE is set.
//
//   CODEBOT_RUST_CORE=1 CODEBOT_RUST_WORKSPACE=1   (the sidecar must run: see flags.ts)
//
// Wiring (done by the app entry, not here):
//   const explorer = withRustExplorer(createDesktopExplorer(agents), client, { folders, gitSearchPath });
//
// Rust cannot read the agent list, so every request carries `folders` (the agent's working directory and extra
// folders, the same list `explorerScopeFolders` gives the TypeScript service) and `searchPath` (PATH for git).
import type {
  ExplorerChange,
  ExplorerCreateInput,
  ExplorerDirectory,
  ExplorerEntry,
  ExplorerFile,
  ExplorerGitActionInput,
  ExplorerGitActionPlan,
  ExplorerGitActionResult,
  ExplorerGitActionRunInput,
  ExplorerGitCommitFiles,
  ExplorerGitCommitInput,
  ExplorerGitDiff,
  ExplorerGitDiffInput,
  ExplorerGitLog,
  ExplorerGitLogInput,
  ExplorerGitStatus,
  ExplorerGitStatusInput,
  ExplorerListInput,
  ExplorerPathInput,
  ExplorerRenameInput,
  ExplorerRoots,
  ExplorerScope,
  ExplorerWatchInput,
  ExplorerWriteInput,
  ExplorerWriteResult,
} from "@codebot/contracts/ipc";
import type { ExplorerService } from "../explorer/explorer-service";
import { type RustBridgeClient, RustBridgeRpcError, RustBridgeUnavailableError } from "./client";

const TRUE_VALUES = new Set(["1", "true", "on", "yes"]);

/** Off by default. */
export function rustWorkspaceEnabled(env: Readonly<Record<string, string | undefined>> = process.env): boolean {
  return TRUE_VALUES.has((env.CODEBOT_RUST_WORKSPACE ?? "").trim().toLowerCase());
}

export type WorkspaceRpc = Pick<RustBridgeClient, "request" | "onEvent">;

export interface RustExplorerDependencies {
  /** Folders of a scope (`explorerScopeFolders`). May throw when the agent is unknown. */
  folders: (scope: ExplorerScope) => readonly string[];
  /** PATH used to find git (`agentLaunchPath`). */
  gitSearchPath?: () => Promise<string | null>;
  /** Id this process uses as a watch subscriber. The sidecar has one client, so this is informational. */
  serverId?: string;
}

/** Params the Rust side expects: the renderer shape `{ serverId, payload }` plus `folders` and `searchPath`. */
function explorerParams(
  payload: unknown,
  scope: ExplorerScope,
  deps: RustExplorerDependencies,
  searchPath?: string | null,
  // biome-ignore lint/plugin: Free-form JSON carrier of the IPC bridge; the concrete shapes are checked by the endpoint decoders.
): Record<string, unknown> {
  return {
    serverId: deps.serverId ?? "local",
    payload,
    folders: deps.folders(scope),
    ...(searchPath ? { searchPath } : {}),
  };
}

/** The client to use now, or undefined when the call must run in TypeScript (flag off, sidecar not ready). */
export type WorkspaceRpcSource = WorkspaceRpc | (() => WorkspaceRpc | undefined);

const METHOD_NOT_FOUND = -32601;
const GIT_ACTION_TIMEOUT_MS = 25 * 60_000;

function mayFallBack(error: unknown): boolean {
  if (error instanceof RustBridgeUnavailableError) return true;
  return error instanceof RustBridgeRpcError && error.code === METHOD_NOT_FOUND;
}

/**
 * An ExplorerService whose files, git and watch calls run in Rust. `fileResponse` (the codebot-attachment
 * protocol) and `close` stay with the TypeScript service. `client` may be a function: it is asked on every call, and
 * when it gives undefined (flag off or sidecar not ready), or Rust is unavailable or lacks the endpoint, the call
 * runs in the TypeScript `base` service. The IPC handler (sender check, payload decoder, local/remote routing) stays
 * in TypeScript, so only the local branch reaches Rust.
 */
export function withRustExplorer(
  base: ExplorerService,
  client: WorkspaceRpcSource,
  deps: RustExplorerDependencies,
): ExplorerService {
  const current = (): WorkspaceRpc | undefined => (typeof client === "function" ? client() : client);
  const viaRust = async <Result>(
    run: (rpc: WorkspaceRpc) => Promise<Result>,
    fallback: () => Promise<Result> | Result,
  ): Promise<Result> => {
    const rpc = current();
    if (!rpc) return fallback();
    try {
      return await run(rpc);
    } catch (error) {
      if (mayFallBack(error)) return fallback();
      throw error;
    }
  };
  const files = <Result>(
    method: string,
    input: { scope: ExplorerScope },
    fallback: () => Promise<Result> | Result,
    payload: unknown = input,
  ) => viaRust((rpc) => rpc.request<Result>(method, explorerParams(payload, input.scope, deps)), fallback);
  const git = <Result>(
    method: string,
    input: { scope: ExplorerScope },
    fallback: () => Promise<Result> | Result,
    timeoutMs?: number,
  ) =>
    viaRust(
      async (rpc) =>
        rpc.request<Result>(
          method,
          explorerParams(input, input.scope, deps, await deps.gitSearchPath?.()),
          timeoutMs === undefined ? {} : { timeoutMs },
        ),
      fallback,
    );
  // subscriber -> stop function of its event listener; agentId -> subscribers whose watch runs in Rust.
  const subscribers = new Map<string, () => void>();
  const rustWatchers = new Map<string, Set<string>>();
  const forget = (subscriber: string, agentId?: string): string[] => {
    const emptied: string[] = [];
    for (const [id, set] of rustWatchers) {
      if (agentId !== undefined && id !== agentId) continue;
      if (set.delete(subscriber) && set.size === 0) {
        rustWatchers.delete(id);
        emptied.push(id);
      }
    }
    return emptied;
  };
  return {
    ...base,
    files: {
      roots: (scope: ExplorerScope) =>
        files<ExplorerRoots>("explorer:roots", { scope }, () => base.files.roots(scope), scope),
      list: (input: ExplorerListInput) =>
        files<ExplorerDirectory>("explorer:list", input, () => base.files.list(input)),
      stat: (input: ExplorerPathInput) =>
        files<ExplorerEntry | null>("explorer:stat", input, () => base.files.stat(input)),
      read: (input: ExplorerPathInput) => files<ExplorerFile>("explorer:read", input, () => base.files.read(input)),
      write: (input: ExplorerWriteInput) =>
        files<ExplorerWriteResult>("explorer:write", input, () => base.files.write(input)),
      create: (input: ExplorerCreateInput) =>
        files<ExplorerEntry>("explorer:create", input, () => base.files.create(input)),
      rename: (input: ExplorerRenameInput) =>
        files<ExplorerEntry>("explorer:rename", input, () => base.files.rename(input)),
      trash: async (input: ExplorerPathInput) => {
        await files("explorer:trash", input, () => base.files.trash(input));
      },
      reveal: async (input: ExplorerPathInput) => {
        await files("explorer:reveal", input, () => base.files.reveal(input));
      },
    },
    git: {
      status: (input: ExplorerGitStatusInput) =>
        git<ExplorerGitStatus>("explorer:git-status", input, () => base.git.status(input)),
      log: (input: ExplorerGitLogInput) => git<ExplorerGitLog>("explorer:git-log", input, () => base.git.log(input)),
      commitFiles: (input: ExplorerGitCommitInput) =>
        git<ExplorerGitCommitFiles>("explorer:git-commit-files", input, () => base.git.commitFiles(input)),
      diff: (input: ExplorerGitDiffInput) =>
        git<ExplorerGitDiff>("explorer:git-diff", input, () => base.git.diff(input)),
      actionPlan: (input: ExplorerGitActionInput) =>
        git<ExplorerGitActionPlan>(
          "explorer:git-action-plan",
          input,
          () => base.git.actionPlan(input),
          GIT_ACTION_TIMEOUT_MS,
        ),
      actionRun: (input: ExplorerGitActionRunInput) =>
        git<ExplorerGitActionResult>(
          "explorer:git-action-run",
          input,
          () => base.git.actionRun(input),
          GIT_ACTION_TIMEOUT_MS,
        ),
    },
    async watch(subscriber: string, input: ExplorerWatchInput, notify: (change: ExplorerChange) => void) {
      subscribers.get(subscriber)?.();
      subscribers.delete(subscriber);
      base.unwatch(subscriber, input.scope);
      const rpc = current();
      if (!rpc) return base.watch(subscriber, input, notify);
      const stop = rpc.onEvent((event, payload) => {
        if (event !== "explorer:changed") return;
        // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
        const sent = payload as ExplorerChange & { subscriber?: string };
        if (sent.scope.agentId !== input.scope.agentId) return;
        // `subscriber` names the watching window for the Tauri shell; the page gets the change without it.
        const { serverId, scope, directories, files, roots, git, overflow } = sent;
        notify({ serverId, scope, directories, files, roots, git, overflow });
      });
      try {
        await rpc.request("explorer:watch", explorerParams(input, input.scope, deps));
      } catch (error) {
        stop();
        if (mayFallBack(error)) return base.watch(subscriber, input, notify);
        throw error;
      }
      subscribers.set(subscriber, stop);
      const set = rustWatchers.get(input.scope.agentId) ?? new Set<string>();
      set.add(subscriber);
      rustWatchers.set(input.scope.agentId, set);
    },
    unwatch(subscriber: string, scope: ExplorerScope): void {
      subscribers.get(subscriber)?.();
      subscribers.delete(subscriber);
      base.unwatch(subscriber, scope);
      // The sidecar keeps one watcher set per agent, so it stops only when the last subscriber leaves.
      if (!forget(subscriber, scope.agentId).length) return;
      const rpc = current();
      if (rpc) void rpc.request("explorer:unwatch", explorerParams(scope, scope, deps)).catch(() => undefined);
    },
    unwatchAll(subscriber: string): void {
      subscribers.get(subscriber)?.();
      subscribers.delete(subscriber);
      base.unwatchAll(subscriber);
      const rpc = current();
      for (const agentId of forget(subscriber)) {
        if (rpc)
          void rpc.request("explorer:unwatch", explorerParams({ agentId }, { agentId }, deps)).catch(() => undefined);
      }
    },
  };
}

/** Refreshes `.claude/docs/file-map.md` in Rust (`refreshFileMap`). Resolves with whether the file exists. */
/** @public Not called yet: the Rust bridge keeps it for the probe and wiring work. */
export async function refreshFileMapInRust(client: WorkspaceRpc, root: string): Promise<boolean> {
  const result = await client.request<{ exists: boolean }>("workspace:file-map.refresh", { root });
  return result.exists;
}

/** The text of the file map, without writing it. */
/** @public Not called yet: the Rust bridge keeps it for the probe and wiring work. */
export async function buildFileMapInRust(client: WorkspaceRpc, root: string): Promise<string> {
  return (await client.request<{ text: string }>("workspace:file-map.build", { root })).text;
}

interface LocalServerReady {
  serverId: string;
  serverName: string;
  apiUrl: string;
  fingerprint: string;
  publicKey: string;
  ownerMemberId: string;
}

interface LocalServerStatus {
  running: boolean;
  pid?: number;
  ready?: LocalServerReady;
  working?: unknown[];
  exitCode?: number | null;
  restartInMs?: number | null;
}

/** Local server child processes (start, stop, control commands, port helpers). */
/** @public Not called yet: the Rust bridge keeps it for the probe and wiring work. */
export function createRustLocalServers(client: WorkspaceRpc) {
  return {
    start: (input: {
      id: string;
      executable: string;
      args: readonly string[];
      env: Readonly<Record<string, string>>;
      readyTimeoutMs?: number;
    }) => client.request<{ ready: LocalServerReady; pid: number | null }>("workspace:local-server.start", input),
    stop: (id: string, graceMs?: number) =>
      client.request<{ stopped: boolean }>("workspace:local-server.stop", {
        id,
        ...(graceMs === undefined ? {} : { graceMs }),
      }),
    send: (id: string, command: unknown) => client.request<null>("workspace:local-server.send", { id, command }),
    status: (id: string) => client.request<LocalServerStatus>("workspace:local-server.status", { id }),
    freePort: async () => (await client.request<{ port: number }>("workspace:port.free", {})).port,
    portOpen: async (port: number, timeoutMs?: number) =>
      (
        await client.request<{ open: boolean }>("workspace:port.open", {
          port,
          ...(timeoutMs === undefined ? {} : { timeoutMs }),
        })
      ).open,
  };
}
