// Starts and stops the Rust sidecar and routes endpoint groups to it. Off unless CODEBOT_RUST_CORE is set.
//
// Wiring in src/main/index.ts:
//   void startRustBridge({ logger })                   // after the main window opens; does nothing when the flag is off
//   registerIpcGroups(routeGroupsToRust({ ... }))      // groups named in CODEBOT_RUST_GROUPS go to Rust, with TS fallback
//   explorer: routeExplorerToRust(explorer, agents)    // the explorer group routes inside its service (see below)
//   await stopRustBridge()                             // in prepareForShutdown (attachRustBridgeToApp is an alternative)
import { existsSync } from "node:fs";
import { join } from "node:path";
import {
  IPC_ENDPOINTS,
  type IpcEndpointGroup,
  isVelmFlushRequest,
  isVelmPendingOpen,
  isVelmStatus,
  type VelmStatus,
  velmOffStatus,
} from "@codebot/contracts/ipc";
import type { RelayExit } from "../../backend/browser-profiles/browser-proxy-relay";
import type { ClaudeAgentClient } from "../../backend/claude-client";
import { agentLaunchPath } from "../../backend/cli";
import { runCauseEffect } from "../../backend/effect-boundary";
import { type ExplorerAgentSource, explorerScopeFolders } from "../explorer/explorer-roots";
import type { ExplorerService } from "../explorer/explorer-service";
import { handlerGuards, routedHandler } from "../ipc/define-ipc-group";
import { type RendererIpcWindow, sendToRenderer } from "../renderer-ipc";
import {
  attachBrowserEgressBridge,
  type BrowserEgressBridge,
  type BrowserEgressBridgeHost,
} from "../team-api/browser-egress-bridge";
import { rustBrowserHost, stopRustBrowserSignals } from "./browser-signals";
import { resolveClaudeHostBinary, rustClaudeEnabled, rustClaudeQueryFactory } from "./claude";
import { RustBridgeClient, type RustBridgeLogger, RustBridgeRpcError, RustBridgeUnavailableError } from "./client";
import { type RustBridgeFlags, readRustBridgeFlags } from "./flags";
import { lazyBridge } from "./messaging-direct";
import { shutdownSharedProviderHost } from "./providers";
import { closeSharedRemoteHost } from "./remote";
import { createRustRuntime, type RustRuntime, rustRuntimeEnabled } from "./runtime";
import {
  attachVelm,
  rustVelmEnabled,
  VELM_EVENTS,
  type VelmLogger,
  type VelmMain,
  velmPlatformSupported,
} from "./velm";
import { withRustExplorer } from "./workspace";

export { RustBridgeClient } from "./client";

const METHOD_NOT_FOUND = -32601;

let active: RustBridgeClient | undefined;
let activeFlags: RustBridgeFlags | undefined;

export function getRustBridge(): RustBridgeClient | undefined {
  return active;
}

/**
 * The sidecar connection while it is ready; undefined while it starts or restarts, after it stopped, and when
 * CODEBOT_RUST_CORE is off. For callers that run their TypeScript path when there is no connection
 * (`useRustWorkflows(readyRustBridge)`), so a sidecar that is not ready costs no failed call and no warning.
 */
export function readyRustBridge(): RustBridgeClient | undefined {
  return active?.status === "ready" ? active : undefined;
}

/**
 * The team "computer" proxy of the Rust browser host (CODEBOT_RUST_BROWSER): each `egress.open` event of the host
 * gets a stream on the member's computer from `exit` (the app passes `BrowserEgressHost.exit`, the same exit the
 * TypeScript browser uses as `computerExit`), piped to the host's loopback bridge; an open that fails is refused at
 * once (`egressRefuse`). Null when no Rust browser host runs. Close the bridge at teardown, before the egress host.
 */
export function attachRustBrowserEgress(
  exit: (memberId: string) => RelayExit,
  host: BrowserEgressBridgeHost | undefined = rustBrowserHost(),
): BrowserEgressBridge | null {
  return host ? attachBrowserEgressBridge(host, exit) : null;
}

/** The renderer calls of Velm, or the status that says why Velm is off in this app. */
export type RustVelmCalls =
  | { readonly api: VelmMain["api"]; readonly offStatus: null }
  | { readonly api: null; readonly offStatus: VelmStatus };

