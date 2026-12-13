// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: replies are JSON from the Rust core (crate codebot-velm-host, module host); the Rust tests pin their shapes.
// biome-ignore-all lint/plugin: the bridge request method is generic JSON in and out, like RustBridgeClient.request.
import {
  type RequestOptions,
  type RustBridgeClient,
  RustBridgeRpcError,
  type RustBridgeStatus,
  type RustEventListener,
} from "./client";

/**
 * Velm (the board app) inside CodeBot. The Rust core runs Velm's board server `velmd` as its own child on
 * 127.0.0.1 with a random port and token (crate `codebot-velm-host`); the renderer shows Velm's web client in a
 * same-origin iframe under `/velm/` and hands it the token by postMessage (Velm's `docs/embed/protocol.md`).
 *
 * Off by default: CODEBOT_VELM=1 turns it on, and it runs on macOS and Windows only (Linux comes later; the feature
 * stays hidden there). The Rust side reads the same flag, so a core without it answers `VELM_DISABLED`.
 */
export function rustVelmEnabled(env: Readonly<Record<string, string | undefined>> = process.env): boolean {
  const value = env.CODEBOT_VELM?.trim().toLowerCase();
  return value === "1" || value === "true" || value === "on" || value === "yes";
}

/** Velm runs on macOS and Windows. */
export function velmPlatformSupported(platform: NodeJS.Platform = process.platform): boolean {
  return platform === "darwin" || platform === "win32";
}

/** The feature is shown: the flag is on and the platform is supported. */
export function velmAvailable(
  env: Readonly<Record<string, string | undefined>> = process.env,
  platform: NodeJS.Platform = process.platform,
): boolean {
  return rustVelmEnabled(env) && velmPlatformSupported(platform);
}

/** Method names (`codebot_velm_host::METHODS`). */
export const VELM_METHODS = {
  status: "velm:status",
  connectInfo: "velm:connect-info",
  restart: "velm:restart",
  listBoards: "velm:list-boards",
  openBoard: "velm:open-board",
  newBoard: "velm:new-board",
  takePendingOpen: "velm:take-pending-open",
  flushDone: "velm:flush-done",
  configure: "velm:configure",
  start: "velm:start",
  stop: "velm:stop",
} as const;

/** The methods a renderer may call (`codebot_velm_host::RENDERER_METHODS`). Never configure, start or stop. */
export const VELM_RENDERER_METHODS: readonly string[] = [
  VELM_METHODS.status,
  VELM_METHODS.connectInfo,
  VELM_METHODS.restart,
  VELM_METHODS.listBoards,
  VELM_METHODS.openBoard,
  VELM_METHODS.newBoard,
  VELM_METHODS.takePendingOpen,
  VELM_METHODS.flushDone,
];

/** Event names from the core; the main process forwards them to the renderer on channels of the same name. */
export const VELM_EVENTS = {
  /** `VelmStatus`, after every change. Never holds the token. */
  changed: "velm:changed",
  /** `VelmPendingOpen`: open this board in the Velm tab. */
  openRequested: "velm:open-requested",
  /** `{ id }`: post `velm:flush` to the Velm iframe, wait for `velm:flushed` (7 s at most), answer `flushDone`. */
  flushRequested: "velm:flush-requested",
} as const;

/** Problem codes in a `failed`/`disabled` status and in `RustBridgeRpcError.data.reason`. */
export type VelmProblemCode =
  | "VELM_DISABLED"
  | "VELM_UNSUPPORTED"
  | "VELMD_NOT_FOUND"
  | "VELM_DATA_DIR"
  | "VELM_DATA_IN_USE"
  | "VELMD_SPAWN_FAILED"
  | "VELMD_START_TIMEOUT"
  | "VELMD_EXITED"
  | "VELMD_USAGE"
  | "VELMD_TOO_OLD"
  | "VELMD_UNHEALTHY"
  | "VELM_UNAVAILABLE"
  | "VELM_STOPPED"
  | "VELM_SHUTTING_DOWN"
  | "VELM_BOARD_NOT_FOUND"
  | "VELMD_HTTP"
  | "VELM_INVALID_PARAMS"
  | "VELM_RUNNING";

