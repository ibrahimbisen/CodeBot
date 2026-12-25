// biome-ignore-all lint/plugin: generic JSON carrier of the Rust bridge; callers decode the payload.
// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: JSON from the Rust host and SDK option objects have no static type; shapes are checked by the tests.
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { redactText } from "@codebot/logging";
import { RustBridgeClient, RustBridgeRpcError } from "./client";

/** Off by default. Set CODEBOT_RUST_CLAUDE=1 to use the Rust Claude client (crate codebot-claude). */
export function rustClaudeEnabled(env: NodeJS.ProcessEnv = process.env): boolean {
  const value = env.CODEBOT_RUST_CLAUDE?.trim().toLowerCase();
  return value === "1" || value === "true" || value === "on";
}

export function resolveClaudeProbeBinary(env: NodeJS.ProcessEnv = process.env): string {
  if (env.CODEBOT_CLAUDE_PROBE_BIN) return env.CODEBOT_CLAUDE_PROBE_BIN;
  const name = process.platform === "win32" ? "claude-probe.exe" : "claude-probe";
  const candidates = [
    // Packaged app: scripts/stage-rust-binaries.ts ships the binaries in <resources>/bin.
    ...(process.resourcesPath ? [join(process.resourcesPath, "bin", name)] : []),
    ...(env.CARGO_TARGET_DIR
      ? [join(env.CARGO_TARGET_DIR, "release", name), join(env.CARGO_TARGET_DIR, "debug", name)]
      : []),
    join(process.cwd(), "target", "release", name),
    join(process.cwd(), "target", "debug", name),
  ];
  return candidates.find((candidate) => existsSync(candidate)) ?? candidates[0] ?? name;
}

/** Runs one probe scenario (see crates/claude/src/scenarios.rs) and writes the wire trace to outDir. */
/** @public Not called yet: the Rust bridge keeps it for the probe and wiring work. */
export function runClaudeProbe(
  scenario: string,
  outDir: string,
  claudeExecutable = "claude",
  env: NodeJS.ProcessEnv = process.env,
): Promise<string> {
  return new Promise((resolve, reject) => {
    const child = spawn(resolveClaudeProbeBinary(env), ["run", scenario, "--out", outDir, "--exe", claudeExecutable], {
      env,
      windowsHide: true,
    });
    let out = "";
    child.stdout.on("data", (chunk: Buffer) => {
      out += chunk.toString("utf8");
    });
    child.once("error", reject);
    child.once("close", (code) =>
      code === 0 ? resolve(out) : reject(new Error(`claude-probe exited with code ${code}: ${out}`)),
    );
  });
}

// ---------------------------------------------------------------------------------------------------------------
// Rust-backed Claude query (flag CODEBOT_RUST_CLAUDE). The app's ClaudeAgentClient talks to the SDK through a
// `QueryFactory` (`createQuery`). `createRustClaudeQueryFactory` is a drop-in factory: it keeps every line of
// ClaudeAgentClient (message mapping, approvals, restarts) and moves only the CLI process, the control protocol
// and the stream-json framing to the `claude-host` sidecar (crates/claude).
// ---------------------------------------------------------------------------------------------------------------

export function resolveClaudeHostBinary(env: NodeJS.ProcessEnv = process.env): string {
  if (env.CODEBOT_CLAUDE_HOST_BIN) return env.CODEBOT_CLAUDE_HOST_BIN;
  const name = process.platform === "win32" ? "claude-host.exe" : "claude-host";
  const candidates = [
    ...(env.CARGO_TARGET_DIR
      ? [join(env.CARGO_TARGET_DIR, "release", name), join(env.CARGO_TARGET_DIR, "debug", name)]
      : []),
    join(process.cwd(), "target", "release", name),
    join(process.cwd(), "target", "debug", name),
  ];
  return candidates.find((candidate) => existsSync(candidate)) ?? candidates[0] ?? name;
}

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
// biome-ignore lint/plugin: JSON from the Rust host / SDK options has no static type; shapes are checked by the tests.
type Dict = Record<string, unknown>;
type HookFunction = (input: unknown, toolUseId: string | undefined, context: { signal: AbortSignal }) => unknown;