/** Velm in the app (see `rustVelmForApp`). */
export type RustVelmForApp = RustVelmCalls & {
  /** Before quit: the page pushes its edits, then velmd stops. Never throws; gives up after `timeoutMs`. */
  stopForQuit(timeoutMs?: number): Promise<void>;
  detach(): void;
};

export interface RustVelmOptions {
  /** `app.getPath("userData")`: the boards go to `<userData>/velm`. */
  readonly userData: string;
  /** `process.resourcesPath` of a packaged app (velmd in `bin/`). */
  readonly resourcesPath?: string;
  /** Sends a Velm event to the main window's renderer (`velmRendererSender`); false when it was not sent. */
  send(channel: string, payload: unknown): boolean;
  readonly logger?: VelmLogger;
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly platform?: NodeJS.Platform;
  readonly getBridge?: () => RustBridgeClient | undefined;
}

/**
 * Velm (the board app) in the Electron app: on when CODEBOT_VELM and CODEBOT_RUST_CORE are set, on macOS and Windows.
 * The Rust core runs velmd (crate `codebot-velm-host`); `attachVelm` gives it the app's folders before the first
 * renderer call and forwards its events. Off: `offStatus` is what `velm:status` answers, and nothing starts.
 */
export function rustVelmForApp(options: RustVelmOptions): RustVelmForApp {
  const env = options.env ?? process.env;
  const platform = options.platform ?? process.platform;
  const off = (offStatus: VelmStatus): RustVelmForApp => ({
    api: null,
    offStatus,
    stopForQuit: async () => {},
    detach: () => {},
  });
  if (!rustVelmEnabled(env))
    return off(velmOffStatus("VELM_DISABLED", "Velm is off. Set CODEBOT_VELM=1 to turn it on."));
  if (!velmPlatformSupported(platform)) {
    return off(velmOffStatus("VELM_UNSUPPORTED", `Velm is not available on ${platform} yet.`));
  }
  if (!readRustBridgeFlags(env).enabled) {
    options.logger?.warn("Velm needs the Rust core: CODEBOT_VELM is on, but CODEBOT_RUST_CORE is off.");
    return off(velmOffStatus("VELM_DISABLED", "Velm needs the Rust core. Set CODEBOT_RUST_CORE=1 as well."));
  }
  const velm = attachVelm(lazyBridge(options.getBridge ?? getRustBridge), {
    userData: options.userData,
    ...(options.resourcesPath ? { resourcesPath: options.resourcesPath } : {}),
    send: (channel, payload) => options.send(channel, payload),
    ...(options.logger ? { logger: options.logger } : {}),
  });
  return {
    api: velm.api,
    offStatus: null,
    stopForQuit: (timeoutMs) => velm.stopForQuit(timeoutMs),
    detach: () => velm.detach(),
  };
}

/**
 * The `send` of `rustVelmForApp`: a Velm event of the core, checked against its contract shape, to the main window's
 * renderer. False when the event was not sent (no window, a renderer that is loading, an unknown or broken event).
 */
export function velmRendererSender(
  getWindow: () => RendererIpcWindow | null | undefined,
): (channel: string, payload: unknown) => boolean {
  // The core's event names (`VELM_EVENTS`) are the channels of the `velm` group's events (a contract test checks it).
  return (channel, payload) => {
    switch (channel) {
      case VELM_EVENTS.changed:
        return isVelmStatus(payload) && sendToRenderer(getWindow(), IPC_ENDPOINTS.velm.changed, payload);
      case VELM_EVENTS.openRequested:
        return isVelmPendingOpen(payload) && sendToRenderer(getWindow(), IPC_ENDPOINTS.velm.openRequested, payload);
      case VELM_EVENTS.flushRequested:
        return isVelmFlushRequest(payload) && sendToRenderer(getWindow(), IPC_ENDPOINTS.velm.flushRequested, payload);
      default:
        return false;
    }
  };
}

interface LocateOptions {
  readonly resourcesPath?: string;
  readonly cwd?: string;
  readonly platform?: NodeJS.Platform;
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly exists?: (path: string) => boolean;
}