interface VelmProblem {
  code: VelmProblemCode;
  message: string;
  /** velmd's HTTP status, for `VELMD_HTTP`. */
  status?: number;
}

/** Fields every status has (diagnostics). */
interface VelmStatusCommon {
  enabled: boolean;
  supported: boolean;
  /** Restarts after failures since the last start request. */
  restarts: number;
  lastProblem: VelmProblem | null;
  dataDir: string | null;
  /** The Velm web bundle the app serves under `/velm/`, when one was found. */
  webDir: string | null;
  binary: { path: string; source: "env" | "bundled" | "dev" } | null;
}

/** `velm:status` and the `velm:changed` event. */
export type VelmStatus = VelmStatusCommon &
  (
    | { state: "disabled"; code: "VELM_DISABLED" | "VELM_UNSUPPORTED"; message: string }
    | { state: "stopped" }
    | { state: "starting"; restarting: boolean }
    | { state: "running"; port: number; url: string; version: string | null; pid: number; generation: number }
    | { state: "failed"; code: VelmProblemCode; message: string }
  );

/** `velm:connect-info`: what the renderer gives the iframe in `velm:init` (by postMessage, never in a URL). */
export interface VelmConnectInfo {
  /** `http://127.0.0.1:<port>`; the iframe's `apiBase`. */
  url: string;
  /** The same as `url`: the origin velmd answers from (for a CSP or a check). */
  origin: string;
  port: number;
  token: string;
  /** A new number means velmd restarted with a new port and token: send `velm:init` again. */
  generation: number;
  version: string | null;
}

export interface VelmBoard {
  id: string;
  title: string;
  items: number;
  /** Milliseconds since 1970. */
  modified: number;
}

export interface VelmOpenedBoard {
  id: string;
  title: string;
  /** The start page relative to the Velm bundle root (`boards.html?board=<id>`); add `/velm/` and `embed=1`. */
  path: string;
}

export interface VelmPendingOpen {
  id: string;
  title: string;
}

/** Folders and origins the main process knows. `userData` is Electron's `app.getPath("userData")`. */
export interface VelmConfigure {
  userData?: string;
  resourcesPath?: string;
  appOrigins?: readonly string[];
}

export type VelmRpc = Pick<RustBridgeClient, "request">;

/** The core connection as `attachVelm` needs it (a `RustBridgeClient`, or `lazyBridge(...)` from messaging-direct). */
export type VelmBridge = Pick<RustBridgeClient, "request" | "onEvent" | "onStatus">;

/** velm:stop waits up to 7 s for the page's flush, then up to ~7 s for velmd's clean stop. */
const VELM_STOP_TIMEOUT_MS = 16_000;
/** velm:restart: the flush, the stop and a new start (the host waits up to 25 s for it). */
const VELM_RESTART_TIMEOUT_MS = 45_000;
/** Board calls may first wait for velmd to start (25 s), then call it. */
const VELM_BOARD_TIMEOUT_MS = 40_000;

