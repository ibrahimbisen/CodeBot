// Client for the `codebot-core` sidecar: newline-delimited JSON over stdio.
// Messages: see crates/bridge/src/protocol.rs. This file has no Electron imports, so tests run in Node.
import { type ChildProcessWithoutNullStreams, spawn } from "node:child_process";
import { StringDecoder } from "node:string_decoder";

class RustBridgeError extends Error {
  override name = "RustBridgeError";
}
/** The sidecar is not running (not started, restarting, stopped, or failed). */
export class RustBridgeUnavailableError extends RustBridgeError {
  override name = "RustBridgeUnavailableError";
}
export class RustBridgeTimeoutError extends RustBridgeError {
  override name = "RustBridgeTimeoutError";
}
/** The sidecar ended while the request was open. */
export class RustBridgeCrashError extends RustBridgeError {
  override name = "RustBridgeCrashError";
}
/** Too many requests are open. Try again later. */
export class RustBridgeBusyError extends RustBridgeError {
  override name = "RustBridgeBusyError";
}
/** The sidecar answered with an error. */
export class RustBridgeRpcError extends RustBridgeError {
  override name = "RustBridgeRpcError";
  constructor(
    readonly code: number,
    message: string,
    readonly data?: unknown,
  ) {
    super(message);
  }
}

export type RustBridgeStatus = "stopped" | "starting" | "ready" | "restarting" | "stopping" | "failed";

export interface RustBridgeLogger {
  info(message: string): void;
  warn(message: string): void;
  error(message: string): void;
}

export type SpawnSidecar = (
  command: string,
  args: readonly string[],
  env: NodeJS.ProcessEnv,
) => ChildProcessWithoutNullStreams;

export interface RustBridgeOptions {
  readonly command: string;
  readonly args?: readonly string[];
  readonly env?: NodeJS.ProcessEnv;
  readonly requestTimeoutMs?: number;
  readonly startTimeoutMs?: number;
  /** Open requests allowed at once. More are rejected with RustBridgeBusyError. */
  readonly maxInflight?: number;
  /** Longest line accepted from the sidecar. A longer line is a protocol error and the sidecar restarts. */
  readonly maxFrameBytes?: number;
  /** Restarts allowed inside `restartWindowMs`. More puts the bridge in `failed`. */
  readonly maxRestarts?: number;
  readonly restartWindowMs?: number;
  readonly restartBaseDelayMs?: number;
  /** Time the sidecar gets to exit after `shutdown`, then SIGTERM, then SIGKILL. */
  readonly stopGraceMs?: number;
  readonly logger?: RustBridgeLogger | undefined;
  readonly spawn?: SpawnSidecar;
}

export interface RequestOptions {
  readonly timeoutMs?: number;
  readonly signal?: AbortSignal;
}

export type RustEventListener = (event: string, payload: unknown) => void;

interface Pending {
  resolve(value: unknown): void;
  reject(error: Error): void;
  timer: NodeJS.Timeout;
  cleanup(): void;
}

const NO_LOGGER: RustBridgeLogger = { info() {}, warn() {}, error() {} };

const defaultSpawn: SpawnSidecar = (command, args, env) =>
  spawn(command, [...args], { env, stdio: ["pipe", "pipe", "pipe"], windowsHide: true });

export class RustBridgeClient {
  private readonly options: Required<Omit<RustBridgeOptions, "logger" | "spawn" | "args" | "env">> & {
    args: readonly string[];
    env: NodeJS.ProcessEnv;
  };
  private readonly logger: RustBridgeLogger;
  private readonly spawnSidecar: SpawnSidecar;
  private readonly pending = new Map<number, Pending>();
  private readonly eventListeners = new Set<RustEventListener>();
  private readonly statusListeners = new Set<(status: RustBridgeStatus) => void>();
  private currentStatus: RustBridgeStatus = "stopped";
  private child: ChildProcessWithoutNullStreams | undefined;
  private nextId = 1;
  private restartTimes: number[] = [];
  private restartTimer: NodeJS.Timeout | undefined;
  private readyWaiters: { resolve(): void; reject(error: Error): void }[] = [];
  private startTimer: NodeJS.Timeout | undefined;

  constructor(options: RustBridgeOptions) {
    this.options = {
      command: options.command,
      args: options.args ?? [],
      env: options.env ?? process.env,
      requestTimeoutMs: options.requestTimeoutMs ?? 30_000,
      startTimeoutMs: options.startTimeoutMs ?? 10_000,
      maxInflight: options.maxInflight ?? 256,
      maxFrameBytes: options.maxFrameBytes ?? 16 * 1024 * 1024,
      maxRestarts: options.maxRestarts ?? 5,
      restartWindowMs: options.restartWindowMs ?? 60_000,
      restartBaseDelayMs: options.restartBaseDelayMs ?? 200,
      stopGraceMs: options.stopGraceMs ?? 2_000,
    };
    this.logger = options.logger ?? NO_LOGGER;
    this.spawnSidecar = options.spawn ?? defaultSpawn;
  }

  get status(): RustBridgeStatus {
    return this.currentStatus;
  }