/** Binary lookup: override flag, packaged resources, then a cargo target folder (dev). */
function locateCoreBinary(flags: RustBridgeFlags, options: LocateOptions = {}): string | undefined {
  if (flags.binaryOverride) return flags.binaryOverride;
  const platform = options.platform ?? process.platform;
  const exists = options.exists ?? existsSync;
  const file = platform === "win32" ? "codebot-core.exe" : "codebot-core";
  const env = options.env ?? process.env;
  const candidates: string[] = [];
  if (options.resourcesPath) candidates.push(join(options.resourcesPath, "bin", file));
  if (env.CARGO_TARGET_DIR)
    candidates.push(join(env.CARGO_TARGET_DIR, "debug", file), join(env.CARGO_TARGET_DIR, "release", file));
  const cwd = options.cwd ?? process.cwd();
  candidates.push(join(cwd, "target", "debug", file), join(cwd, "target", "release", file));
  return candidates.find((candidate) => exists(candidate));
}

/**
 * The argument with which the app starts the sidecar when it may use the system key store
 * (`codebot_os::system_key_store::ARGUMENT`; review W-11).
 */
export const SYSTEM_KEY_STORE_ARGUMENT = "--system-key-store";

export interface StartOptions extends LocateOptions {
  readonly logger?: RustBridgeLogger;
  readonly createClient?: (command: string) => RustBridgeClient;
  /**
   * The app itself only: the sidecar may use the system key store ("OpenBot Code Safe Storage") for the app's secrets.
   * Tests and tools leave it off, so the sidecar uses test keys and never opens a key store (review W-11).
   */
  readonly systemKeyStore?: boolean;
}

/**
 * Whether the app's sidecar may use the system key store: a packaged app, or a development run with
 * `CODEBOT_DEV_SYSTEM_KEYCHAIN=1`. A development or test run otherwise never reads the installed app's Keychain item
 * "OpenBot Code Safe Storage" and shows no Keychain prompt; its secrets stay with the TypeScript cipher.
 */
export function appUsesSystemKeyStore(packaged: boolean, environment: NodeJS.ProcessEnv = process.env): boolean {
  return packaged || environment.CODEBOT_DEV_SYSTEM_KEYCHAIN === "1";
}

/** The arguments of the sidecar: `--system-key-store` only when the app itself starts it. */
export function sidecarArguments(options: Pick<StartOptions, "systemKeyStore">): string[] {
  return options.systemKeyStore === true ? [SYSTEM_KEY_STORE_ARGUMENT] : [];
}

/** Start the sidecar when the flag is on. Returns undefined (and does nothing) when it is off or the binary is missing. */
export async function startRustBridge(options: StartOptions = {}): Promise<RustBridgeClient | undefined> {
  const flags = readRustBridgeFlags(options.env);
  if (!flags.enabled) return undefined;
  if (active) return active;
  const command = locateCoreBinary(flags, { resourcesPath: process.resourcesPath, ...options });
  if (!command) {
    options.logger?.warn("CODEBOT_RUST_CORE is on, but no codebot-core binary was found. Rust routing is off.");
    return undefined;
  }
  const client = options.createClient
    ? options.createClient(command)
    : new RustBridgeClient({ command, args: sidecarArguments(options), logger: options.logger });
  active = client;
  activeFlags = flags;
  try {
    await client.start();
  } catch (error) {
    options.logger?.error(`The Rust sidecar did not start: ${error instanceof Error ? error.message : String(error)}`);
    await client.stop();
    active = undefined;
    activeFlags = undefined;
    return undefined;
  }
  return client;
}

/** How long app exit waits for the Rust helpers. A helper that does not stop in time is left to die with the app's pipes. */
const RUST_STOP_TIMEOUT_MS = 3_000;

/** Wait for `work`, but at most `ms`. Never rejects; a late failure is ignored. */
export async function stopWithin(
  work: () => Promise<unknown> | undefined,
  ms: number = RUST_STOP_TIMEOUT_MS,
): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const limit = new Promise<void>((done) => {
    timer = setTimeout(done, ms);
    timer.unref?.();
  });
  try {
    await Promise.race([
      Promise.resolve()
        .then(work)
        .catch(() => undefined),
      limit,
    ]);
  } finally {
    clearTimeout(timer);
  }
}