/** The part of an SDK `Query` that the app uses (see `ClaudeQuery` in src/backend/claude-client.ts). */
export interface RustClaudeQuery extends AsyncGenerator<Dict, void> {
  interrupt(): Promise<unknown>;
  supportedModels(): Promise<unknown[]>;
  getContextUsage(options?: Dict): Promise<unknown>;
  initializationResult(): Promise<unknown>;
  supportedCommands(): Promise<unknown>;
  mcpServerStatus(): Promise<unknown>;
  setModel(model?: string): Promise<void>;
  setPermissionMode(mode: string): Promise<void>;
  applyFlagSettings(settings: Dict): Promise<void>;
  usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET(options?: { skipBehaviors?: boolean }): Promise<unknown>;
  close(): void;
}

export interface RustClaudeQueryParams {
  prompt: string | AsyncIterable<unknown>;
  options?: Dict;
}

/** A JSON-RPC peer of an in-process MCP server (the MCP SDK `Transport` shape). */
interface McpTransportLike {
  onmessage?: (message: unknown) => void;
  onclose?: () => void;
  onerror?: (error: Error) => void;
  start(): Promise<void>;
  send(message: unknown): Promise<void>;
  close(): Promise<void>;
}

/** Connects an MCP SDK `McpServer` instance (what `createSdkMcpServer` makes) to the control channel. */
class InProcessMcpPeer {
  readonly transport: McpTransportLike;
  private readonly waiting = new Map<string | number, (reply: unknown) => void>();

  constructor(readonly server: { connect(transport: McpTransportLike): Promise<void>; close?(): Promise<void> }) {
    const waiting = this.waiting;
    this.transport = {
      start: async () => undefined,
      send: async (message) => {
        const id = (message as { id?: string | number }).id;
        if (id !== undefined) waiting.get(id)?.(message);
      },
      close: async () => {
        this.transport.onclose?.();
      },
    };
  }

  connect(): Promise<void> {
    return this.server.connect(this.transport);
  }

  /** Same answers as the SDK: a request gets the server's reply, a notification gets an empty result. */
  async handle(message: { id?: string | number; method?: string }): Promise<unknown> {
    if (message.id === undefined || message.method === undefined) {
      this.transport.onmessage?.(message);
      return { jsonrpc: "2.0", result: {}, id: 0 };
    }
    const id = message.id;
    return new Promise((resolve, reject) => {
      this.waiting.set(id, (reply) => {
        this.waiting.delete(id);
        resolve(reply);
      });
      try {
        this.transport.onmessage?.(message);
      } catch (error) {
        this.waiting.delete(id);
        reject(error);
      }
    });
  }

  async manifest(): Promise<{ initializeResult: unknown; toolsListResult: unknown }> {
    const initialize = (await this.handle({
      jsonrpc: "2.0",
      id: "manifest-init",
      method: "initialize",
      params: { protocolVersion: "2025-11-25", capabilities: {}, clientInfo: { name: "claude-code", version: "0" } },
    } as never)) as { result?: unknown };
    this.transport.onmessage?.({ jsonrpc: "2.0", method: "notifications/initialized" });
    const tools = (await this.handle({ jsonrpc: "2.0", id: "manifest-tools", method: "tools/list" } as never)) as {
      result?: unknown;
    };
    return { initializeResult: initialize.result, toolsListResult: tools.result };
  }
}

interface SerializedOptions {
  /** Plain JSON for `claude:plan`. */
  readonly options: Json;
  readonly hooks: ReadonlyMap<string, HookFunction>;
  readonly canUseTool: ((toolName: string, input: unknown, context: Dict) => Promise<unknown>) | undefined;
  readonly onElicitation:
    | ((request: Dict, context: { signal: AbortSignal; requestId: string }) => Promise<unknown>)
    | undefined;
  readonly mcpPeers: ReadonlyMap<string, InProcessMcpPeer>;
}