/** Typed wrappers for every `velm:*` method. */
export function velmApi(client: VelmRpc) {
  const call = <T>(method: string, params?: Record<string, unknown>, options?: RequestOptions) =>
    client.request(method, params ?? null, options) as Promise<T>;
  return {
    status: () => call<VelmStatus>(VELM_METHODS.status),
    /** Starts velmd when needed and waits for it. */
    connectInfo: () => call<VelmConnectInfo>(VELM_METHODS.connectInfo),
    /** Lets the page push its edits, stops velmd and starts it again; answers the status after the new start. */
    restart: () => call<VelmStatus>(VELM_METHODS.restart, undefined, { timeoutMs: VELM_RESTART_TIMEOUT_MS }),
    listBoards: () => call<VelmBoard[]>(VELM_METHODS.listBoards, undefined, { timeoutMs: VELM_BOARD_TIMEOUT_MS }),
    /** Checks the board exists, keeps it for `takePendingOpen` and sends `velm:open-requested`. */
    openBoard: (id: string) =>
      call<VelmOpenedBoard>(VELM_METHODS.openBoard, { id }, { timeoutMs: VELM_BOARD_TIMEOUT_MS }),
    /** Makes a board through velmd (default title "Untitled board") and opens it like `openBoard`. */
    newBoard: (title?: string) =>
      call<VelmOpenedBoard>(VELM_METHODS.newBoard, title === undefined ? {} : { title }, {
        timeoutMs: VELM_BOARD_TIMEOUT_MS,
      }),
    /** The last open request of the past 60 s, once (for a Velm tab that opens after the request). */
    takePendingOpen: () => call<VelmPendingOpen | null>(VELM_METHODS.takePendingOpen),
    /** The page's answer to `velm:flush-requested`. */
    flushDone: (id: number, unsaved: boolean) => call<{ accepted: boolean }>(VELM_METHODS.flushDone, { id, unsaved }),
    /** Main process only. Refused (`VELM_RUNNING`) while velmd runs, unless nothing changes. */
    configure: (update: VelmConfigure) => call<VelmStatus>(VELM_METHODS.configure, { ...update }),
    /** Main process only: ask for velmd without waiting. */
    start: () => call<VelmStatus>(VELM_METHODS.start),
    /** Main process only: stop in order; with `flush` (the default) the page pushes its edits first. */
    stop: (flush = true) => call<VelmStatus>(VELM_METHODS.stop, { flush }, { timeoutMs: VELM_STOP_TIMEOUT_MS }),
  };
}

type VelmApi = ReturnType<typeof velmApi>;

/** The problem code of a failed `velm:*` call, or undefined for other errors (core not running, timeout). */
export function velmErrorReason(error: unknown): VelmProblemCode | undefined {
  if (!(error instanceof RustBridgeRpcError)) return undefined;
  const data = error.data;
  if (typeof data !== "object" || data === null || !("reason" in data)) return undefined;
  const reason = data.reason;
  return typeof reason === "string" && reason.startsWith("VELM") ? (reason as VelmProblemCode) : undefined;
}

/** `scheme://host[:port]` of a URL, also for the app's own scheme (where Node's `URL.origin` is "null"). */
export function urlOrigin(url: string): string | undefined {
  try {
    const parsed = new URL(url);
    if (!parsed.host) return undefined;
    return `${parsed.protocol}//${parsed.host}`.toLowerCase();
  } catch {
    return undefined;
  }
}

/** The packaged Electron renderer's origin (`src/main/main-window.ts`). */
const ELECTRON_APP_ORIGIN = "codebot-app://app";

/**
 * The renderer origins velmd must answer (CORS `--app-origin`): the packaged app's, and the development renderer's
 * (`ELECTRON_RENDERER_URL`) when it is set.
 */
export function velmAppOrigins(env: Readonly<Record<string, string | undefined>> = process.env): string[] {
  const origins = [ELECTRON_APP_ORIGIN];
  const dev = env.ELECTRON_RENDERER_URL?.trim();
  const devOrigin = dev ? urlOrigin(dev) : undefined;
  if (devOrigin && !origins.includes(devOrigin)) origins.push(devOrigin);
  return origins;
}

export interface VelmLogger {
  info(message: string): void;
  warn(message: string): void;
}

export interface VelmAttachOptions {
  /** `app.getPath("userData")`: velmd keeps its boards in `<userData>/velm`. */
  readonly userData: string;
  /** `process.resourcesPath` in a packaged app (velmd in `bin/`, the web bundle in `velm-web/`). */
  readonly resourcesPath?: string;
  readonly appOrigins?: readonly string[];
  /** Sends a Velm event to the main window's renderer. Returns false when there is no window to send it to. */
  send(channel: string, payload: unknown): boolean;
  readonly logger?: VelmLogger;
}

export interface VelmMain {
  /** The renderer's calls. Each first makes sure the running core has the app's folders (see `attachVelm`). */
  readonly api: Omit<VelmApi, "configure" | "start" | "stop">;
  /**
   * Before the app quits: the page pushes its edits, then velmd stops in order. Never throws; gives up after
   * `timeoutMs` (velmd then still stops by itself when the core ends: its stdin closes).
   */
  stopForQuit(timeoutMs?: number): Promise<void>;
  detach(): void;
}

const NO_LOGGER: VelmLogger = { info() {}, warn() {} };