/**
 * Stops every Rust helper the app may have started: the sidecar, the Claude host, the shared provider host
 * (`shutdownSharedProviderHost`, so the helper and its CLIs exit and scripts using it can end) and the shared remote host.
 * Safe when nothing was started or the flags are off. Each stop is bounded by `RUST_STOP_TIMEOUT_MS`, so quit is never
 * held up for long. Called from `prepareForShutdown` in src/main/index.ts.
 */
export async function stopRustBridge(): Promise<void> {
  const client = active;
  active = undefined;
  activeFlags = undefined;
  runtimeDecision = undefined;
  const claude = claudeHost;
  claudeHost = undefined;
  claudeFactory = undefined;
  await Promise.all([
    stopWithin(() => client?.stop()),
    stopWithin(() => claude?.stop()),
    stopWithin(() => shutdownSharedProviderHost()),
    stopWithin(async () => closeSharedRemoteHost()),
    stopWithin(async () => stopRustBrowserSignals()),
  ]);
}

let runtimeDecision: Promise<RustRuntime | null> | undefined;

/**
 * The Rust agent runtime for `AgentService` (`rustRuntime` option), or null (the TypeScript classes run). Decided once
 * per session: CODEBOT_RUST_RUNTIME on, the sidecar (CODEBOT_RUST_CORE) started and ready. The sidecar is started here
 * (not later in main) because the service needs the answer when it is built; `startRustBridge` is idempotent.
 */
export function rustRuntimeForApp(
  options: StartOptions & { app?: { userData: string; appVersion: string } } = {},
): Promise<RustRuntime | null> {
  const env = options.env ?? process.env;
  if (!rustRuntimeEnabled(env)) return Promise.resolve(null);
  const app = options.app ? { ...options.app, ...(options.logger ? { logger: options.logger } : {}) } : undefined;
  runtimeDecision ??= startRustBridge(options).then((client) => createRustRuntime(client, env, app));
  return runtimeDecision;
}

let claudeHost: RustBridgeClient | undefined;
let claudeFactory: ConstructorParameters<typeof ClaudeAgentClient>[1] | undefined;

/**
 * Query factory for `ClaudeAgentClient`: the Rust `claude-host` when CODEBOT_RUST_CLAUDE is on, else undefined (the app
 * keeps the SDK `query`). One host for the whole app; it runs every query itself, also the container, launcher and
 * Windows ones. Stopped by `stopRustBridge`.
 */
export function rustClaudeQuery(
  env: NodeJS.ProcessEnv = process.env,
): ConstructorParameters<typeof ClaudeAgentClient>[1] {
  if (!rustClaudeEnabled(env)) return undefined;
  if (claudeFactory) return claudeFactory;
  const host = new RustBridgeClient({ command: resolveClaudeHostBinary(env), env, requestTimeoutMs: 120_000 });
  const factory = rustClaudeQueryFactory(env, {}, host);
  if (!factory) return undefined;
  claudeHost = host;
  // The adapter's query types are looser than the SDK's; it implements the `ClaudeQuery` the runtime uses.
  // biome-ignore lint/nursery/noUnsafeTypeAssertion: see the comment above.
  claudeFactory = factory as never;
  return claudeFactory;
}

/** True when `group` is named in CODEBOT_RUST_GROUPS (and CODEBOT_RUST_CORE is on). The sidecar may still be starting. */
function isGroupRoutedToRust(group: string, flags: RustBridgeFlags = activeFlags ?? readRustBridgeFlags()): boolean {
  return flags.enabled && flags.groups.includes(group);
}

/**
 * Groups that reach Rust through their service, never channel by channel: the explorer's Rust endpoints take extra
 * params, Velm first gives the core the app's folders (`rustVelmForApp`), and the local servers reach Rust inside
 * `LocalServers` (its `spawn`, `workspace-children.ts`; the core has no `local-servers:*` method).
 */
export const SERVICE_ROUTED_GROUPS: ReadonlySet<string> = new Set(["explorer", "velm", "localServers"]);

/** True when the call may run in TypeScript instead: Rust is not ready, or Rust has no such endpoint yet. */
function shouldFallBackToTypeScript(error: unknown): boolean {
  if (error instanceof RustBridgeUnavailableError) return true;
  return error instanceof RustBridgeRpcError && error.code === METHOD_NOT_FOUND;
}