function isSdkServerWithInstance(
  value: unknown,
): value is { type: "sdk"; name: string; instance: InProcessMcpPeer["server"] } {
  return (
    typeof value === "object" &&
    value !== null &&
    (value as Dict).type === "sdk" &&
    typeof (value as Dict).instance === "object" &&
    (value as Dict).instance !== null
  );
}

/**
 * Turns SDK `Options` (with callbacks) into JSON for the host. Functions stay here: hooks get the ids the SDK
 * would give them (`hook_0`, `hook_1`, ...), `canUseTool` becomes `true`, in-process MCP servers are connected
 * to a local peer and listed in `sdkMcpServers` with the manifests the SDK sends in `initialize`.
 */
export async function serializeClaudeOptions(options: Dict): Promise<SerializedOptions> {
  const out: Dict = {};
  const hooks = new Map<string, HookFunction>();
  const mcpPeers = new Map<string, InProcessMcpPeer>();
  let nextHook = 0;
  for (const [key, value] of Object.entries(options)) {
    if (value === undefined || typeof value === "function") continue;
    if (
      key === "spawnClaudeCodeProcess" ||
      key === "hostLaunch" ||
      key === "abortController" ||
      key === "stderr" ||
      key === "onElicitation"
    )
      continue;
    if (key === "hooks") {
      const payload: Dict = {};
      for (const [event, matchers] of Object.entries(value as Record<string, Dict[]>)) {
        if (matchers.length === 0) continue;
        payload[event] = matchers.map((matcher) => {
          const ids: string[] = [];
          for (const fn of matcher.hooks as HookFunction[]) {
            const id = `hook_${nextHook++}`;
            hooks.set(id, fn);
            ids.push(id);
          }
          return { matcher: matcher.matcher, hookCallbackIds: ids, timeout: matcher.timeout };
        });
      }
      out.hooks = payload;
      continue;
    }
    if (key === "mcpServers") {
      const plain: Dict = {};
      for (const [name, server] of Object.entries(value as Dict)) {
        if (isSdkServerWithInstance(server)) mcpPeers.set(name, new InProcessMcpPeer(server.instance));
        else plain[name] = server;
      }
      out.mcpServers = plain;
      continue;
    }
    out[key] = value;
  }
  if (mcpPeers.size > 0) {
    const manifests: Dict = {};
    for (const [name, peer] of mcpPeers) {
      await peer.connect();
      manifests[name] = await peer.manifest();
    }
    out.sdkMcpServers = [...mcpPeers.keys()];
    out.sdkMcpServerManifests = manifests;
  }
  if (typeof options.canUseTool === "function") out.canUseTool = true;
  return {
    options: JSON.parse(JSON.stringify(out)) as Json,
    hooks,
    canUseTool: options.canUseTool as SerializedOptions["canUseTool"],
    onElicitation: options.onElicitation as SerializedOptions["onElicitation"],
    mcpPeers,
  };
}

/** What the host needs of the bridge client (`RustBridgeClient`). */
export type ClaudeHostBridge = Pick<RustBridgeClient, "request" | "onEvent"> &
  Partial<Pick<RustBridgeClient, "onStatus" | "start">>;

export interface ClaudeHostListings {
  readonly customListing: (input: {
    readonly cwd: string;
    readonly configDirectory: string;
    readonly workspaceOnly: boolean;
    readonly userSetup: boolean;
    readonly plugins: boolean;
  }) => Promise<unknown>;
  readonly listSessions: (input: {
    readonly cwd: string;
    readonly configDirectory: string;
    readonly limit: number;
  }) => Promise<unknown>;
}

const hostListings = new WeakMap<object, ClaudeHostListings>();

export function claudeHostListings(createQuery: object): ClaudeHostListings | undefined {
  return hostListings.get(createQuery);
}