  get inflight(): number {
    return this.pending.size;
  }

  onEvent(listener: RustEventListener): () => void {
    this.eventListeners.add(listener);
    return () => this.eventListeners.delete(listener);
  }

  onStatus(listener: (status: RustBridgeStatus) => void): () => void {
    this.statusListeners.add(listener);
    return () => this.statusListeners.delete(listener);
  }

  /** Start the sidecar. Resolves when it says it is ready. */
  async start(): Promise<void> {
    if (this.currentStatus === "ready") return;
    if (this.currentStatus === "starting" || this.currentStatus === "restarting") return this.waitReady();
    if (this.currentStatus === "stopping") throw new RustBridgeUnavailableError("The sidecar is stopping.");
    this.restartTimes = [];
    this.launch("starting");
    return this.waitReady();
  }

  async request<Result = unknown>(method: string, params?: unknown, options: RequestOptions = {}): Promise<Result> {
    if (this.currentStatus !== "ready" || !this.child) {
      throw new RustBridgeUnavailableError(`The Rust sidecar is not ready (${this.currentStatus}).`);
    }
    if (this.pending.size >= this.options.maxInflight) {
      throw new RustBridgeBusyError(`More than ${this.options.maxInflight} Rust requests are open.`);
    }
    if (options.signal?.aborted) throw new RustBridgeError("The request was aborted.");
    const child = this.child;
    const id = this.nextId++;
    const timeoutMs = options.timeoutMs ?? this.options.requestTimeoutMs;
    const line = `${JSON.stringify({ id, method, params: params ?? null })}\n`;
    return new Promise<Result>((resolve, reject) => {
      const onAbort = () => {
        this.settle(id, (p) => p.reject(new RustBridgeError("The request was aborted.")));
        this.notifyCancel(id);
      };
      const timer = setTimeout(() => {
        this.settle(id, (p) => p.reject(new RustBridgeTimeoutError(`${method} took longer than ${timeoutMs} ms.`)));
        this.notifyCancel(id);
      }, timeoutMs);
      options.signal?.addEventListener("abort", onAbort, { once: true });
      this.pending.set(id, {
        // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
        resolve: resolve as (value: unknown) => void,
        reject,
        timer,
        cleanup: () => options.signal?.removeEventListener("abort", onAbort),
      });
      // `write` returns false when the pipe is full. The data is queued, so later requests wait on 'drain'
      // only through the inflight limit and the timeout above.
      child.stdin.write(line, (error) => {
        if (error)
          this.settle(id, (p) => p.reject(new RustBridgeCrashError(`Cannot write to the sidecar: ${error.message}`)));
      });
    });
  }

  /** Stop the sidecar: ask it to shut down, close stdin, then SIGTERM, then SIGKILL. */
  async stop(): Promise<void> {
    if (this.restartTimer) clearTimeout(this.restartTimer);
    this.restartTimer = undefined;
    const child = this.child;
    if (!child || this.currentStatus === "stopped") {
      this.setStatus("stopped");
      this.failWaiters(new RustBridgeUnavailableError("The sidecar was stopped."));
      return;
    }
    this.setStatus("stopping");
    this.failWaiters(new RustBridgeUnavailableError("The sidecar was stopped."));
    const exited = new Promise<void>((resolve) => {
      if (child.exitCode !== null || child.signalCode !== null) resolve();
      else child.once("exit", () => resolve());
    });
    const wait = (ms: number) =>
      Promise.race([
        exited.then(() => true),
        new Promise<boolean>((resolve) => {
          const timer = setTimeout(() => resolve(false), ms);
          timer.unref();
        }),
      ]);
    try {
      child.stdin.write(`${JSON.stringify({ id: this.nextId++, method: "shutdown" })}\n`);
      child.stdin.end();
    } catch {}
    if (!(await wait(this.options.stopGraceMs))) {
      this.logger.warn("The Rust sidecar did not exit after shutdown, sending SIGTERM.");
      child.kill("SIGTERM");
      if (!(await wait(this.options.stopGraceMs))) {
        this.logger.error("The Rust sidecar did not exit after SIGTERM, sending SIGKILL.");
        child.kill("SIGKILL");
        await wait(this.options.stopGraceMs);
      }
    }
    this.rejectAll(new RustBridgeUnavailableError("The sidecar was stopped."));
    this.child = undefined;
    this.setStatus("stopped");
  }

  // ---- internals ----