/**
 * Route the request handlers of `group` to the sidecar when the flags name the group.
 * Per call: (1) the sender check of the trusted wrapper (`routedHandler` registers through it), (2) the handler's own
 * `authorizedHandler` check and payload decoder (taken from `handlerGuards`, so security does not regress), (3) the
 * sidecar. When the sidecar is not ready, or answers "no such endpoint", the original TypeScript handler runs instead
 * (it repeats its own checks). Other Rust errors go to the caller. A handler that `routedHandler` cannot describe
 * stays as it is (TypeScript). When the group is not routed, `handlers` is returned unchanged.
 */
// biome-ignore lint/plugin: Free-form JSON carrier of the IPC bridge; the concrete shapes are checked by the endpoint decoders.
export function routeGroupToRust<Handlers extends Readonly<Record<string, unknown>>>(
  group: string,
  handlers: Handlers,
): Handlers {
  if (!isGroupRoutedToRust(group)) return handlers;
  // These groups route inside their service (the Rust endpoints need more than the renderer payload).
  if (SERVICE_ROUTED_GROUPS.has(group)) return handlers;
  const groups: Readonly<Record<string, IpcEndpointGroup | undefined>> = IPC_ENDPOINTS;
  const endpoints = groups[group];
  if (!endpoints) throw new Error(`The IPC group ${group} does not exist.`);
  // biome-ignore lint/plugin: Free-form JSON carrier of the IPC bridge; the concrete shapes are checked by the endpoint decoders.
  const routed: Record<string, unknown> = { ...handlers };
  for (const [name, endpoint] of Object.entries(endpoints)) {
    if (endpoint.kind !== "request") continue;
    const original = handlers[name];
    const guards = handlerGuards(original);
    const rerouted = routedHandler(original, async (event, payload, typescript) => {
      const client = active;
      if (client?.status !== "ready") return typescript();
      guards?.authorize?.(event);
      guards?.decode?.(payload);
      try {
        return await client.request(endpoint.channel, payload);
      } catch (error) {
        if (shouldFallBackToTypeScript(error)) return typescript();
        throw error;
      }
    });
    if (rerouted) routed[name] = rerouted;
  }
  // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
  return routed as Handlers;
}

/** `routeGroupToRust` for every group of an object that is passed to `registerIpcGroups`. Groups the flags do not name stay as they are. */
// biome-ignore lint/plugin: Free-form JSON carrier of the IPC bridge; the concrete shapes are checked by the endpoint decoders.
export function routeGroupsToRust<Groups extends Readonly<Record<string, Readonly<Record<string, unknown>>>>>(
  groups: Groups,
): Groups {
  // biome-ignore lint/plugin: Free-form JSON carrier of the IPC bridge; the concrete shapes are checked by the endpoint decoders.
  const routed: Record<string, unknown> = {};
  for (const [name, handlers] of Object.entries(groups)) routed[name] = routeGroupToRust(name, handlers);
  // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
  return routed as Groups;
}

interface QuitHooks {
  once(event: "before-quit", listener: (event: { preventDefault(): void }) => void): unknown;
}

/** Stop the sidecar before the app quits. Delays quit once, until the sidecar has stopped. */
/** @public Not called yet: the Rust bridge keeps it for the probe and wiring work. */
export function attachRustBridgeToApp(app: QuitHooks, quit: () => void = () => {}): void {
  app.once("before-quit", (event) => {
    if (!active) return;
    event.preventDefault();
    void stopRustBridge().finally(quit);
  });
}

/**
 * The explorer group in Rust: when CODEBOT_RUST_GROUPS names `explorer`, the local file, git and watch calls of the
 * explorer service go to the sidecar (with the agent's folders and git PATH added). The IPC handler keeps its sender
 * check, payload decoder and remote-server routing. Without the flag the service is returned unchanged.
 */
export function routeExplorerToRust(explorer: ExplorerService, agents: ExplorerAgentSource): ExplorerService {
  if (!isGroupRoutedToRust("explorer")) return explorer;
  return withRustExplorer(
    explorer,
    () => (active?.status === "ready" && isGroupRoutedToRust("explorer") ? active : undefined),
    {
      folders: (scope) => explorerScopeFolders(scope, agents),
      gitSearchPath: () => runCauseEffect(agentLaunchPath()),
    },
  );
}