export function withClaudeHostListings<Factory extends object>(
  createQuery: Factory,
  bridge: ClaudeHostBridge,
): Factory {
  hostListings.set(createQuery, {
    async customListing(input) {
      await bridge.start?.();
      return await bridge.request("claude:customListing", {
        ...input,
        locale: new Intl.Collator().resolvedOptions().locale,
      });
    },
    async listSessions(input) {
      await bridge.start?.();
      return await bridge.request("claude:sessions.list", {
        ...input,
        sdk: {
          configDir: process.env.CLAUDE_CONFIG_DIR ?? null,
          home: homedir(),
          projectDirName: process.env.CLAUDE_CODE_PROJECT_DIR_NAME ?? null,
        },
      });
    },
  });
  return createQuery;
}

export interface RustClaudeFactoryOptions {
  readonly onDiagnostic?: (message: string, queryId: string) => void;
}

class AsyncQueue<T> {
  private readonly items: T[] = [];
  private waiter: ((result: IteratorResult<T, void>) => void) | undefined;
  private failure: Error | undefined;
  private done = false;

  push(item: T): void {
    if (this.done) return;
    if (this.waiter) {
      const waiter = this.waiter;
      this.waiter = undefined;
      waiter({ value: item, done: false });
    } else this.items.push(item);
  }

  finish(error?: Error): void {
    if (this.done) return;
    this.done = true;
    this.failure = error;
    if (this.waiter) {
      const waiter = this.waiter;
      this.waiter = undefined;
      waiter({ value: undefined, done: true });
    }
  }

  next(): Promise<IteratorResult<T, void>> {
    const item = this.items.shift();
    if (item !== undefined) return Promise.resolve({ value: item, done: false });
    if (this.done)
      return this.failure ? Promise.reject(this.failure) : Promise.resolve({ value: undefined, done: true });
    return new Promise((resolve, reject) => {
      this.waiter = (result) => {
        if (result.done && this.failure) reject(this.failure);
        else resolve(result);
      };
    });
  }
}

const CLAUDE_STDERR_TAIL_CHARS = 2_048;
const SPAWN_PATH_ERRORS = new Set(["ENOENT", "EACCES", "EPERM", "ENOTDIR", "ELOOP", "ENAMETOOLONG", "EROFS"]);

type ClaudeProcessError = Error & {
  telemetryMessage?: string;
  errorClass?: string;
  exitCode?: number | undefined;
  signal?: string;
  code?: string | undefined;
};

function withFields(error: Error, fields: Omit<ClaudeProcessError, keyof Error>): ClaudeProcessError {
  return Object.assign(error, fields);
}

function withStderrTail(error: Error, stderr: string): Error {
  const text = redactText(stderr).slice(-CLAUDE_STDERR_TAIL_CHARS).trim();
  return text ? new Error(`${error.message}. stderr: ${text}`, { cause: error }) : error;
}

function claudeProcessExitError(code: number | null, signal: string | null, stderr: string): Error | undefined {
  if (code !== 0 && code !== null) {
    const exitCode = Number.isInteger(code) ? code : undefined;
    const error = withFields(new Error(`Claude Code process exited with code ${code}`), {
      telemetryMessage: `Claude Code process exited with code ${exitCode ?? "unknown"}`,
      errorClass: "process_exited_nonzero",
      exitCode,
    });
    return withStderrTail(error, stderr);
  }
  if (signal) {
    const name = /^SIG[A-Z0-9]{1,8}$/.test(signal) ? signal : "unknown";
    const error = withFields(new Error(`Claude Code process terminated by signal ${signal}`), {
      telemetryMessage: `Claude Code process terminated by signal ${name}`,
      errorClass: "process_killed_by_signal",
      signal: name,
    });
    return withStderrTail(error, stderr);
  }
  return undefined;
}

interface SpawnErrorData {
  readonly code: string;
  readonly syscall: string;
  readonly path: string;
  readonly executable: string;
  readonly native: boolean;
}

interface EarlyExitData {
  readonly code: number | null;
  readonly signal: string | null;
  readonly stderr: string;
}