  private launch(next: "starting" | "restarting"): void {
    this.setStatus(next);
    let child: ChildProcessWithoutNullStreams;
    try {
      child = this.spawnSidecar(this.options.command, this.options.args, this.options.env);
    } catch (error) {
      this.onChildGone(undefined, error instanceof Error ? error.message : String(error));
      return;
    }
    this.child = child;
    const decoder = new StringDecoder("utf8");
    let buffer = "";
    child.stdout.on("data", (chunk: Buffer) => {
      if (this.child !== child) return;
      buffer += decoder.write(chunk);
      let newline = buffer.indexOf("\n");
      while (newline >= 0) {
        const line = buffer.slice(0, newline);
        buffer = buffer.slice(newline + 1);
        if (line.length > this.options.maxFrameBytes) {
          this.logger.error("The Rust sidecar sent a line over the size limit, restarting it.");
          buffer = "";
          child.kill("SIGKILL");
          return;
        }
        if (line.trim()) this.handleLine(line);
        newline = buffer.indexOf("\n");
      }
      if (buffer.length > this.options.maxFrameBytes) {
        this.logger.error("The Rust sidecar sent a line over the size limit, restarting it.");
        buffer = "";
        child.kill("SIGKILL");
      }
    });
    child.stderr.on("data", (chunk: Buffer) => {
      for (const line of chunk.toString("utf8").split("\n"))
        if (line.trim()) this.logger.info(`[codebot-core] ${line}`);
    });
    child.stdin.on("error", () => {
      /* A broken pipe also ends the process, which the exit handler sees. */
    });
    child.on("error", (error) => {
      if (this.child === child && child.pid === undefined) this.onChildGone(child, error.message);
    });
    child.on("exit", (code, signal) => {
      if (this.child === child) this.onChildGone(child, `exit code ${code ?? "none"}, signal ${signal ?? "none"}`);
    });
    this.startTimer = setTimeout(() => {
      if (this.child === child && this.currentStatus !== "ready") {
        this.logger.error("The Rust sidecar did not become ready in time.");
        child.kill("SIGKILL");
      }
    }, this.options.startTimeoutMs);
    this.startTimer.unref();
  }

  private handleLine(line: string): void {
    let message: unknown;
    try {
      message = JSON.parse(line);
    } catch {
      this.logger.warn("The Rust sidecar sent a line that is not JSON.");
      return;
    }
    if (typeof message !== "object" || message === null) return;
    // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
    // biome-ignore lint/plugin: Free-form JSON carrier of the IPC bridge; the concrete shapes are checked by the endpoint decoders.
    const record = message as Record<string, unknown>;
    if (typeof record.event === "string") {
      if (record.event === "$/ready") {
        if (this.startTimer) clearTimeout(this.startTimer);
        this.setStatus("ready");
        for (const waiter of this.readyWaiters.splice(0)) waiter.resolve();
        return;
      }
      for (const listener of this.eventListeners) {
        try {
          listener(record.event, record.payload);
        } catch (error) {
          this.logger.error(`A Rust event listener threw: ${error instanceof Error ? error.message : String(error)}`);
        }
      }
      return;
    }
    const id = typeof record.id === "number" ? record.id : undefined;
    if (id === undefined) {
      if (record.error) this.logger.warn(`The Rust sidecar reported an error: ${JSON.stringify(record.error)}`);
      return;
    }
    this.settle(id, (pending) => {
      // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
      const error = record.error as { code?: number; message?: string; data?: unknown } | undefined;
      if (error)
        pending.reject(new RustBridgeRpcError(error.code ?? -32603, error.message ?? "Unknown error", error.data));
      else pending.resolve(record.result);
    });
  }

  private settle(id: number, action: (pending: Pending) => void): void {
    const pending = this.pending.get(id);
    if (!pending) return;
    this.pending.delete(id);
    clearTimeout(pending.timer);
    pending.cleanup();
    action(pending);
  }

  private notifyCancel(id: number): void {
    try {
      this.child?.stdin.write(`${JSON.stringify({ method: "$/cancel", params: { id } })}\n`);
    } catch {}
  }

  private onChildGone(child: ChildProcessWithoutNullStreams | undefined, detail: string): void {
    if (this.startTimer) clearTimeout(this.startTimer);
    if (this.currentStatus === "stopping") return; // stop() finishes the job.
    this.child = undefined;
    this.logger.error(`The Rust sidecar ended (${detail}).`);
    this.rejectAll(new RustBridgeCrashError(`The Rust sidecar ended while the request was open (${detail}).`));
    const now = Date.now();
    this.restartTimes = this.restartTimes.filter((time) => now - time < this.options.restartWindowMs);
    if (this.restartTimes.length >= this.options.maxRestarts) {
      this.setStatus("failed");
      this.failWaiters(new RustBridgeUnavailableError(`The Rust sidecar failed too many times (${detail}).`));
      return;
    }
    const delay = Math.min(this.options.restartBaseDelayMs * 2 ** this.restartTimes.length, 5_000);
    this.restartTimes.push(now);
    this.setStatus("restarting");
    this.restartTimer = setTimeout(() => {
      this.restartTimer = undefined;
      if (this.currentStatus === "restarting") this.launch("restarting");
    }, delay);
    void child;
  }

  private rejectAll(error: Error): void {
    for (const id of [...this.pending.keys()]) this.settle(id, (pending) => pending.reject(error));
  }

  private waitReady(): Promise<void> {
    return new Promise((resolve, reject) => this.readyWaiters.push({ resolve, reject }));
  }

  private failWaiters(error: Error): void {
    for (const waiter of this.readyWaiters.splice(0)) waiter.reject(error);
  }

  private setStatus(status: RustBridgeStatus): void {
    if (this.currentStatus === status) return;
    this.currentStatus = status;
    for (const listener of this.statusListeners) listener(status);
  }
}
