// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: JSON from the Rust host and the platform has no static type; the endpoint decoders check the shape.
// biome-ignore-all lint/plugin: generic JSON carrier of the Rust bridge; callers decode the payload.
import { type ChildProcessWithoutNullStreams, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { EventEmitter } from "node:events";
import { existsSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import type { AgentSessionSettingsSnapshot, AgentSessionSettingValue, McpServerConfig } from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { redactText } from "@codebot/logging";
import { Effect } from "effect";
import {
  AcpAgentClient,
  type AcpHistoryPersistence,
  type AcpProviderOptions,
  isDynamicToolNamespace,
} from "../../backend/acp-client";
import type { InProcessAgent, InProcessHooks } from "../../backend/acp-connection";
import type { AcpFlavor } from "../../backend/acp-flavor";
import { customAgentFlavor, DEVIN_ACP_FLAVOR, KIMI_ACP_FLAVOR } from "../../backend/acp-flavor";
import { OPENCODE_ACP_FLAVOR } from "../../backend/acp-flavor-opencode";
import type { ImageFitter } from "../../backend/agent/image-reader";
import { visibleDynamicTools, withCatalogTools, withChannelTools } from "../../backend/agent/tool-catalog";
import type { TurnContext } from "../../backend/agent/turn-context";
import type { AgentClient, AgentProvider, DiagnosticOrigin } from "../../backend/agent-client";
import {
  AgentProcessExitError,
  ProviderSessionBusyError,
  ProviderStoppedError,
  ProviderTurnActiveError,
  RequestTimeoutError,
} from "../../backend/agent-client";
import { type AgentCliInfo, cliPathEnvironment, cliSpawnTarget } from "../../backend/cli";
import { runCauseEffect } from "../../backend/effect-boundary";
import { type DynamicToolNamespace, LocalMcpBridge, type LocalMcpSession } from "../../backend/local-mcp-bridge";
import type { McpToolArguments } from "../../backend/mcp-probe";
import {
  type AcpMcpServer,
  acpMcpServerName,
  acpMcpServers,
  agentMcpServers,
  computerUseParam,
  mcpAgentParam,
  usableMcpServers,
} from "../../backend/mcp-provider-shapes";
import type { RelayedMcpToolOutcome } from "../../backend/mcp-stdio-relay";
import { PendingServerRequests } from "../../backend/pending-server-requests";
import type {
  AppServerNotification,
  AppServerRequest,
  RequestId,
  ResponseDecoder,
  RpcError,
  ThreadItem,
} from "../../backend/protocol";
import { ProviderClientOperationError } from "../../backend/provider-client-effects";
import type {
  ProviderHistoryConsumer,
  ProviderHistoryFragment,
  ProviderHistoryRequest,
} from "../../backend/provider-history";
import { createProviderTemp } from "../../backend/provider-temp";
import { type RelayedServers, StdioRelayPool } from "./stdio-relays";

/** Off by default. Set CODEBOT_RUST_PROVIDERS=1 to use the Rust provider clients (crate codebot-providers). */
export function rustProvidersEnabled(env: NodeJS.ProcessEnv = process.env): boolean {
  const value = env.CODEBOT_RUST_PROVIDERS?.trim().toLowerCase();
  return value === "1" || value === "true" || value === "on";
}

function resolveProviderProbeBinary(env: NodeJS.ProcessEnv = process.env): string {
  if (env.CODEBOT_PROVIDER_PROBE_BIN) return env.CODEBOT_PROVIDER_PROBE_BIN;
  const name = process.platform === "win32" ? "provider-probe.exe" : "provider-probe";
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

interface ProbeTraceLine {
  event?: string;
  method?: string;
  step?: string;
  [key: string]: unknown;
}

/**
 * Runs the scripted conversation with the Rust client and returns its event trace, one object per
 * line. Used to compare against traces from the TypeScript client. This is a probe, not the
 * production path: the long-running IPC to the Rust client comes with the bridge from WP1.
 */
/** @public Not called yet: the Rust bridge keeps it for the probe and wiring work. */
export function runProviderProbe(
  kind: "codex" | "acp",
  executable: string,
  args: readonly string[] = [],
  env: NodeJS.ProcessEnv = process.env,
): Promise<ProbeTraceLine[]> {
  return new Promise((resolve, reject) => {
    const child = spawn(resolveProviderProbeBinary(env), [kind, executable, ...args], { env, windowsHide: true });
    let out = "";
    child.stdout.on("data", (chunk: Buffer) => {
      out += chunk.toString("utf8");
    });
    child.once("error", reject);
    child.once("close", (code) => {
      if (code !== 0) return reject(new Error(`provider-probe exited with code ${code}.`));
      resolve(
        out
          .split("\n")
          .filter((line) => line.trim() !== "")
          .map((line) => JSON.parse(line) as ProbeTraceLine),
      );
    });
  });
}

// ---------------------------------------------------------------------------------------------
// Real client: talks to the `provider-host` binary (crate codebot-providers), which runs the Codex
// app-server / ACP processes. See 69bec9a41:docs/rust-migration/status/p3-providers.md for the wire format.
// ---------------------------------------------------------------------------------------------

export function resolveProviderHostBinary(env: NodeJS.ProcessEnv = process.env): string {
  if (env.CODEBOT_PROVIDER_HOST_BIN) return env.CODEBOT_PROVIDER_HOST_BIN;
  const name = process.platform === "win32" ? "provider-host.exe" : "provider-host";
  const candidates = [
    ...(env.CARGO_TARGET_DIR
      ? [join(env.CARGO_TARGET_DIR, "release", name), join(env.CARGO_TARGET_DIR, "debug", name)]
      : []),
    join(process.cwd(), "target", "release", name),
    join(process.cwd(), "target", "debug", name),
  ];
  return candidates.find((candidate) => existsSync(candidate)) ?? candidates[0] ?? name;
}

interface HostError {
  message: string;
  timeout?: boolean;
  code?: number | null;
  kind?: string;
}

interface HostEvent {
  event: string;
  client: string;
  [key: string]: unknown;
}

interface HostPending {
  resolve: (value: unknown) => void;
  reject: (error: HostError) => void;
}

type EventSink = (event: HostEvent) => void;

/** One `provider-host` child process shared by all Rust provider clients. */
export class RustProviderHost {
  readonly #binary: string;
  readonly #env: NodeJS.ProcessEnv;
  #child: ChildProcessWithoutNullStreams | null = null;
  #nextId = 1;
  #buffer = "";
  readonly #pending = new Map<number, HostPending>();
  readonly #sinks = new Map<string, EventSink>();

  constructor(env: NodeJS.ProcessEnv = process.env, binary: string = resolveProviderHostBinary(env)) {
    this.#binary = binary;
    this.#env = env;
  }

  get running(): boolean {
    return this.#child !== null;
  }

  subscribe(client: string, sink: EventSink): void {
    this.#sinks.set(client, sink);
  }

  unsubscribe(client: string): void {
    this.#sinks.delete(client);
  }

  call(op: string, params: Record<string, unknown> = {}): Promise<unknown> {
    const child = this.#ensure();
    const id = this.#nextId++;
    return new Promise((resolve, reject) => {
      this.#pending.set(id, { resolve, reject });
      child.stdin.write(`${JSON.stringify({ ...params, id, op })}\n`, (error) => {
        if (error) this.#pending.delete(id), reject({ message: error.message });
      });
    });
  }

  /** Sends an op without waiting for an answer. Posts and calls reach the host in the order made. */
  post(op: string, params: Record<string, unknown> = {}): void {
    const child = this.#ensure();
    child.stdin.write(`${JSON.stringify({ ...params, op })}\n`);
  }

  /** Ends the host. The host stops every CLI it runs before it exits. */
  async shutdown(): Promise<void> {
    const child = this.#child;
    if (!child) return;
    const closed = new Promise<void>((done) => child.once("close", () => done()));
    child.stdin.end();
    const timer = setTimeout(() => child.kill(), 20_000);
    await closed;
    clearTimeout(timer);
  }

  #ensure(): ChildProcessWithoutNullStreams {
    if (this.#child) return this.#child;
    const child = spawn(this.#binary, [], { env: this.#env, windowsHide: true, stdio: ["pipe", "pipe", "pipe"] });
    this.#child = child;
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk: string) => this.#read(chunk));
    child.stderr.resume();
    child.stdin.on("error", () => undefined);
    child.once("error", (error) => this.#ended(child, error.message));
    child.once("close", (code, signal) => this.#ended(child, `provider-host ended (${signal ?? code}).`));
    return child;
  }

  #ended(child: ChildProcessWithoutNullStreams, message: string): void {
    if (this.#child !== child) return;
    this.#child = null;
    this.#buffer = "";
    for (const pending of this.#pending.values()) pending.reject({ message });
    this.#pending.clear();
    for (const [client, sink] of this.#sinks) sink({ event: "exit", client, message, detail: null });
  }

  #read(chunk: string): void {
    this.#buffer += chunk;
    for (;;) {
      const end = this.#buffer.indexOf("\n");
      if (end < 0) return;
      const line = this.#buffer.slice(0, end);
      this.#buffer = this.#buffer.slice(end + 1);
      if (!line.trim()) continue;
      let message: Record<string, unknown>;
      try {
        message = JSON.parse(line) as Record<string, unknown>;
      } catch {
        continue;
      }
      if (typeof message.event === "string") {
        const event = message as unknown as HostEvent;
        this.#sinks.get(event.client)?.(event);
        continue;
      }
      const pending = typeof message.id === "number" ? this.#pending.get(message.id) : undefined;
      if (!pending || typeof message.id !== "number") continue;
      this.#pending.delete(message.id);
      if (message.error) pending.reject(message.error as HostError);
      else pending.resolve(message.result);
    }
  }
}

type RustClientEvents = {
  notification: [AppServerNotification];
  request: [AppServerRequest];
  diagnostic: [string, DiagnosticOrigin?];
  exit: [Error];
};

export interface RustCodexOptions {
  executable: string;
  env?: Record<string, string>;
  requestTimeoutMs?: number;
  configOverrides?: readonly string[];
  /** Arguments placed right after `app-server` (TS `launchArguments`). */
  launchArguments?: readonly string[];
  /** The app's per-thread context (memories, teammates, ...). Blocks are put in front of each turn. */
  turnContext?: TurnContext;
  modelAddressVariable?: string;
}

function hostFailure(error: HostError, method: string, provider: string): ProviderClientOperationError {
  if (error.timeout) return new ProviderClientOperationError({ cause: new RequestTimeoutError(provider, method) });
  if (error.kind === "sessionBusy")
    return new ProviderClientOperationError({ cause: new ProviderSessionBusyError(provider) });
  if (error.kind === "turnActive")
    return new ProviderClientOperationError({ cause: new ProviderTurnActiveError(provider) });
  if (error.kind === "exit")
    return new ProviderClientOperationError({ cause: new AgentProcessExitError(error.message) });
  return new ProviderClientOperationError({ cause: new Error(error.message) });
}

let clientCounter = 0;

function withoutAbandonedMark(params: unknown): unknown {
  if (!isRecord(params) || !("codebotAbandoned" in params)) return params;
  const { codebotAbandoned: _mark, ...rest } = params;
  return rest;
}

/**
 * Drop-in for `CodexAppServerClient` (the parts of `AgentClient` the app uses) backed by the Rust
 * `provider-host`. Turn-context blocks are injected here (same `TurnContext` class and rules as the
 * TS client); history is read by the Rust client. Not ported: the 15/60 minute stall clock.
 */
export class RustCodexClient extends EventEmitter<RustClientEvents> implements Partial<AgentClient> {
  readonly provider = "codex" as const;
  readonly contextCompaction = "events" as const;
  readonly turnContext = true;
  readonly imageInput = (): boolean => true;
  readonly modelAddressVariable?: string;
  readonly #host: RustProviderHost;
  readonly #context: TurnContext | undefined;
  readonly #openTurns = new Set<string>();
  readonly #histories = new Map<string, (fragment: HostFragment) => void>();
  readonly #options: RustCodexOptions;
  readonly #name = `codex-${++clientCounter}`;
  readonly #aborts = new Map<string, AbortController>();
  #running = false;
  #opened: Promise<unknown> | null = null;

  constructor(host: RustProviderHost, options: RustCodexOptions) {
    super();
    this.#host = host;
    this.#options = options;
    this.#context = options.turnContext;
    if (options.modelAddressVariable) this.modelAddressVariable = options.modelAddressVariable;
  }

  get running(): boolean {
    return this.#running;
  }

  start(): void {
    if (this.#running) return;
    this.#running = true;
    this.#host.subscribe(this.#name, (event) => this.#onEvent(event));
    this.#opened = this.#host
      .call("open", {
        client: this.#name,
        kind: "codex",
        executable: this.#options.executable,
        env: this.#options.env ?? {},
        configOverrides: this.#options.configOverrides ?? [],
        launchArguments: this.#options.launchArguments ?? [],
        timeoutMs: this.#options.requestTimeoutMs ?? 30_000,
      })
      .catch((error: HostError) => {
        this.#running = false;
        this.emit("exit", new AgentProcessExitError(error.message));
      });
  }

  readonly stop = (): Effect.Effect<void, ProviderClientOperationError> =>
    Effect.tryPromise({
      try: async () => {
        if (!this.#running) return;
        this.#running = false;
        await this.#opened;
        await this.#host.call("close", { client: this.#name });
        this.#host.unsubscribe(this.#name);
      },
      catch: (cause) => new ProviderClientOperationError({ cause }),
    });

  readonly request = <T>(
    method: string,
    params: unknown,
    decoder: ResponseDecoder<T>,
    timeoutMs?: number,
  ): Effect.Effect<T, ProviderClientOperationError> =>
    Effect.tryPromise({
      try: async () => {
        await this.#opened;
        let answered = false;
        try {
          const result = await this.#host.call("request", {
            client: this.#name,
            method,
            params: this.#withContextBlocks(method, params),
            ...(timeoutMs === undefined ? {} : { timeoutMs }),
          });
          answered = true;
          this.#trackContext(method, params, result);
          return decoder(result);
        } finally {
          if (method === "turn/start" && !answered && isRecord(params) && typeof params.threadId === "string")
            this.#context?.resend(params.threadId);
        }
      },
      catch: (cause) =>
        isHostError(cause) ? hostFailure(cause, method, "Codex") : new ProviderClientOperationError({ cause }),
    });

  notify(method: string, params: unknown = {}): void {
    void this.#host.call("notify", { client: this.#name, method, params }).catch(() => undefined);
  }

  respond(id: RequestId, result: unknown): void {
    this.#aborts.delete(String(id));
    void this.#host.call("respond", { client: this.#name, requestId: id, result }).catch(() => undefined);
  }

  respondError(id: RequestId, error: RpcError): void {
    this.#aborts.delete(String(id));
    void this.#host
      .call("respondError", { client: this.#name, requestId: id, code: error.code, message: error.message })
      .catch(() => undefined);
  }

  readonly releaseThread = (threadId: string, resumes = false): Effect.Effect<void, ProviderClientOperationError> => {
    if (!resumes) this.#context?.forget(threadId);
    return this.#simple("releaseThread", { threadId }).pipe(Effect.asVoid);
  };

  readonly nameThread = (threadId: string, name: string): Effect.Effect<void, ProviderClientOperationError> =>
    this.#running
      ? this.request("thread/name/set", { threadId, name }, (value) => value).pipe(Effect.asVoid)
      : Effect.void;

  readonly newestTurnId = (threadId: string): Effect.Effect<string | null, ProviderClientOperationError> =>
    this.request(
      "thread/turns/list",
      { threadId, limit: 1, sortDirection: "desc", itemsView: "notLoaded" },
      (value) => {
        const data = isRecord(value) && Array.isArray(value.data) ? value.data : null;
        if (data === null) throw new Error("Invalid Codex turn history page.");
        const first = data[0];
        return isRecord(first) && typeof first.id === "string" ? first.id : null;
      },
    );

  /** Reads thread history page by page in the Rust client; `consume` returns false to stop early. */
  readonly readHistory = (
    request: ProviderHistoryRequest,
    consume: ProviderHistoryConsumer,
  ): Effect.Effect<void, ProviderClientOperationError> => {
    const self = this;
    return Effect.gen(function* () {
      const historyId = `history-${++historyCounter}`;
      const queue: HostFragment[] = [];
      let finished = false;
      let failure: HostError | null = null;
      let wake: (() => void) | null = null;
      self.#histories.set(historyId, (fragment) => {
        queue.push(fragment);
        wake?.();
      });
      yield* Effect.promise(() => self.#opened ?? Promise.resolve());
      const done = self.#host
        .call("readHistory", { client: self.#name, historyId, threadId: request.threadId, items: request.items })
        .then(
          () => undefined,
          (error: HostError) => {
            failure = error;
          },
        )
        .finally(() => {
          finished = true;
          wake?.();
        });
      try {
        while (true) {
          while (queue.length === 0 && !finished) {
            yield* Effect.promise(
              () =>
                new Promise<void>((resolve) => {
                  if (queue.length > 0 || finished) resolve();
                  else wake = resolve;
                }),
            );
          }
          const next = queue.shift();
          if (next === undefined) break;
          if (!(yield* consume(historyFragment(next)))) {
            self.#host.post("historyStop", { client: self.#name, historyId });
            break;
          }
        }
        yield* Effect.promise(() => done);
      } finally {
        self.#histories.delete(historyId);
      }
      const error: HostError | null = failure;
      if (error !== null) return yield* hostFailure(error, "thread/turns/list", "Codex");
    });
  };

  readonly archiveThread = (threadId: string): Effect.Effect<void, ProviderClientOperationError> =>
    this.#simple("archiveThread", { threadId }).pipe(Effect.asVoid);

  readonly holdsBackgroundWork = (threadId: string): Effect.Effect<boolean, ProviderClientOperationError> =>
    this.#simple("holdsBackgroundWork", { threadId }).pipe(Effect.map(Boolean));

  readonly replaceForNextTurn = (threadIds: readonly string[]): Effect.Effect<boolean> =>
    this.#simple("replaceForNextTurn", { threadIds }).pipe(
      Effect.map(Boolean),
      Effect.orElseSucceed(() => false),
    );

  /** Model list through the Rust port of the model catalog (`crates/providers/src/models.rs`). */
  readonly models = (
    provider: string,
  ): Effect.Effect<{ models: unknown[]; listed: number }, ProviderClientOperationError> =>
    this.#simple("models", { provider }).pipe(Effect.map((value) => value as { models: unknown[]; listed: number }));

  #simple(op: string, params: Record<string, unknown>): Effect.Effect<unknown, ProviderClientOperationError> {
    return Effect.tryPromise({
      try: async () => {
        await this.#opened;
        return await this.#host.call(op, { client: this.#name, ...params });
      },
      catch: (cause) =>
        isHostError(cause) ? hostFailure(cause, op, "Codex") : new ProviderClientOperationError({ cause }),
    });
  }

  /** Puts the app's per-thread context blocks in front of a turn, as the TS client does. */
  #withContextBlocks(method: string, params: unknown): unknown {
    if (method !== "turn/start" || !this.#context || !isRecord(params)) return params;
    if (typeof params.threadId !== "string" || !Array.isArray(params.input)) return params;
    const blocks = this.#context.take(params.threadId);
    if (blocks.length === 0) return params;
    return { ...params, input: [...blocks.map((text) => ({ type: "text", text })), ...params.input] };
  }

  #trackContext(method: string, params: unknown, result: unknown): void {
    const context = this.#context;
    if (method === "thread/start") {
      const thread = isRecord(result) ? result.thread : undefined;
      if (context && isRecord(thread) && typeof thread.id === "string") context.set(thread.id, params, false);
      return;
    }
    if (!isRecord(params) || typeof params.threadId !== "string") return;
    if (method === "turn/start") this.#openTurns.add(params.threadId);
    else if (method === "thread/resume") context?.set(params.threadId, params, true);
    else if (method === "thread/archive" || method === "thread/delete") context?.forget(params.threadId);
    else if (method === "thread/revert") context?.resend(params.threadId);
  }

  #observeContext(method: string, params: unknown): void {
    if (!isRecord(params) || typeof params.threadId !== "string") return;
    if (method === "turn/completed") this.#openTurns.delete(params.threadId);
    const failed = method === "turn/completed" && isRecord(params.turn) && params.turn.status === "failed";
    const compacted =
      method === "thread/compacted" ||
      (method === "item/completed" && isRecord(params.item) && params.item.type === "contextCompaction");
    // A stopped turn the CLI never finished is completed by the host (`codebotAbandoned`): the TS client resends context then.
    const abandoned = method === "turn/completed" && params.codebotAbandoned === true;
    if (failed || compacted || abandoned) this.#context?.resend(params.threadId);
  }

  #onEvent(event: HostEvent): void {
    switch (event.event) {
      case "history":
        this.#histories.get(String(event.historyId))?.(event.fragment as HostFragment);
        return;
      case "notification":
        this.#observeContext(String(event.method), event.params);
        this.emit("notification", { method: String(event.method), params: withoutAbandonedMark(event.params) });
        return;
      case "request": {
        const id = String(event.id);
        const controller = new AbortController();
        this.#aborts.set(id, controller);
        this.emit("request", { method: String(event.method), id, params: event.params, signal: controller.signal });
        return;
      }
      case "requestCancelled":
        this.#aborts.get(String(event.id))?.abort();
        return;
      case "diagnostic":
        this.emit("diagnostic", String(event.message), { duringStop: false });
        return;
      case "exit":
        this.#running = false;
        for (const threadId of this.#openTurns) this.#context?.resend(threadId);
        this.#openTurns.clear();
        this.emit(
          "exit",
          new AgentProcessExitError(String(event.message), typeof event.detail === "string" ? event.detail : null),
        );
        return;
      default:
    }
  }
}

interface HostFragment {
  turnId: string;
  status: string | null;
  startedAt: number | null;
  itemOffset: number | null;
  items: ThreadItem[];
  complete: boolean;
}

let historyCounter = 0;

function historyFragment(fragment: HostFragment): ProviderHistoryFragment {
  return {
    turnId: fragment.turnId,
    ...(fragment.status === null ? {} : { status: fragment.status }),
    ...(fragment.startedAt === null ? {} : { startedAt: fragment.startedAt }),
    ...(fragment.itemOffset === null ? {} : { itemOffset: fragment.itemOffset }),
    items: fragment.items,
    complete: fragment.complete,
  };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isHostError(value: unknown): value is HostError {
  return typeof value === "object" && value !== null && "message" in value && !(value instanceof Error);
}

void ProviderStoppedError;

// ---------------------------------------------------------------------------------------------
// ACP: the TS facade (`AcpAgentClient`: flavors, sign-in, steering, slash commands, Codex-style
// events) keeps running in the app. Only the agent process moves to the Rust host, as a raw line
// pipe (supervision, process-group kill, redacted stderr, crash explanation).
// ---------------------------------------------------------------------------------------------

const SIGNAL_NAMES: Record<number, string> = {
  1: "SIGHUP",
  2: "SIGINT",
  6: "SIGABRT",
  9: "SIGKILL",
  11: "SIGSEGV",
  15: "SIGTERM",
};

let pipeCounter = 0;

function pipeEnding(event: HostEvent): string {
  if (typeof event.signal === "number") return `signal ${SIGNAL_NAMES[event.signal] ?? event.signal}`;
  if ("code" in event) return `exit code ${typeof event.code === "number" ? event.code : "unknown"}`;
  return "it stopped";
}

/**
 * The `inProcessAgent` opener that runs the ACP agent in the Rust host. Messages cross as parsed
 * ACP messages (the SDK's `ndJsonStream` shape), one JSON line each way.
 */
export function rustAcpAgent(
  host: RustProviderHost,
  cli: AgentCliInfo,
  options: Pick<AcpProviderOptions, "argv" | "env" | "extraEnv" | "provider" | "confine" | "privateTemp">,
): (stream: Parameters<NonNullable<AcpProviderOptions["inProcessAgent"]>>[0], hooks: InProcessHooks) => InProcessAgent {
  return (stream, hooks) => {
    const name = `acp-${++pipeCounter}`;
    // Same launch steps as the TS connection: launcher rewrite, then confinement, then the private temp folder.
    const direct = cliSpawnTarget(cli.executable, options.argv);
    const target = options.confine ? options.confine(direct) : direct;
    let temp: ReturnType<typeof createProviderTemp> | null = null;
    try {
      temp = options.privateTemp ? createProviderTemp({ ...options.privateTemp, provider: options.provider }) : null;
    } catch (error) {
      queueMicrotask(() => hooks.exit("it could not start", error instanceof Error ? error.message : String(error)));
      return { close: () => undefined };
    }
    const disposeTemp = () => {
      temp?.dispose();
      temp = null;
    };
    const writer = stream.writable.getWriter();
    const reader = stream.readable.getReader();
    let closed = false;
    host.subscribe(name, (event) => {
      if (event.event === "line") {
        try {
          void writer.write(JSON.parse(String(event.line))).catch(() => undefined);
        } catch {
          hooks.diagnostic(`Ignored an ACP output line that is not JSON.`);
        }
      } else if (event.event === "diagnostic") hooks.diagnostic(String(event.message));
      else if (event.event === "exit") {
        host.unsubscribe(name);
        disposeTemp();
        hooks.exit(pipeEnding(event), typeof event.detail === "string" ? event.detail : null);
        void writer.close().catch(() => undefined);
      }
    });
    host
      .call("open", {
        client: name,
        kind: "pipe",
        executable: target.command,
        args: target.args,
        prepared: target.windowsVerbatimArguments,
        env: { ...cliPathEnvironment(cli), ...options.env, ...options.extraEnv?.(), ...temp?.env },
        label: options.provider,
      })
      .catch((error: HostError) => {
        host.unsubscribe(name);
        disposeTemp();
        hooks.exit("it could not start", error.message);
      });
    void (async () => {
      for (;;) {
        const { value, done } = await reader.read();
        if (done || closed) return;
        host.post("write", { client: name, line: JSON.stringify(value) });
      }
    })().catch(() => undefined);
    return {
      close: () => {
        closed = true;
        host.unsubscribe(name);
        void host
          .call("close", { client: name })
          .catch(() => undefined)
          .finally(disposeTemp);
        void reader.cancel().catch(() => undefined);
        void writer.close().catch(() => undefined);
      },
    };
  };
}

/**
 * ACP client whose agent process runs in the Rust host (confinement and the private temp folder
 * are applied by the adapter, see `rustAcpAgent`). Returns null only when the options bring their
 * own in-process agent (OpenCode remote); the caller then builds the normal TS client.
 */
export function createRustAcpClient(
  host: RustProviderHost,
  cli: AgentCliInfo,
  requestTimeoutMs: number,
  options: AcpProviderOptions,
): AcpAgentClient | null {
  if (options.inProcessAgent) return null;
  return new AcpAgentClient(cli, requestTimeoutMs, { ...options, inProcessAgent: rustAcpAgent(host, cli, options) });
}

/** Second switch, on top of CODEBOT_RUST_PROVIDERS: use the Rust ACP facade (off by default). */
export function rustAcpFacadeEnabled(env: NodeJS.ProcessEnv = process.env): boolean {
  const value = env.CODEBOT_RUST_ACP_FACADE?.trim().toLowerCase();
  return rustProvidersEnabled(env) && (value === "1" || value === "true" || value === "on");
}

/** The key the host uses to pick the Rust flavor for `flavor` (a custom agent's command decides it). */
function facadeFlavorKey(flavor: AcpProviderOptions["flavor"]): string {
  if (flavor === DEVIN_ACP_FLAVOR) return "devin";
  if (flavor === KIMI_ACP_FLAVOR) return "kimi";
  if (flavor === OPENCODE_ACP_FLAVOR) return "opencode";
  for (const command of ["omp", "hermes", "kimi", "kiro-cli"])
    if (flavor === customAgentFlavor(command)) return `custom:${command}`;
  return "custom";
}

/** What starts the agent process: the final command (launcher rewrite and confinement applied) and its environment. */
interface RustAcpLaunch {
  executable: string;
  args: readonly string[];
  env: Record<string, string>;
  /** Sent to the host as `prepared`. */
  prepared?: boolean | undefined;
  lostTurnsCommand?: { executable: string; args: readonly string[]; windowsVerbatim: boolean } | undefined;
}

/** The built-in Kimi provider: Rust reads its usage (`readKimiUsage`) and checks its saved sign-in (`kimiSavedSignInCheck`). */
interface RustKimiAccount {
  python: boolean;
  signInCheck: boolean;
  /** `context.agentEnvironment()`, read again for each request like the TS readers do. */
  agentEnvironment: () => Readonly<Record<string, string>> | undefined;
}

/** What only some built-in providers give the facade (see `createRustAcpFacadeClient`). */
export interface RustFacadeExtras {
  kimi?: { python: boolean; agentEnvironment: () => Readonly<Record<string, string>> | undefined } | undefined;
  /** The built-in OpenCode provider: Rust reads its Go usage and its key checks (`opencode_usage`). */
  opencode?: RustOpenCodeAccount | undefined;
}

/** The built-in OpenCode provider's account readers in the host (`OpenCodeAccount`): the app's agent environment and
 * saved key of now (`context.agentEnvironment()`, `context.apiKey("opencode")`). */
interface RustOpenCodeAccount {
  agentEnvironment: () => Readonly<Record<string, string>> | undefined;
  apiKey: () => string | null;
}

export interface RustAcpFacadeOptions extends RustAcpLaunch {
  /** Made again at each start, as the TS connection does (`confine`, `extraEnv`); without it the fields above are used. */
  launch?: (() => RustAcpLaunch) | undefined;
  label: string;
  provider: string;
  flavor: string;
  discoveryCwd: string;
  requestTimeoutMs: number;
  /** The agent's MCP servers in ACP form for one thread (`agentId`, `computerUse` of the thread request; `bridgeCount` own servers follow). */
  mcpServers?: (thread: {
    agentId: string | null;
    computerUse: boolean;
    bridgeCount: number;
    cwd: string;
  }) => Promise<readonly AcpMcpServer[]>;
  /** Flavor `relayStdioMcpServers`: the stdio servers of `mcpServers` go to the agent through TS relays (`StdioRelayPool`). */
  stdioRelays?: StdioRelayPool | undefined;
  turnStallMs?: number;
  allowNoModels?: boolean;
  noModelsWhenSignedOut?: boolean;
  signInMessage?: string;
  /** Add the catalog tools to the app's own tool namespaces (`catalogAsMcpTools` of the flavor). */
  catalogAsMcpTools?: boolean;
  /** Shrinks big images before they are sent (`fitImage` of the provider options). */
  fitImage?: ImageFitter | null | undefined;
  /** One bridge folder key per working directory (flavor `mcpServersPerDirectory`). */
  mcpServersPerDirectory?: boolean;
  /** The agent's flavor object (flags the app reads from the client: compaction, provisional answers, MCP naming). */
  flavorFlags?: Pick<
    AcpFlavor,
    | "contextCompaction"
    | "compactsItself"
    | "streamAnswerBeforePromptReturns"
    | "promptOpenForBackgroundTasks"
    | "mcpToolsFixedAtStart"
    | "mcpServerName"
  >;
  /** Private temp folder of the agent process (created at start, removed at stop or exit). */
  privateTemp?: AcpProviderOptions["privateTemp"];
  /** `servesModel`: false for a model whose saved endpoint was removed (the turn is refused). */
  servesModel?: ((model: string) => boolean) | undefined;
  /** The app's stored history (`AcpHistoryPersistence`): finished turns are appended, reads merge stored and replayed turns. */
  history?: AcpHistoryPersistence | undefined;
  /** Replaces secrets in diagnostics that the provider options name. */
  redactValues?: (() => readonly string[]) | undefined;
  kimi?: RustKimiAccount | undefined;
  opencode?: RustOpenCodeAccount | undefined;
  /** `modelName` of the provider options: the shown name of each listed model. */
  modelName?: ((id: string, name: string) => string) | undefined;
  /** `profileGeneration`: a client for tool-less profile turns; the host cancels every permission request. */
  profileGeneration?: boolean | undefined;
}

const IMAGE_FIT_BYTES = 1024 * 1024;
const LOST_TURNS_SESSION = "{sessionId}";

/**
 * ACP client whose whole facade runs in Rust (`AcpFacade` in the host, kind `acp-facade`): the TS side only
 * forwards `request`/`respond` and re-emits the events. Served by Rust: initialize, account/read,
 * account/rateLimits/read, model/list, thread/start|resume|read (model, effort, tools), turn/start|steer|interrupt
 * (text, attached files, images, session settings), the session settings read/write, slash commands.
 * Done here, in TS: the app's own MCP bridge (the `LocalMcpBridge` HTTP server and its tool calls go to the
 * app as `item/tool/call` requests), per-thread MCP servers, and the image fitter.
 * Also served: developer instructions and turn context blocks (`turnContext = true`), release of a thread, the app's
 * history store (`history.append`/`read`), `servesModel`, confinement and the private temp folder, unsent background
 * turns and task turns (Kimi), subagent cards of ACP subagent tools, profile clients, and the built-in Kimi account
 * readers (usage, saved sign-in check).
 * Not served (the options or the flavor make `createRustAcpFacadeClient` pick the TS client): other provider specific
 * account readers, saved key checks, endpoint rewrites, wake turns after the prompt ends, child sessions, stdio relays.
 * See `69bec9a41:docs/rust-migration/status/p3-providers.md`.
 */
export class RustAcpFacadeClient extends EventEmitter<RustClientEvents> implements Partial<AgentClient> {
  /** The app puts memories, teammates, instruction files and saved logins in front of each turn, not in the instructions. */
  readonly turnContext = true;
  readonly provider: AgentProvider;
  readonly #host: RustProviderHost;
  readonly #options: RustAcpFacadeOptions;
  readonly #name = `acp-facade-${++clientCounter}`;
  readonly #aborts = new Map<string, AbortController>();
  readonly #bridge = new LocalMcpBridge();
  readonly #bridgeSessions = new Map<string, LocalMcpSession>();
  /** The stdio relays of each open thread (`stdioRelays`). */
  readonly #relays = new Map<string, RelayedServers>();
  readonly #bridgeRequests = new Set<string>();
  readonly #toolRequests = new PendingServerRequests((request) => {
    this.#bridgeRequests.add(String(request.id));
    this.emit("request", request);
  });
  readonly #activeTurns = new Map<string, string>();
  /** Turns that completed before their `turn/start` answer was seen (see `#noteStartedTurn`). */
  readonly #finishedTurns = new Set<string>();
  /** Threads whose `turn/start` is on its way (`runsTurn` is true then). */
  readonly #openingTurns = new Map<string, number>();
  readonly #openThreads = new Set<string>();
  /** `computerUse` each bridge session was made for. */
  readonly #computerUse = new Map<string, boolean>();
  /** Threads that keep their history in the app's store (`persistSession !== false`). */
  readonly #keepsHistory = new Map<string, boolean>();
  /** Turns whose history could not be saved: their `turn/completed` says failed. */
  readonly #unsaved = new Set<string>();
  #deliveries: Promise<void> = Promise.resolve();
  #temp: ReturnType<typeof createProviderTemp> | null = null;
  #imageInput = false;
  #reopens = false;
  #running = false;
  #opened: Promise<unknown> | null = null;

  constructor(host: RustProviderHost, options: RustAcpFacadeOptions) {
    super();
    this.#host = host;
    this.#options = options;
    this.provider = options.provider as AgentProvider;
  }

  get running(): boolean {
    return this.#running;
  }

  /** `AcpAgentClient.imageInput`: the agent takes images in a prompt (known after `initialize`). */
  readonly imageInput = (): boolean => this.#imageInput;

  get contextCompaction(): "handoff" | "unsupported" {
    return this.#options.flavorFlags?.contextCompaction ?? "unsupported";
  }
  get compactsItself(): boolean {
    return this.#options.flavorFlags?.compactsItself === true;
  }
  get provisionalAnswers(): boolean {
    const flavor = this.#options.flavorFlags;
    return flavor?.streamAnswerBeforePromptReturns === true && !flavor.promptOpenForBackgroundTasks;
  }
  readonly mcpToolsFixedAtStart = (): boolean => this.#options.flavorFlags?.mcpToolsFixedAtStart === true;
  readonly catalogAsMcpTools = (): boolean => this.#options.catalogAsMcpTools === true;
  readonly sessionMcpServerName = (config: McpServerConfig, _cwd: string): string => {
    const own = [...this.#bridgeSessions.values()].flatMap((session) =>
      session.servers.map((server) => String((server as { name?: unknown }).name)),
    );
    return acpMcpServerName(config, own, this.#options.flavorFlags?.mcpServerName);
  };
  /** `canReleaseProcess`: no thread is open, or the agent can open the sessions again. */
  canReleaseProcess(): boolean {
    return this.#openThreads.size === 0 || this.#reopens;
  }
  /** Background work and wake turns are not modeled: the Rust facade never holds a quiet thread. */
  runsBackgroundWork(): boolean {
    return false;
  }
  wakesAfterBackgroundWork(): Effect.Effect<boolean, ProviderClientOperationError> {
    return Effect.succeed(false);
  }
  /** `releaseIdleThreads`: the facade closes the sessions of idle threads; the next use opens them again. */
  releaseIdleThreads(): Effect.Effect<void, ProviderClientOperationError> {
    return Effect.tryPromise({
      try: async () => {
        if (!this.#running) return;
        await this.#opened;
        await this.#host.call("request", { client: this.#name, method: "codebot/releaseIdle", params: {} });
      },
      catch: (cause) => new ProviderClientOperationError({ cause }),
    });
  }
  /** `readUsageText`: a private session of the agent answers the usage prompt; the text is redacted like the TS client does. */
  readonly readUsageText = (
    _model: string,
    prompt: string,
  ): Effect.Effect<string | null, ProviderClientOperationError> =>
    Effect.tryPromise({
      try: async () => {
        if (!this.#running) throw new Error("ACP client is not running.");
        await this.#opened;
        const answer = await this.#host.call("request", {
          client: this.#name,
          method: "codebot/usageText",
          params: { prompt },
        });
        const text = isRecord(answer) && typeof answer.text === "string" ? redactText(answer.text).trim() : "";
        return text === "" ? null : text;
      },
      catch: (cause) =>
        isHostError(cause)
          ? hostFailure(cause, "usage prompt", this.#options.label)
          : new ProviderClientOperationError({ cause }),
    });
  releaseQuietBackgroundThreads(): Effect.Effect<void, ProviderClientOperationError> {
    return Effect.void;
  }
  runsTurn(threadId: string, turnId: string): boolean {
    return this.#openingTurns.has(threadId) || this.#activeTurns.get(threadId) === turnId;
  }
  markTurnsStoppedForShutdown(): void {
    if (this.#running)
      void this.#host
        .call("request", { client: this.#name, method: "codebot/markStopped", params: {} })
        .catch(() => undefined);
  }

  /** `releaseThread`: the app is done with the thread; its turn context, bridge session and ACP session end. */
  readonly releaseThread = (threadId: string): Effect.Effect<void, ProviderClientOperationError> =>
    Effect.tryPromise({
      try: async () => {
        this.#closeThreadBridge(threadId);
        this.#openThreads.delete(threadId);
        this.#keepsHistory.delete(threadId);
        if (!this.#running) return;
        await this.#opened;
        await this.#host.call("request", { client: this.#name, method: "codebot/releaseThread", params: { threadId } });
      },
      catch: (cause) => new ProviderClientOperationError({ cause }),
    });

  #closeThreadBridge(threadId: string): void {
    this.#bridgeSessions.get(threadId)?.close();
    this.#bridgeSessions.delete(threadId);
    this.#computerUse.delete(threadId);
    this.#closeRelays(threadId);
  }

  #closeRelays(threadId: string): void {
    const relays = this.#relays.get(threadId);
    this.#relays.delete(threadId);
    if (relays) Effect.runFork(relays.close);
  }

  /** `callRelayedMcpTool`: a tool of a relayed stdio server, called by the app (see `acp-client.ts`). */
  callRelayedMcpTool(
    externalThreadId: string,
    config: McpServerConfig,
    tool: string,
    args: McpToolArguments,
  ): Effect.Effect<RelayedMcpToolOutcome | null> {
    return this.#relayFor(externalThreadId, config)?.callTool(tool, args) ?? Effect.succeed(null);
  }

  relaysMcpServer(externalThreadId: string, config: McpServerConfig): boolean {
    return this.#relayFor(externalThreadId, config) !== undefined;
  }

  #relayFor(threadId: string, config: McpServerConfig) {
    const relays = this.#relays.get(threadId);
    if (!relays || relays.byName.size === 0) return undefined;
    // The same names as `mcpServers` gave the host (`acpMcpServers` with no own names).
    return relays.byName.get(acpMcpServerName(config, [], this.#options.flavorFlags?.mcpServerName));
  }

  start(): void {
    if (this.#running) return;
    this.#running = true;
    let launch: RustAcpLaunch;
    try {
      launch = this.#options.launch?.() ?? this.#options;
      this.#temp = this.#options.privateTemp
        ? createProviderTemp({ ...this.#options.privateTemp, provider: this.#options.provider })
        : null;
    } catch (error) {
      this.#running = false;
      queueMicrotask(() =>
        this.emit("exit", new AgentProcessExitError(error instanceof Error ? error.message : String(error))),
      );
      return;
    }
    this.#host.subscribe(this.#name, (event) => this.#deliver(event));
    const kimi = this.#options.kimi;
    this.#opened = this.#host
      .call("open", {
        client: this.#name,
        kind: "acp-facade",
        executable: launch.executable,
        args: launch.args,
        ...(launch.prepared === undefined ? {} : { prepared: launch.prepared }),
        recordHistory: this.#options.history?.append !== undefined,
        env: { ...launch.env, ...this.#temp?.env },
        label: this.#options.label,
        provider: this.#options.provider,
        flavor: this.#options.flavor,
        discoveryCwd: this.#options.discoveryCwd,
        allowNoModels: this.#options.allowNoModels === true,
        noModelsWhenSignedOut: this.#options.noModelsWhenSignedOut === true,
        signInMessage: this.#options.signInMessage ?? "",
        ...(this.#options.turnStallMs === undefined ? {} : { turnStallMs: this.#options.turnStallMs }),
        ...(launch.lostTurnsCommand ? { lostTurnsCommand: launch.lostTurnsCommand } : {}),
        ...(kimi
          ? {
              kimi: {
                python: kimi.python,
                signInCheck: kimi.signInCheck,
                agentEnvironment: { ...kimi.agentEnvironment() },
              },
            }
          : {}),
        ...(this.#options.opencode
          ? {
              opencode: {
                agentEnvironment: { ...this.#options.opencode.agentEnvironment() },
                apiKey: this.#options.opencode.apiKey(),
              },
            }
          : {}),
        profileGeneration: this.#options.profileGeneration === true,
        timeoutMs: this.#options.requestTimeoutMs,
      })
      .catch((error: HostError) => {
        this.#running = false;
        this.#disposeTemp();
        this.emit("exit", new AgentProcessExitError(error.message));
      });
  }

  #disposeTemp(): void {
    this.#temp?.dispose();
    this.#temp = null;
  }

  readonly stop = (): Effect.Effect<void, ProviderClientOperationError> =>
    Effect.tryPromise({
      try: async () => {
        if (!this.#running) return;
        this.#running = false;
        this.#closeBridge();
        this.#openThreads.clear();
        await this.#opened;
        await this.#host.call("close", { client: this.#name });
        this.#host.unsubscribe(this.#name);
        this.#disposeTemp();
      },
      catch: (cause) => new ProviderClientOperationError({ cause }),
    });

  #closeBridge(): void {
    this.#toolRequests.rejectAll("ACP session stopped.");
    for (const session of this.#bridgeSessions.values()) session.close();
    this.#bridgeSessions.clear();
    this.#computerUse.clear();
    for (const threadId of [...this.#relays.keys()]) this.#closeRelays(threadId);
    void runCauseEffect(this.#bridge.close()).catch(() => undefined);
  }

  readonly request = <T>(
    method: string,
    params: unknown,
    decoder: ResponseDecoder<T>,
    timeoutMs?: number,
  ): Effect.Effect<T, ProviderClientOperationError> =>
    Effect.tryPromise({
      try: async () => {
        await this.#opened;
        const turnThread =
          method === "turn/start" && isRecord(params) && typeof params.threadId === "string" ? params.threadId : null;
        if (turnThread !== null) this.#openingTurns.set(turnThread, (this.#openingTurns.get(turnThread) ?? 0) + 1);
        try {
          if (turnThread !== null) await this.#requireServedModel(turnThread);
          const prepared = await this.#prepare(method, params);
          let result: unknown;
          try {
            result = await this.#host.call("request", {
              client: this.#name,
              method,
              params: this.#withAgentEnvironment(prepared.params),
              ...(timeoutMs === undefined ? {} : { timeoutMs }),
            });
          } catch (error) {
            prepared.failed();
            throw error;
          }
          await prepared.done(result);
          if (turnThread !== null) this.#noteStartedTurn(turnThread, result);
          if (method === "initialize" || method === "model/list") await this.#readCapabilities();
          return decoder(method === "model/list" ? this.#namedModels(result) : result);
        } finally {
          if (turnThread !== null) {
            const left = (this.#openingTurns.get(turnThread) ?? 1) - 1;
            if (left > 0) this.#openingTurns.set(turnThread, left);
            else this.#openingTurns.delete(turnThread);
          }
        }
      },
      catch: (cause) =>
        isHostError(cause)
          ? hostFailure(cause, method, this.#options.label)
          : new ProviderClientOperationError({ cause }),
    });

  /** `modelName`: the listed models get the provider's shown names (`AcpAgentClient.#listModels`). */
  #namedModels(result: unknown): unknown {
    const modelName = this.#options.modelName;
    if (!modelName || !isRecord(result) || !Array.isArray(result.data)) return result;
    return {
      ...result,
      data: result.data.map((model: unknown) =>
        isRecord(model) && typeof model.model === "string"
          ? {
              ...model,
              displayName: modelName(
                model.model,
                typeof model.displayName === "string" ? model.displayName : model.model,
              ),
            }
          : model,
      ),
    };
  }

  /** The Kimi and OpenCode readers in the host read the app's agent environment (and OpenCode's saved key) of now,
   * as `context.agentEnvironment()` and `context.apiKey()` do in TS. */
  #withAgentEnvironment(params: unknown): unknown {
    const kimi = this.#options.kimi;
    const opencode = this.#options.opencode;
    if (!kimi && !opencode) return params;
    const extra = {
      codebotAgentEnvironment: { ...(kimi ?? opencode)?.agentEnvironment() },
      ...(opencode ? { codebotOpenCodeKey: opencode.apiKey() } : {}),
    };
    if (isRecord(params)) return { ...params, ...extra };
    return params === undefined || params === null ? extra : params;
  }

  /**
   * The `turn/started` event and the `turn/start` answer travel on two paths, so the answer can reach the app first.
   * A tool call of the agent right after the answer must still see the turn as the active one (otherwise the bridge
   * reports no turn id and `runsTurn` is false). A turn that already completed is not set again.
   */
  #noteStartedTurn(threadId: string, result: unknown): void {
    if (!isRecord(result) || !isRecord(result.turn) || result.turn.id === undefined) return;
    const key = `${threadId}:${String(result.turn.id)}`;
    if (this.#finishedTurns.delete(key)) return;
    if (!this.#activeTurns.has(threadId)) this.#activeTurns.set(threadId, String(result.turn.id));
  }

  async #readCapabilities(): Promise<void> {
    try {
      const caps = await this.#host.call("request", { client: this.#name, method: "codebot/capabilities", params: {} });
      this.#imageInput = isRecord(caps) && caps.imageInput === true;
      this.#reopens = isRecord(caps) && caps.reopensSessions === true;
    } catch {
      // The next initialize asks again.
    }
  }

  /** `#requireServedModel`: a model whose saved endpoint is gone is refused before the prompt goes out. */
  async #requireServedModel(threadId: string): Promise<void> {
    const serves = this.#options.servesModel;
    if (!serves) return;
    const answer = await this.#host
      .call("request", { client: this.#name, method: "codebot/currentModel", params: { threadId } })
      .catch(() => null);
    const model = isRecord(answer) && typeof answer.model === "string" ? answer.model : null;
    if (model && !serves(model)) throw new Error(sourceText("error.agent.endpointRemoved"));
  }

  /** `readSessionSettings`. */
  readonly readSessionSettings = (
    threadId: string,
  ): Effect.Effect<AgentSessionSettingsSnapshot, ProviderClientOperationError> =>
    this.request("codebot/sessionSettings/read", { threadId }, (value) => value as AgentSessionSettingsSnapshot);

  /** `setSessionSetting`. */
  readonly setSessionSetting = (
    threadId: string,
    configId: string,
    value: AgentSessionSettingValue,
  ): Effect.Effect<AgentSessionSettingsSnapshot, ProviderClientOperationError> =>
    this.request(
      "codebot/sessionSettings/set",
      { threadId, configId, value },
      (result) => result as AgentSessionSettingsSnapshot,
    );

  /**
   * What the Rust facade needs besides the app's params: MCP servers of the thread, the app's own bridge servers
   * (a bridge session per thread), shrunk images.
   */
  async #prepare(
    method: string,
    params: unknown,
  ): Promise<{ params: unknown; done: (result: unknown) => Promise<void>; failed: () => void }> {
    const plain = { params, done: async () => undefined, failed: () => undefined };
    if (!isRecord(params)) return plain;
    if (method === "turn/start" || method === "turn/steer")
      return { ...plain, params: this.#withPreparedImages(params) };
    const history = method === "codebot/historyFragments";
    if (method !== "thread/start" && method !== "thread/resume" && !history) return plain;
    const listed = (Array.isArray(params.dynamicTools) ? params.dynamicTools : []).filter(isDynamicToolNamespace);
    const given = params.channelTools === true ? withChannelTools(listed) : listed;
    const tools: DynamicToolNamespace[] = this.#options.catalogAsMcpTools
      ? withCatalogTools(given, this.provider as never)
      : given;
    const requestedId = typeof params.threadId === "string" ? params.threadId : null;
    const computerUse = computerUseParam(params);
    if (
      requestedId !== null &&
      this.#bridgeSessions.has(requestedId) &&
      this.#computerUse.get(requestedId) !== computerUse &&
      !this.#activeTurns.has(requestedId)
    ) {
      // The host closes an idle thread whose computer use changed; its bridge session goes with it.
      this.#closeThreadBridge(requestedId);
    }
    const kept = requestedId === null ? undefined : this.#bridgeSessions.get(requestedId);
    let created: LocalMcpSession | null = null;
    let threadId = requestedId;
    if (tools.length > 0 && !kept) {
      const cwd = typeof params.cwd === "string" ? params.cwd : undefined;
      created = await runCauseEffect(
        this.#bridge.createSession(
          requestedId ?? randomUUID(),
          tools,
          () => (threadId === null ? null : (this.#activeTurns.get(threadId) ?? null)),
          (call, signal, detachAfterMs, subagent) => this.#callTool(call, signal, detachAfterMs, subagent),
          this.#options.mcpServersPerDirectory ? cwd : undefined,
        ),
      );
    }
    const session = kept ?? created;
    const bridgeServers = session ? session.servers : [];
    const threadCwd = typeof params.cwd === "string" ? params.cwd : this.#options.discoveryCwd;
    const configured = this.#options.mcpServers
      ? await this.#options.mcpServers({
          agentId: mcpAgentParam(params),
          computerUse: computerUseParam(params),
          bridgeCount: bridgeServers.length,
          cwd: threadCwd,
        })
      : undefined;
    const pool = this.#options.stdioRelays;
    let relayed: RelayedServers | null = null;
    if (pool && configured && configured.length > 0) {
      try {
        relayed = await runCauseEffect(pool.relay(configured, threadCwd));
      } catch (error) {
        created?.close();
        throw error;
      }
    }
    const codebotMcpServers = relayed ? relayed.servers : configured;
    const file = params.instructionsFile;
    // The app's `redactText` runs here; the host only escapes the tags (`acp_context`).
    const instructionsFile =
      isRecord(file) && typeof file.text === "string"
        ? { instructionsFile: { ...file, text: redactText(file.text) } }
        : {};
    const keeps = params.persistSession !== false;
    return {
      params: {
        ...params,
        ...instructionsFile,
        dynamicTools: tools,
        codebotBridgeServers: bridgeServers,
        ...(codebotMcpServers === undefined ? {} : { codebotMcpServers }),
      },
      done: async (result) => {
        const opened = isRecord(result) && result.opened === true;
        const id = history
          ? opened
            ? requestedId
            : null
          : isRecord(result) && isRecord(result.thread) && typeof result.thread.id === "string"
            ? result.thread.id
            : null;
        if (id === null) {
          if (history) created?.close();
          if (relayed) Effect.runFork(relayed.close);
          return;
        }
        if (relayed) {
          // The new set holds its relays first, so a relay the old set shares stays up.
          const old = this.#relays.get(id);
          this.#relays.set(id, relayed);
          if (old) Effect.runFork(old.close);
        }
        threadId = id;
        this.#openThreads.add(id);
        this.#keepsHistory.set(id, keeps);
        this.#computerUse.set(id, computerUse);
        if (created) {
          created.setThreadId(id);
          this.#bridgeSessions.set(id, created);
        }
      },
      failed: () => {
        created?.close();
        if (relayed) Effect.runFork(relayed.close);
      },
    };
  }

  #withPreparedImages(params: Record<string, unknown>): Record<string, unknown> {
    const fitToLimit = this.#options.fitImage;
    if (!fitToLimit || !Array.isArray(params.input)) return params;
    const input = params.input.map((item: unknown) => {
      if (!isRecord(item) || item.type !== "localImage" || typeof item.path !== "string") return item;
      try {
        if (statSync(item.path).size <= IMAGE_FIT_BYTES) return item;
        const fitted = fitToLimit(readFileSync(item.path));
        const match =
          fitted && typeof fitted === "object" ? /^data:([^;,]+);base64,(.*)$/su.exec(fitted.dataUrl) : null;
        return match?.[1] && match[2]
          ? { type: "preparedImage", path: item.path, mimeType: match[1], data: match[2] }
          : item;
      } catch {
        return item;
      }
    });
    return { ...params, input };
  }

  /** A tool call of the agent through the app's MCP bridge: the app answers it like any `item/tool/call`. */
  #callTool(
    call: { threadId: string; turnId: string; callId: string; namespace: string; tool: string; arguments: unknown },
    signal: AbortSignal,
    detachAfterMs: number | undefined,
    subagent: boolean,
  ) {
    const own = this.#activeTurns.get(call.threadId) === call.turnId;
    const report = (phase: "start" | "end") =>
      own
        ? this.#host
            .call("request", {
              client: this.#name,
              method: "codebot/toolCall",
              params: { threadId: call.threadId, turnId: call.turnId, phase },
            })
            .catch(() => undefined)
        : undefined;
    void report("start");
    return this.#toolRequests.call("item/tool/call", call, signal, detachAfterMs, undefined, subagent).pipe(
      Effect.ensuring(Effect.sync(() => void report("end"))),
      Effect.map((result) => result as never),
    );
  }

  notify(): void {
    // ACP agents get their notifications from the facade (cancel on turn/interrupt).
  }

  respond(id: RequestId, result: unknown): void {
    this.#aborts.delete(String(id));
    if (this.#bridgeRequests.delete(String(id))) {
      this.#toolRequests.resolve(id, result);
      return;
    }
    void this.#host.call("respond", { client: this.#name, requestId: id, result }).catch(() => undefined);
  }

  respondError(id: RequestId, error?: RpcError): void {
    this.#aborts.delete(String(id));
    if (this.#bridgeRequests.delete(String(id))) {
      this.#toolRequests.reject(id, error ?? { code: -32603, message: "The app could not answer." });
      return;
    }
    // A question the app cannot answer is declined.
    void this.#host.call("respond", { client: this.#name, requestId: id, result: {} }).catch(() => undefined);
  }

  /** Events reach the app in order; with a history store a turn is saved before its `turn/completed` goes out. */
  #deliver(event: HostEvent): void {
    if (this.#options.history?.append === undefined) {
      void this.#onEvent(event);
      return;
    }
    this.#deliveries = this.#deliveries.then(() => this.#onEvent(event)).catch(() => undefined);
  }

  /** `history.append` of the finished turn (the host sends `codebot/historyTurn` before `turn/completed`). */
  async #saveTurn(params: unknown): Promise<void> {
    const append = this.#options.history?.append;
    if (!append || !isRecord(params) || typeof params.threadId !== "string" || typeof params.turnId !== "string")
      return;
    if (this.#keepsHistory.get(params.threadId) === false) return;
    const fragment = {
      turnId: params.turnId,
      status: typeof params.status === "string" ? params.status : undefined,
      startedAt: typeof params.startedAt === "number" ? params.startedAt : undefined,
      items: Array.isArray(params.items) ? params.items : [],
      complete: true,
    } as ProviderHistoryFragment;
    try {
      await runCauseEffect(append(params.threadId, fragment));
    } catch (cause) {
      this.emit("diagnostic", this.#redact(`ACP history persistence failed: ${String(cause)}`), { duringStop: false });
      this.#unsaved.add(`${params.threadId}:${params.turnId}`);
    }
  }

  #redact(text: string): string {
    let result = redactText(text);
    for (const value of this.#options.redactValues?.() ?? [])
      if (value.length >= 4) result = result.split(value).join("[redacted]");
    return result;
  }

  async #onEvent(event: HostEvent): Promise<void> {
    switch (event.event) {
      case "notification": {
        const params = event.params;
        if (event.method === "codebot/historyTurn") {
          await this.#saveTurn(params);
          return;
        }
        if (
          event.method === "turn/completed" &&
          isRecord(params) &&
          isRecord(params.turn) &&
          typeof params.threadId === "string"
        ) {
          const key = `${params.threadId}:${String(params.turn.id)}`;
          if (this.#unsaved.delete(key)) {
            this.#activeTurns.delete(params.threadId);
            this.emit("notification", {
              method: "turn/completed",
              params: { ...params, turn: { ...params.turn, status: "failed" } },
            });
            return;
          }
        }
        if (isRecord(params)) {
          if (event.method === "turn/started" && isRecord(params.turn) && typeof params.threadId === "string")
            this.#activeTurns.set(params.threadId, String(params.turn.id));
          if (event.method === "turn/completed" && isRecord(params.turn) && typeof params.threadId === "string") {
            this.#finishedTurns.add(`${params.threadId}:${String(params.turn.id)}`);
            if (this.#finishedTurns.size > 64)
              this.#finishedTurns.delete(this.#finishedTurns.values().next().value as string);
            this.#activeTurns.delete(params.threadId);
          }
        }
        this.emit("notification", { method: String(event.method), params: event.params });
        return;
      }
      case "request": {
        const id = String(event.id);
        const controller = new AbortController();
        this.#aborts.set(id, controller);
        this.emit("request", { method: String(event.method), id, params: event.params, signal: controller.signal });
        return;
      }
      case "diagnostic":
        this.emit("diagnostic", this.#redact(String(event.message)), { duringStop: false });
        return;
      case "exit":
        this.#running = false;
        this.#closeBridge();
        this.#openThreads.clear();
        this.#disposeTemp();
        this.emit(
          "exit",
          event.byClient === true
            ? new Error(String(event.message))
            : new AgentProcessExitError(String(event.message), typeof event.detail === "string" ? event.detail : null),
        );
        return;
      default:
    }
  }

  /** `readHistory`: the app's stored turns and the agent's replay (`session/load`), merged like the TS client does. */
  readonly readHistory = (
    request: ProviderHistoryRequest,
    consume: ProviderHistoryConsumer,
  ): Effect.Effect<void, ProviderClientOperationError> => {
    const self = this;
    return Effect.gen(function* () {
      const history = self.#options.history;
      const reader = history?.read;
      const append = history?.append;
      const complete = history?.complete;
      const stored = request.providerOnly ? undefined : reader;
      if (request.providerOnly && complete && (yield* complete(request))) return;
      const durableReplay = append && reader;
      let storedStopped = false;
      const readStored = (storedRequest: ProviderHistoryRequest) =>
        reader
          ? reader(storedRequest, (fragment) =>
              consume(fragment).pipe(
                Effect.tap((continueReading) =>
                  Effect.sync(() => {
                    storedStopped = !continueReading;
                  }),
                ),
              ),
            )
          : Effect.void;
      if (stored && !durableReplay) {
        yield* readStored(request);
        if (storedStopped) return;
        if (complete && (yield* complete(request))) return;
      } else if (stored && durableReplay) {
        if (complete && (yield* complete(request))) {
          yield* readStored(request);
          return;
        }
      }
      if (!request.cwd) {
        if (stored && durableReplay) yield* readStored(request);
        return;
      }
      const cwd = request.cwd;
      yield* self.request(
        "initialize",
        { clientInfo: { name: "codebot", title: "CodeBot", version: "0.1.0" } },
        (value) => value,
      );
      const replay = yield* self
        .request(
          "codebot/historyFragments",
          { threadId: request.threadId, cwd, items: request.items, dynamicTools: visibleDynamicTools(self.provider) },
          (value) => value,
        )
        .pipe(
          Effect.catchIf(
            (error) =>
              /ACP session not found/u.test(String(error.cause instanceof Error ? error.cause.message : error.cause)),
            () => Effect.succeed({ fragments: null }),
          ),
        );
      const fragments =
        isRecord(replay) && Array.isArray(replay.fragments) ? (replay.fragments as ProviderHistoryFragment[]) : null;
      if (fragments === null) {
        if (stored && durableReplay) yield* readStored(request);
        return;
      }
      const sink =
        durableReplay && append
          ? (fragment: ProviderHistoryFragment) => append(request.threadId, fragment).pipe(Effect.as(true))
          : consume;
      for (const fragment of fragments) if (!(yield* sink(fragment))) break;
      const hasUpdates = isRecord(replay) && replay.hasUpdates === true;
      if (durableReplay && (!request.providerOnly || hasUpdates)) {
        yield* readStored({ threadId: request.threadId, items: request.items, cwd });
      }
    });
  };
}

/**
 * The Rust-facade client for an ACP agent, or null when the options need something the facade does not
 * serve (an in-process agent, provider specific account code, a stdio relay): the caller then uses the pipe client.
 * `extras.kimi` lets Rust run the built-in Kimi provider's `readRateLimits` and `savedSignInCheck`.
 */
export function createRustAcpFacadeClient(
  host: RustProviderHost,
  cli: AgentCliInfo,
  requestTimeoutMs: number,
  options: AcpProviderOptions,
  extras: RustFacadeExtras = {},
): RustAcpFacadeClient | null {
  if (options.inProcessAgent || options.mediaGeneration) return null;
  const flavor = options.flavor;
  const flavorKey = facadeFlavorKey(flavor);
  const opencode =
    extras.opencode && options.provider === "opencode" && flavorKey === "opencode" ? extras.opencode : undefined;
  // The stdio relays of the app's MCP servers stay in TS (`StdioRelayPool`); only OpenCode is checked on the facade.
  if (flavor.relayStdioMcpServers && !opencode) return null;
  const watchesBackground = flavor.unsentBackgroundTurns || flavor.unsentTaskTurns;
  if (
    (watchesBackground && flavorKey !== "custom:kimi" && flavorKey !== "kimi" && !opencode) ||
    flavor.wakesAfterPromptEnds ||
    flavor.selfWakeTools
  )
    return null;
  if (
    flavor.sdkHarness ||
    flavor.approvedEditSweep ||
    (flavor.childSessionUpdates && !opencode) ||
    flavor.restartNoticeOnReload
  )
    return null;
  const kimi =
    extras.kimi && options.provider === "kimi" && flavorKey === "kimi"
      ? {
          python: extras.kimi.python,
          signInCheck: options.savedSignInCheck !== undefined,
          agentEnvironment: extras.kimi.agentEnvironment,
        }
      : undefined;
  // Provider specific sign-in and account code runs in the TS client against its own connection.
  if (options.authenticate || options.readAccount) return null;
  if ((options.readRateLimits && !kimi && !opencode) || (options.savedSignInCheck && !kimi)) return null;
  if (
    options.savedKeyRefusedMessage ||
    options.authBlockedMessage ||
    options.additionalModels ||
    (options.modelName && !opencode)
  )
    return null;
  // `customEndpoint` of OpenCode is handled only without custom endpoints (`RustOpenCodeAccount` callers check).
  if (options.encodesModelIds || (options.customEndpoint && !opencode)) return null;
  // Same launch steps as the TS connection, at each start: launcher rewrite, then confinement and `extraEnv`.
  const launch = (): RustAcpLaunch => {
    const direct = cliSpawnTarget(cli.executable, options.argv);
    const target = options.confine ? options.confine(direct) : direct;
    const discard = flavor.lostTurns
      ? cliSpawnTarget(cli.executable, flavor.lostTurns.discard(LOST_TURNS_SESSION))
      : null;
    const discardTarget = discard && options.confine ? options.confine(discard) : discard;
    return {
      executable: target.command,
      args: target.args,
      prepared: target.windowsVerbatimArguments,
      env: { ...cliPathEnvironment(cli), ...options.env, ...options.extraEnv?.() },
      ...(discardTarget
        ? {
            lostTurnsCommand: {
              executable: discardTarget.command,
              args: discardTarget.args,
              windowsVerbatim: discardTarget.windowsVerbatimArguments === true,
            },
          }
        : {}),
    };
  };
  return new RustAcpFacadeClient(host, {
    ...launch(),
    launch,
    kimi,
    opencode,
    modelName: opencode ? options.modelName : undefined,
    profileGeneration: options.profileGeneration === true,
    privateTemp: options.privateTemp,
    servesModel: options.servesModel,
    history: options.history,
    redactValues: options.redactValues,
    flavorFlags: options.flavor,
    label: options.label ?? options.provider,
    provider: options.provider,
    flavor: flavorKey,
    discoveryCwd: options.discoveryCwd?.() ?? process.cwd(),
    requestTimeoutMs,
    ...(options.turnStallMs === undefined ? {} : { turnStallMs: options.turnStallMs }),
    allowNoModels: options.allowNoModels === true,
    noModelsWhenSignedOut: options.noModelsWhenSignedOut === true,
    signInMessage: options.signInMessage,
    catalogAsMcpTools: options.flavor.catalogAsMcpTools === true,
    fitImage: options.fitImage,
    mcpServersPerDirectory: options.flavor.mcpServersPerDirectory === true,
    stdioRelays:
      flavor.relayStdioMcpServers === true || (flavor.relayStdioMcpServers === "unconfined" && !options.confine)
        ? new StdioRelayPool({
            label: options.label ?? options.provider,
            perDirectory: flavor.mcpServersPerDirectory === true,
            environment: () => {
              const values: Record<string, string> = {};
              for (const [key, value] of Object.entries(process.env)) if (value !== undefined) values[key] = value;
              return Object.assign(values, cliPathEnvironment(cli), options.env, options.extraEnv?.());
            },
            // `#reportFailedMcpServer`: the saved name of the server (the facade gives no own names to `acpMcpServers`).
            reportFailed: (_cwd, name, detail) => {
              const configured = options
                .mcpServers?.()
                .find((config) => acpMcpServerName(config, [], flavor.mcpServerName) === name);
              options.reportMcpDrops?.(options.provider, [
                { name: configured?.name ?? name, reason: "failed_to_start", detail },
              ]);
            },
          })
        : undefined,
    mcpServers: async ({ agentId, computerUse, bridgeCount }) => {
      const configs = options.mcpServers?.(agentId) ?? [];
      if (configs.length === 0) return [];
      const usable = await runCauseEffect(
        usableMcpServers(
          agentMcpServers(configs, computerUse),
          options.mcpToolRuntimes?.(),
          options.mcpEndpoint,
          agentId,
        ),
      );
      const limit = Math.max(0, (options.flavor.mcpServerLimit ?? Number.POSITIVE_INFINITY) - bridgeCount);
      const relaysStdio =
        options.flavor.relayStdioMcpServers === true ||
        (options.flavor.relayStdioMcpServers === "unconfined" && !options.confine);
      const handoff = acpMcpServers(usable, [], options.flavor.mcpServerName, relaysStdio, limit);
      options.reportMcpDrops?.(options.provider, handoff.dropped);
      return handoff.servers;
    },
  });
}

let sharedHost: RustProviderHost | null = null;

/** One host for the whole app. It stops its CLIs when the app's stdin pipe closes (app exit). */
export function sharedProviderHost(): RustProviderHost {
  sharedHost ??= new RustProviderHost();
  return sharedHost;
}

export async function shutdownSharedProviderHost(): Promise<void> {
  const host = sharedHost;
  sharedHost = null;
  await host?.shutdown();
}