function rpcErrorData(error: unknown): { spawnError?: SpawnErrorData; exit?: EarlyExitData } | undefined {
  return error instanceof RustBridgeRpcError && typeof error.data === "object" && error.data !== null
    ? (error.data as { spawnError?: SpawnErrorData; exit?: EarlyExitData })
    : undefined;
}

function claudeStartError(error: unknown): unknown {
  const data = rpcErrorData(error);
  const spawn = data?.spawnError;
  if (spawn && typeof spawn.code === "string" && typeof spawn.executable === "string" && error instanceof Error)
    return claudeSpawnError(spawn, error.message);
  const exit = data?.exit;
  if (exit) return claudeProcessExitError(exit.code ?? null, exit.signal ?? null, exit.stderr ?? "") ?? error;
  return error;
}

function claudeSpawnError(data: SpawnErrorData, message: string): Error {
  const code = /^[A-Z][A-Z0-9_]{0,63}$/.test(data.code) ? data.code : undefined;
  const suffix = code === undefined ? "" : ` (${code})`;
  if (SPAWN_PATH_ERRORS.has(data.code)) {
    const kind = data.native ? "native binary" : "executable";
    const path = redactText(data.executable);
    if (existsSync(data.executable))
      return withFields(
        new ReferenceError(
          data.native
            ? `Claude Code native binary at ${path} exists but failed to launch. This usually means the binary does not match this system's libc — e.g. spawning a musl-linked binary on a glibc Linux host fails because the musl dynamic loader (/lib/ld-musl-*) is missing. Specify a matching binary with options.pathToClaudeCodeExecutable.`
            : `Claude Code executable at ${path} exists but failed to launch.`,
        ),
        {
          telemetryMessage: `Claude Code ${kind} exists at the configured path but failed to launch${suffix}`,
          errorClass: "executable_launch_failed",
          code,
        },
      );
    return withFields(
      new ReferenceError(
        data.native
          ? `Claude Code native binary not found at ${path}. Please ensure Claude Code is installed via native installer or specify a valid path with options.pathToClaudeCodeExecutable.`
          : `Claude Code executable not found at ${path}. Is options.pathToClaudeCodeExecutable set?`,
      ),
      {
        telemetryMessage: `Claude Code ${kind} not found at the configured path${suffix}`,
        errorClass: "executable_not_found",
        code,
      },
    );
  }
  return withFields(new Error(`Failed to spawn Claude Code process: ${redactText(message)}`), {
    telemetryMessage: `Failed to spawn Claude Code process${suffix}`,
    errorClass: "spawn_failed",
    code,
  });
}

interface CallbackEvent {
  readonly queryId: string;
  readonly callbackId: string;
  readonly kind: "can_use_tool" | "hook_callback" | "elicitation" | "mcp_tool" | "mcp_message";
  readonly payload: Dict;
}

/**
 * A drop-in `createQuery` for ClaudeAgentClient. Call it once per app run; it listens to the bridge events and
 * routes them by `queryId`. All sessions share one `claude-host` process.
 */