/**
 * Wires Velm into the main process:
 * - sends `velm:configure` (the app's data folder, resources and renderer origins) to every core that becomes ready,
 *   because a core starts with folders guessed from its environment, and Electron's development profile uses another
 *   folder than the packaged app. Renderer calls wait for it, so velmd never starts in the wrong folder;
 * - forwards `velm:changed`, `velm:open-requested` and `velm:flush-requested` to the renderer;
 * - answers a flush request at once (`unsaved: false`) when there is no window to ask.
 */
export function attachVelm(bridge: VelmBridge, options: VelmAttachOptions): VelmMain {
  const logger = options.logger ?? NO_LOGGER;
  const raw = velmApi(bridge);
  const update: VelmConfigure = {
    userData: options.userData,
    ...(options.resourcesPath ? { resourcesPath: options.resourcesPath } : {}),
    appOrigins: options.appOrigins ?? velmAppOrigins(),
  };
  let needsConfigure = true;
  let configuring: Promise<void> | undefined;

  const configure = (): Promise<void> => {
    configuring ??= raw
      .configure(update)
      .then(
        () => {
          needsConfigure = false;
        },
        (error: unknown) => {
          const reason = velmErrorReason(error);
          if (reason === undefined) throw error; // the core is not reachable: the call fails the same way
          // The host refused (for example VELM_RUNNING after a configure that raced a start): it keeps its folders.
          needsConfigure = false;
          logger.warn(`Velm: the core refused the app's folders (${reason}): ${(error as Error).message}`);
        },
      )
      .finally(() => {
        configuring = undefined;
      });
    return configuring;
  };
  const configured = async (): Promise<void> => {
    if (needsConfigure) await configure();
  };
  const after =
    <Args extends unknown[], Result>(run: (...args: Args) => Promise<Result>) =>
    async (...args: Args): Promise<Result> => {
      await configured();
      return run(...args);
    };

  const onStatus = (status: RustBridgeStatus) => {
    if (status === "ready") {
      needsConfigure = true;
      configure().catch((error: unknown) => logger.warn(`Velm: configure failed: ${String(error)}`));
    } else if (status !== "stopping") {
      // A new core (after a crash or a restart) starts with its own defaults.
      needsConfigure = true;
    }
  };
  const onEvent: RustEventListener = (name, payload) => {
    if (name === VELM_EVENTS.changed || name === VELM_EVENTS.openRequested) {
      options.send(name, payload);
      return;
    }
    if (name === VELM_EVENTS.flushRequested) {
      if (options.send(name, payload)) return;
      const id = typeof payload === "object" && payload !== null && "id" in payload ? payload.id : undefined;
      if (typeof id !== "number") return;
      raw.flushDone(id, false).catch((error: unknown) => logger.warn(`Velm: flush answer failed: ${String(error)}`));
    }
  };
  const offStatus = bridge.onStatus(onStatus);
  const offEvent = bridge.onEvent(onEvent);

  return {
    api: {
      status: raw.status,
      connectInfo: after(raw.connectInfo),
      restart: after(raw.restart),
      listBoards: after(raw.listBoards),
      openBoard: after(raw.openBoard),
      newBoard: after(raw.newBoard),
      takePendingOpen: raw.takePendingOpen,
      flushDone: raw.flushDone,
    },
    stopForQuit: async (timeoutMs = VELM_STOP_TIMEOUT_MS) => {
      let timer: NodeJS.Timeout | undefined;
      const limit = new Promise<"timeout">((resolve) => {
        timer = setTimeout(() => resolve("timeout"), timeoutMs);
        timer.unref?.();
      });
      // Settles either way, so a late failure after the time limit is never an unhandled rejection.
      const stopping = raw.stop(true).then(
        () => "stopped" as const,
        (error: unknown) => {
          // Not running, or the core is gone: velmd stops by itself when its stdin closes.
          logger.info(`Velm: stop before quit: ${String(error)}`);
          return "failed" as const;
        },
      );
      const outcome = await Promise.race([stopping, limit]);
      clearTimeout(timer);
      if (outcome === "timeout") logger.warn("Velm: velmd did not stop in time before quit; it stops by itself.");
    },
    detach: () => {
      offStatus();
      offEvent();
    },
  };
}