export function createRustClaudeQueryFactory(
  bridge: ClaudeHostBridge,
  factoryOptions: RustClaudeFactoryOptions = {},
): (params: RustClaudeQueryParams) => RustClaudeQuery {
  interface Live {
    readonly messages: AsyncQueue<Dict>;
    readonly serialized: SerializedOptions;
    readonly aborts: Map<string, AbortController>;
    closed: boolean;
  }
  const live = new Map<string, Live>();
  const callbackOwner = new Map<string, Live>();

  const answer = (callbackId: string, result: unknown, error?: string): void => {
    void bridge
      .request("claude:callback.reply", error === undefined ? { callbackId, result } : { callbackId, error })
      .catch(() => undefined);
  };

  // biome-ignore lint/plugin: JSON from the Rust host / SDK options has no static type; shapes are checked by the tests.
  const runCallback = async (entry: Live, event: CallbackEvent): Promise<unknown> => {
    const { serialized } = entry;
    const controller = new AbortController();
    entry.aborts.set(event.callbackId, controller);
    try {
      const p = event.payload;
      switch (event.kind) {
        case "can_use_tool": {
          if (!serialized.canUseTool) throw new Error("canUseTool callback is not provided.");
          const mcp = p.mcp_server as { name?: string; source?: string } | undefined;
          const result = (await serialized.canUseTool(String(p.tool_name), p.input, {
            signal: controller.signal,
            suggestions: p.permission_suggestions,
            blockedPath: p.blocked_path,
            ...(mcp ? { mcpServer: { name: mcp.name, source: mcp.source } } : {}),
            decisionReason: p.decision_reason,
            title: p.title,
            displayName: p.display_name,
            description: p.description,
            toolUseID: p.tool_use_id,
            agentID: p.agent_id,
            requestId: event.callbackId,
          })) as Dict | null;
          if (result === null) return { behavior: "deny", message: "No answer." };
          return { ...result, toolUseID: p.tool_use_id };
        }
        case "hook_callback": {
          const fn = serialized.hooks.get(String(p.callbackId));
          if (!fn) throw new Error(`No hook callback found for ID: ${String(p.callbackId)}`);
          const input = p.input as Dict;
          return (await fn(input, input?.tool_use_id as string | undefined, { signal: controller.signal })) ?? {};
        }
        case "elicitation": {
          if (!serialized.onElicitation) return { action: "decline" };
          const result = await serialized.onElicitation(
            {
              serverName: p.mcp_server_name,
              message: p.message,
              mode: p.mode,
              url: p.url,
              elicitationId: p.elicitation_id,
              requestedSchema: p.requested_schema,
              title: p.title,
              displayName: p.display_name,
              description: p.description,
            },
            { signal: controller.signal, requestId: event.callbackId },
          );
          return result ?? { action: "cancel" };
        }
        case "mcp_message": {
          const peer = serialized.mcpPeers.get(String(p.server));
          if (!peer) throw new Error(`SDK MCP server not found: ${String(p.server)}`);
          return await peer.handle(p.message as never);
        }
        default:
          throw new Error(`Unsupported callback ${event.kind}.`);
      }
    } finally {
      entry.aborts.delete(event.callbackId);
    }
  };

  // A restarted or stopped host has lost every session: end the iterators with an error so the app restarts its queries.
  bridge.onStatus?.((status) => {
    if (status === "ready" || status === "starting") return;
    for (const [id, entry] of [...live]) {
      live.delete(id);
      entry.messages.finish(new Error(`The Claude host is ${status}.`));
    }
  });

  bridge.onEvent((name, payload) => {
    if (name === "claude:callback") {
      const event = payload as CallbackEvent;
      const entry = live.get(event.queryId);
      if (!entry) return answer(event.callbackId, null, "The query is closed.");
      callbackOwner.set(event.callbackId, entry);
      runCallback(entry, event).then(
        (result) => {
          callbackOwner.delete(event.callbackId);
          answer(event.callbackId, result ?? {});
        },
        (error: unknown) => {
          callbackOwner.delete(event.callbackId);
          answer(event.callbackId, null, error instanceof Error ? error.message : String(error));
        },
      );
    } else if (name === "claude:callback.cancel") {
      const id = (payload as { callbackId: string }).callbackId;
      callbackOwner.get(id)?.aborts.get(id)?.abort();
    } else if (name === "claude:message") {
      const event = payload as { queryId: string; message: Dict };
      live.get(event.queryId)?.messages.push(event.message);
    } else if (name === "claude:diagnostic") {
      const event = payload as { queryId: string; message: string };
      factoryOptions.onDiagnostic?.(event.message, event.queryId);
    } else if (name === "claude:exit") {
      const event = payload as { queryId: string; code: number | null; signal?: string | null; stderr: string };
      const entry = live.get(event.queryId);
      if (!entry) return;
      live.delete(event.queryId);
      entry.messages.finish(
        entry.closed ? undefined : claudeProcessExitError(event.code, event.signal ?? null, event.stderr ?? ""),
      );
    }
  });

  const factory = (params: RustClaudeQueryParams): RustClaudeQuery => {
    const queryId = randomUUID();
    const messages = new AsyncQueue<Dict>();
    let entry: Live | undefined;
    let initResult: Dict | undefined;
    const started = (async () => {
      await bridge.start?.();
      const serialized = await serializeClaudeOptions(params.options ?? {});
      entry = { messages, serialized, aborts: new Map(), closed: false };
      live.set(queryId, entry);
      const forward = [...serialized.mcpPeers.keys()];
      try {
        const reply = (await bridge.request(
          "claude:query.start",
          {
            queryId,
            optionsJson: JSON.stringify(serialized.options),
            processEnv: process.env,
            mcpForward: forward,
            launch: (params.options?.hostLaunch ?? {}) as Json,
          },
          { timeoutMs: 120_000 },
        )) as { initialize: Dict };
        initResult = reply.initialize;
      } catch (error) {
        live.delete(queryId);
        throw claudeStartError(error);
      }
      // User messages: forward as the SDK would write them.
      void (async () => {
        try {
          if (typeof params.prompt === "string") {
            await bridge.request("claude:query.send", {
              queryId,
              message: {
                type: "user",
                session_id: "",
                message: { role: "user", content: params.prompt },
                parent_tool_use_id: null,
              },
            });
          } else {
            for await (const message of params.prompt) {
              if (entry?.closed) break;
              await bridge.request("claude:query.send", { queryId, message });
            }
          }
          if (!entry?.closed) await bridge.request("claude:query.endInput", { queryId });
        } catch (error) {
          if (!entry?.closed) messages.finish(error instanceof Error ? error : new Error(String(error)));
        }
      })();
    })();
    started.catch((error: unknown) => messages.finish(error instanceof Error ? error : new Error(String(error))));

    const control = async (request: Dict): Promise<Dict> => {
      await started;
      return (await bridge.request("claude:query.control", { queryId, request })) as Dict;
    };
    const init = async (): Promise<Dict> => {
      await started;
      return initResult ?? {};
    };
    const query: RustClaudeQuery = {
      next: () => messages.next(),
      return: async () => {
        query.close();
        return { value: undefined, done: true };
      },
      throw: async (error: unknown) => {
        query.close();
        throw error;
      },
      [Symbol.asyncIterator]() {
        return query;
      },
      async [Symbol.asyncDispose]() {
        query.close();
      },
      async interrupt() {
        await control({ subtype: "interrupt" });
        return undefined;
      },
      async supportedModels() {
        return ((await init()).models as unknown[]) ?? [];
      },
      async getContextUsage(options) {
        return await control({ subtype: "get_context_usage", ...options });
      },
      initializationResult: init,
      async supportedCommands() {
        return (await init()).commands;
      },
      async mcpServerStatus() {
        return (await control({ subtype: "mcp_status" })).mcpServers;
      },
      async setModel(model) {
        await control({ subtype: "set_model", model });
      },
      async setPermissionMode(mode) {
        await control({ subtype: "set_permission_mode", mode });
      },
      async applyFlagSettings(settings) {
        await control({ subtype: "apply_flag_settings", settings });
      },
      async usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET(options) {
        return await control({ subtype: "get_usage", ...(options?.skipBehaviors ? { skip_behaviors: true } : {}) });
      },
      close() {
        if (entry) entry.closed = true;
        messages.finish();
        live.delete(queryId);
        void started.then(() => bridge.request("claude:query.close", { queryId })).catch(() => undefined);
      },
    };
    return query;
  };
  return withClaudeHostListings(factory, bridge);
}

export function rustClaudeQueryFactory(
  env: NodeJS.ProcessEnv = process.env,
  factoryOptions: RustClaudeFactoryOptions = {},
  bridge: ClaudeHostBridge = new RustBridgeClient({
    command: resolveClaudeHostBinary(env),
    env,
    requestTimeoutMs: 120_000,
  }),
): ((params: RustClaudeQueryParams) => RustClaudeQuery) | undefined {
  if (!rustClaudeEnabled(env)) return undefined;
  return createRustClaudeQueryFactory(bridge, factoryOptions);
}
