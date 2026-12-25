import { type ChildProcessWithoutNullStreams, spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import type { BrowserSignInCookie } from "@codebot/contracts/team-protocol/browser-sign-in-v1";
import { onJsonLines } from "./json-lines";

/** Off by default. Set CODEBOT_RUST_BROWSER=1 to route browser automation to `codebot-browser-host` (downloaded Chrome + CDP). */
export function rustBrowserEnabled(env: NodeJS.ProcessEnv = process.env): boolean {
  const value = env.CODEBOT_RUST_BROWSER?.trim().toLowerCase();
  return value === "1" || value === "true" || value === "on";
}

export function resolveBrowserHostBinary(env: NodeJS.ProcessEnv = process.env): string {
  if (env.CODEBOT_BROWSER_HOST_BIN) return env.CODEBOT_BROWSER_HOST_BIN;
  const name = process.platform === "win32" ? "codebot-browser-host.exe" : "codebot-browser-host";
  const resources =
    "resourcesPath" in process && typeof process.resourcesPath === "string" ? process.resourcesPath : undefined;
  const candidates = [
    ...(resources ? [join(resources, "bin", name)] : []),
    ...(env.CARGO_TARGET_DIR
      ? [join(env.CARGO_TARGET_DIR, "release", name), join(env.CARGO_TARGET_DIR, "debug", name)]
      : []),
    join(process.cwd(), "target", "release", name),
    join(process.cwd(), "target", "debug", name),
  ];
  return candidates.find((candidate) => existsSync(candidate)) ?? candidates[0] ?? name;
}

export type BrowserWaitUntil = "commit" | "domcontentloaded" | "load" | "networkidle";

type BrowserParamValue = string | number | boolean | null | undefined | BrowserParamValue[] | BrowserCallParams;

interface BrowserCallParams {
  readonly [key: string]: BrowserParamValue;
}

type BrowserTabSession = { kind: "agent"; key: string } | { kind: "profile"; profileId: string };

export interface BrowserPermissionRequest {
  id: string;
  origin: string;
  permission: "geolocation";
}

export type BrowserGeoLocation = {
  latitude: number;
  longitude: number;
  accuracyMeters: number | null;
};

export interface BrowserUserAgentMetadata {
  brands: { brand: string; version: string }[];
  fullVersionList: { brand: string; version: string }[];
  fullVersion: string;
  platform: string;
  platformVersion: string;
  architecture?: string;
  model: string;
  mobile: boolean;
  bitness: string;
  wow64: boolean;
  formFactors: string[];
}

export type BrowserEgressRefusal = "address" | "lookup" | "connect" | "streams" | "closed";

export interface BrowserTabFlags {
  held?: boolean;
  sharedContext?: boolean;
  uploads?: boolean;
  secret?: boolean;
  takeover?: boolean;
  userControl?: boolean;
}

export interface BrowserLaunchParams {
  /** Profile directory (never the app's real profile unless the caller means it). Use `session` + `profilesRoot` instead for per-agent or named profiles. */
  profile?: string;
  /** One folder per session under `profilesRoot` (`codebot-browser-agent-<key>` / `codebot-browser-profile-<id>`). */
  session?: BrowserTabSession;
  profilesRoot?: string;
  /** Stored proxy address text (`socks5://user:pass@host:1080`); SOCKS5 with a user name runs through a local relay. */
  proxyAddress?: string;
  /** Tests only (the host also needs `CODEBOT_BROWSER_TESTS` in its environment): accept the self-signed certificate of a local https test page. */
  testIgnoreCertificateErrors?: boolean;
  /** Tests only: also send loopback addresses through the proxy. */
  proxyLoopback?: boolean;
  /** Where finished recordings go (default: the download folder). */
  recordingsDir?: string;
  /** Close agent tabs that no agent used for this long (TS `AGENT_TAB_IDLE_CLOSE_MS` = 60000); the host sweeps every `sweepMs` (default 60000). Off when unset. */
  idleCloseMs?: number;
  sweepMs?: number;
  /** Idle sleep and freeze of tabs (TS `tabSleep`): off unless given. Times in ms; defaults 15 min / 2 min / 2 min. The sweep timer is `sweepMs`. */
  sleep?: { idleMs?: number; awakeGraceMs?: number; freezeMs?: number; maxAwake?: number };
  /** Identity: language list (default: the system languages) and macOS version for the client hints (default: `sw_vers`). `identity: false` keeps Chrome's own. */
  languages?: string[];
  systemVersion?: string;
  identity?: boolean;
  /** Click "reject" on cookie banners in tabs an agent runs (default on, as in TS). */
  cookieBanners?: boolean;
  /** Team "computer" proxy: send all traffic through this member's computer (see `egress.open` events and `egressRefuse`). */
  proxyComputerMemberId?: string;
  /** Folder of the downloaded browsers (Chrome Headless Shell, or a pinned Chrome for Testing). */
  chromeRoot?: string;
  /** A browser program to start instead of the others (the host fails when it is not a file). */
  chromePath?: string;
  /**
   * Use an installed browser (with its own profile folder, never the person's): Brave, Chrome, Edge, Chromium in the
   * order of `browserOrder` (Windows, Linux, macOS paths), before the one downloaded under `chromeRoot`.
   */
  systemChrome?: boolean;
  /** The order of the installed browsers, e.g. `"brave,chrome,edge,chromium"` (the default). */
  browserOrder?: string;
  /**
   * Start the browser with the first tab instead of now (and again after an idle close or a crash). `launch` then
   * reports the program it would start (`browser`), or null when there is none (offer `downloadBrowser`).
   */
  lazy?: boolean;
  /** Close the whole browser after this long without tabs, downloads or tab openings; it starts again with the next tab. */
  browserIdleCloseMs?: number;
  /**
   * The Electron app's data folder: when the browser first starts for a profile, it gets the cookies (sign-ins) of the
   * matching in-app browser partition (`Partitions/codebot-browser` for `profile`, the session's own partition for
   * `session`), once; a marker in the profile records it. Cookies the profile already has are kept.
   */
  importElectronCookies?: string;
  /**
   * Answer the HTTP sign-in (Basic, Digest) of sites for the app: a tab whose main document asks for one gets the site's own
   * page and a `tab.httpSignIn` event; `httpSignInAnswer` plus a reload signs in. Costs one round trip per document request.
   */
  siteSignIn?: boolean;
  /** Download Chrome Headless Shell when no browser is there. Only when the person agreed (see `downloadBrowser`). */
  download?: boolean;
  proxy?: string;
  headless?: boolean;
  width?: number;
  height?: number;
  downloadDir?: string;
  dialogPolicy?: "manual" | "accept" | "dismiss";
}

/** What `launch` answers. With `lazy`, no browser runs yet: `browser` is the program it will start (null: none found). */
export interface BrowserLaunchResult {
  product: string | null;
  protocolVersion: string | null;
  lazy?: boolean;
  browser?: { program: string; kind: string } | null;
}

/** Same JSON as `BrowserElement` in contracts, plus `ref`. */
interface RustBrowserElement {
  ref: string;
  role: string;
  name: string;
  description: string;
  tag: string;
  value: string | null;
  states: string[];
  disabled: boolean;
  bounds: null;
  frame: { id: string; url: string } | null;
}

/**
 * An action target, the shape of the TS `BrowserTarget` (a plain string is a ref of the last snapshot). Lookup order, ambiguity,
 * no-match and `nth` texts are the TS ones (`BrowserCdpEngine.#resolveTargetEffect`), frames in other processes included.
 */
export type RustBrowserTarget =
  | string
  | { kind: "ref"; ref: string; revision?: number | undefined }
  | { kind: "point"; x: number; y: number }
  | { kind: "css"; selector: string; nth?: number | undefined }
  | { kind: "role"; role: string; name?: string | undefined; exact?: boolean | undefined; nth?: number | undefined }
  | { kind: "text"; text: string; exact?: boolean | undefined; nth?: number | undefined };

/** Host params for a target: `{ref}` for a ref string, else `{target}`. */
function targetParams(target: RustBrowserTarget): { ref: string } | { target: Exclude<RustBrowserTarget, string> } {
  return typeof target === "string" ? { ref: target } : { target };
}

function targetValue(target: RustBrowserTarget): Exclude<RustBrowserTarget, string> {
  return typeof target === "string" ? { kind: "ref", ref: target } : target;
}

/** Options of `nodeCall`: `frameWorld` runs in the world of the frame that owns the element; `through` is a function run on the element that returns another element (the hidden password of a form), `declaration` then runs on that one. */
export interface NodeCallOptions {
  focus?: boolean;
  insertText?: string;
  frameWorld?: boolean;
  through?: string;
}

export interface RustBrowserFocus {
  tag: string;
  role: string | null;
  name: string;
  editable: boolean;
  inFrame: boolean;
}

export interface RustBrowserSnapshot {
  /** TS `pageStatus` next to the snapshot (card values hidden). */
  url?: string;
  title?: string;
  loading?: boolean;
  focus?: RustBrowserFocus | null;
  text: string;
  truncated: boolean;
  elements: RustBrowserElement[];
  hasVisualSurface: boolean;
  hasFrame: boolean;
  hasRoot: boolean;
  fallback: boolean;
}

export interface ActionResult {
  ok: true;
  /** Present when a JavaScript dialog opened during the action; answer it with `handleDialog`. */
  dialog?: { type: string; message: string; defaultPrompt: string };
}

export type BrowserHostEvent =
  | { kind: "tab.created"; tabId: string; url: string; title: string; openerId: string | null }
  | { kind: "tab.updated"; tabId: string; url: string; title: string }
  | { kind: "tab.closed" | "tab.crashed"; tabId: string }
  /** The main frame loaded a new document (not a change inside the same document). */
  | { kind: "tab.navigated"; tabId: string }
  /** The secure-submit guard refused a document request whose address carried a typed secret. */
  | { kind: "secret.blocked"; tabId: string }
  /**
   * The main document of the tab asked for an HTTP sign-in nobody answered (sent after the `tab.navigated` of the site's own page;
   * only with `siteSignIn`). `refused`: the site did not accept the credentials that were given for this request.
   */
  | {
      kind: "tab.httpSignIn";
      tabId: string;
      url: string;
      origin: string;
      scheme: string;
      realm: string;
      refused: boolean;
    }
  /** The cursor under the pointer of pane input changed (only while `cursorWatch` is on); a CSS cursor name. */
  | { kind: "cursor"; tabId: string; cursor: string }
  | { kind: "dialog.opened"; tabId: string; type: string; message: string; defaultPrompt: string }
  | { kind: "dialog.closed"; tabId: string; accepted: boolean }
  | {
      kind: "download";
      guid: string;
      url: string;
      filename: string;
      state: string;
      received: number;
      total: number;
      path: string | null;
    }
  | { kind: "screencast.frame"; tabId: string; sequence: number; width: number; height: number; data: string }
  | { kind: "recording.state"; tabId: string; recording: boolean }
  | { kind: "tab.sleep"; tabId: string; sleeping: boolean; title?: string }
  | { kind: "permission.request"; tabId: string; request: BrowserPermissionRequest | null }
  | {
      /** The team side must open a stream to `host:port` on the member's computer, then connect a TCP socket to `bridge` and send `<token> <requestId>\n`, or call `egressRefuse`. */
      kind: "egress.open";
      requestId: string;
      memberId: string;
      host: string;
      port: number;
      bridge: string;
      token: string;
    }
  /** The host started the browser (at `launch`, or again on demand after an idle close or a crash). */
  | { kind: "browser.started"; pid: number | null; product: string }
  /** Progress of `downloadBrowser` (bytes; `total` null when the server did not say). */
  | { kind: "browser.download"; received: number; total: number | null }
  /**
   * The browser is gone with every tab of it: closed after `browserIdleCloseMs` without tabs (`idle`; it starts again
   * with the next `openTab`), ended on its own (`crashed`), closed on request (`closed`, also without `reason`), or the
   * host process died (`host`, sent by `RustBrowserHost` itself).
   */
  | { kind: "exited"; reason?: "idle" | "crashed" | "closed" | "host" };

export type BrowserPaneInput =
  | {
      type: "pointer";
      action: "move" | "down" | "up" | "wheel";
      x: number;
      y: number;
      button: "left" | "middle" | "right";
      clickCount: number;
      deltaX: number;
      deltaY: number;
      modifiers: number;
    }
  | { type: "key"; action: "down" | "up" | "char"; key: string; code: string; text: string; modifiers: number }
  | { type: "paste"; text: string }
  | { type: "cut"; text: string }
  | { type: "ime"; text: string; selectionStart?: number; selectionEnd?: number; commit?: boolean };

export interface BrowserRecordingArtifact {
  path: string;
  mimeType: "video/webm";
  bytes: number;
  durationMs: number;
  stoppedReason: "requested" | "duration-limit" | "size-limit" | "tab-closed" | "error";
}

/** What `BrowserChallenge` in contracts carries (`status`, `target`, `next`). */
export interface RustBrowserChallenge {
  vendor: string;
  status: "cleared" | "checking" | "click-once" | "needs-user" | "blocked";
  waitedMs: number;
  target?: { kind: "point"; x: number; y: number };
  next: string;
}

export interface RustDetectedChallenge {
  vendor: string;
  kind: "non-interactive" | "interactive" | "block";
  signal: string;
  puzzle: boolean;
  checkbox: { x: number; y: number } | null;
}

export interface BrowserChallengeParams {
  /** Run the TS wait loop (polls a non-interactive check for up to 15 s) and describe the result. */
  wait?: boolean;
  /** Document counter of the tab (TS `tab.documents`): a new document resets the wait memory. */
  document?: number;
  /** Time left until the caller's deadline; polling stops when less than poll + reserve remains. */
  remainingMs?: number;
  reserveMs?: number;
  /** TS `tab.secret`: no challenge is described. */
  secret?: boolean;
  /** TS `tab.httpSignIn`: report the HTTP sign-in challenge when no other one applies. */
  httpSignIn?: boolean;
}

/** Tab owner and limits (TS `ownerThreadId`, `ownerAgentId`, `browserTabLimit`). All optional: no owner means "not an agent tab". */
export interface BrowserOpenTabOptions {
  ownerThreadId?: string;
  ownerAgentId?: string;
  userOpened?: boolean;
  privateSession?: boolean;
  /** Agent tab limit (`browserTabLimitStore.get().limit`, default 25). */
  agentTabLimit?: number;
  /** Tabs per owner (`INPUT_LIMITS.browserTabs`, default 25). */
  tabLimit?: number;
}

export interface TargetCandidateText {
  tag: string;
  text: string;
  item: string;
}

/**
 * The TS operation deadline of an action (`runTabAction`, 10 s when not given): refs are re-checked against the page
 * ("Element reference is no longer visible." / "Stale browser reference. The target changed after the snapshot.")
 * and an action that starts after the deadline fails with "Browser wait condition timed out.".
 */
export type ActionTimeout = { timeoutMs?: number };

export class BrowserHostError extends Error {
  constructor(
    readonly code: string,
    message: string,
  ) {
    super(message);
  }
}

interface Reply {
  id: number;
  ok: boolean;
  result?: unknown;
  error?: { code: string; message: string };
}

export interface RustBrowserHostOptions {
  /**
   * Start a new host when this one dies (not after `close()`): at most `RESTART_LIMIT` times in a minute. The last
   * successful `launch` runs again on the new host; calls made meanwhile wait for it. Off: every later call fails.
   */
  restart?: boolean;
}

/** Host-wide settings the adapter keeps (latest value) and sends again to a new host process. */
const REMEMBERED_CALLS = new Set(["tabsControl", "tabsMemory", "consentEnable"]);

/**
 * The answer of a call while the host process is parked (no host, so no browser and no tab): the host would answer the
 * same. Undefined: the call needs the host (it is started again).
 */
type ParkedAnswer =
  | readonly never[]
  | { ok: true }
  | { closed: readonly never[] }
  | { slept: readonly never[] }
  | { frozen: readonly never[]; slept: readonly never[] }
  | { failure: null };

function parkedAnswer(method: string): ParkedAnswer | undefined {
  switch (method) {
    case "tabs":
    case "downloads":
      return [];
    case "tabsControl":
    case "tabsMemory":
    case "consentEnable":
    case "tabsHold":
    case "tabsTouch":
    case "tabsShare":
    case "tabsFlags":
    case "locationClear":
    case "close":
      return { ok: true };
    case "tabsSweep":
    case "tabsApplyLimit":
      return { closed: [] };
    case "tabsRelease":
      return { slept: [] };
    case "tabsSleepSweep":
      return { frozen: [], slept: [] };
    case "relayFailure":
      return { failure: null };
    default:
      return undefined;
  }
}

const RESTART_LIMIT = 3;
/** Retries of a call the host answered with `BUSY` (see `#sendWhenFree`). */
const BUSY_RETRIES = 125;
const RESTART_WINDOW_MS = 60_000;

/**
 * One long-lived `codebot-browser-host` child speaking line JSON. Methods are listed in crates/browser/src/host.rs.
 *
 * When the child dies, the calls it had fail with `EXITED`, listeners get `{ kind: "exited" }` (the browser and every
 * tab of it are gone), and the browser it started is ended too (on Windows its job object does that; elsewhere its
 * process group is killed here, so no browser stays behind holding the profile). Later calls fail at once with
 * `EXITED`, or, with `restart`, go to a new host.
 */
export class RustBrowserHost {
  readonly #binary: string;
  readonly #restart: boolean;
  /** Null while parked (`park`): the next call that needs the host starts it again. */
  #child: ChildProcessWithoutNullStreams | null;
  /** The host process is being started again after `park`: calls wait for it. */
  #unparking: Promise<void> | null = null;
  /** Latest `tabsControl`, `tabsMemory`, `consentEnable`: sent again to a new host process (restart, unpark). */
  readonly #remembered = new Map<string, BrowserCallParams>();
  readonly #pending = new Map<number, { resolve: (value: unknown) => void; reject: (error: Error) => void }>();
  readonly #listeners: ((event: BrowserHostEvent) => void)[] = [];
  readonly #stderrListeners: ((text: string) => void)[] = [];
  #next = 1;
  #closed = false;
  /** Set when the host is gone and no new one comes: every call fails with it. */
  #gone: BrowserHostError | null = null;
  /** A new host is starting (and launching the browser again): calls wait for it. */
  #restarting: Promise<void> | null = null;
  readonly #restarts: number[] = [];
  /** The parameters of the last successful `launch`, for a restart. */
  #launched: BrowserCallParams | null = null;
  /** The process id of the browser the host started (from `launch`), to end it when the host dies. */
  #browserPid: number | null = null;
  /** Asked when a tab cannot open because no browser is there; true = one is there now (downloaded), try again. */
  #noBrowser: (() => Promise<boolean>) | null = null;

  constructor(binary = resolveBrowserHostBinary(), options: RustBrowserHostOptions = {}) {
    this.#binary = binary;
    this.#restart = options.restart ?? false;
    this.#child = this.#spawn();
  }

  #spawn(): ChildProcessWithoutNullStreams {
    const child = spawn(this.#binary, [], { stdio: ["pipe", "pipe", "pipe"], windowsHide: true });
    child.stdin.on("error", () => {});
    child.stderr.on("data", (chunk: Buffer) => {
      for (const listener of this.#stderrListeners) listener(chunk.toString("utf8"));
    });
    // Lines end at "\n" only: node:readline would also end one at U+2028 and U+2029, which serde_json writes raw (a
    // page title or text that holds one would cut the reply in two).
    onJsonLines(child.stdout, (line) => {
      if (child === this.#child) this.#line(line);
    });
    // "close" comes after the last line of the child was read; "error" alone when it could not start at all.
    let ended = false;
    const end = () => {
      if (ended) return;
      ended = true;
      this.#ended(child);
    };
    child.once("close", end);
    child.once("error", end);
    return child;
  }

  #line(line: string): void {
    let message: Reply & { event?: string; payload?: BrowserHostEvent };
    try {
      message = JSON.parse(line);
    } catch {
      return;
    }
    if (message.event === "browser" && message.payload) {
      if (message.payload.kind === "browser.started") this.#browserPid = message.payload.pid ?? null;
      if (message.payload.kind === "exited") this.#browserPid = null;
      for (const listener of this.#listeners) listener(message.payload);
      return;
    }
    const waiter = this.#pending.get(message.id);
    if (!waiter) return;
    this.#pending.delete(message.id);
    if (message.ok) waiter.resolve(message.result);
    else waiter.reject(new BrowserHostError(message.error?.code ?? "INTERNAL", message.error?.message ?? "failed"));
  }

  #ended(child: ChildProcessWithoutNullStreams): void {
    if (child !== this.#child) return;
    const exited = new BrowserHostError("EXITED", "codebot-browser-host exited");
    for (const waiter of this.#pending.values()) waiter.reject(exited);
    this.#pending.clear();
    if (this.#closed) {
      this.#gone = exited;
      return;
    }
    // The host died without being asked to: its browser would stay behind (and keep the profile locked).
    this.#endBrowser();
    for (const listener of this.#listeners) listener({ kind: "exited", reason: "host" });
    const now = Date.now();
    while (this.#restarts.length > 0 && now - (this.#restarts[0] ?? now) >= RESTART_WINDOW_MS) this.#restarts.shift();
    if (!this.#restart || this.#restarts.length >= RESTART_LIMIT) {
      this.#gone = exited;
      return;
    }
    this.#restarts.push(now);
    this.#restarting = this.#restartHost().finally(() => {
      this.#restarting = null;
    });
  }

  async #restartHost(): Promise<void> {
    this.#child = this.#spawn();
    await this.#replay("restarted");
  }

  /** The last `launch` and the remembered settings, on a new host process. */
  async #replay(why: "restarted" | "started again"): Promise<void> {
    const launch = this.#launched;
    if (launch === null) return;
    try {
      await this.#send("launch", { ...launch });
    } catch (error) {
      // The new host runs, but without a browser: calls fail with the host's own "not launched" text.
      for (const listener of this.#stderrListeners)
        listener(`browser host ${why}, launch failed: ${error instanceof Error ? error.message : String(error)}\n`);
      return;
    }
    for (const [method, params] of this.#remembered) await this.#send(method, { ...params }).catch(() => {});
  }

  /**
   * Ends the host process while it has no browser, no call running and a lazy `launch` (after the start-up check of
   * `launch`): nothing of the agents' browser stays in memory until it is used. A call that needs the host starts it
   * again (with the last `launch` and the remembered settings); the others are answered here as the host would.
   */
  park(): boolean {
    const child = this.#child;
    if (
      child === null ||
      this.#closed ||
      this.#restarting !== null ||
      this.#unparking !== null ||
      this.#browserPid !== null ||
      this.#pending.size > 0 ||
      this.#launched?.lazy !== true
    )
      return false;
    this.#child = null;
    child.stdin.end();
    return true;
  }

  /** True while parked (no host process). */
  get parked(): boolean {
    return this.#child === null && !this.#closed;
  }

  /** Ends the browser of a host that died (Unix: its process group; Windows: the job object of the host did it). */
  #endBrowser(): void {
    const pid = this.#browserPid;
    this.#browserPid = null;
    if (pid === null || process.platform === "win32") return;
    try {
      process.kill(-pid, "SIGKILL");
    } catch {}
  }

  /**
   * The host runs at most 16 requests at once and answers `BUSY` (not run) to more; the TypeScript engine has no such
   * limit, so the call is sent again after a short wait (20 ms, doubling up to 500 ms; about 60 s in all).
   */
  async #sendWhenFree<T>(method: string, params: BrowserCallParams): Promise<T> {
    for (let attempt = 0; ; attempt += 1) {
      try {
        return await this.#send<T>(method, params);
      } catch (error) {
        if (!(error instanceof BrowserHostError) || error.code !== "BUSY" || attempt >= BUSY_RETRIES) throw error;
        await new Promise((resolve) => setTimeout(resolve, Math.min(500, 20 * 2 ** attempt)));
        if (this.#gone) throw this.#gone;
      }
    }
  }

  #send<T>(method: string, params: BrowserCallParams): Promise<T> {
    const id = this.#next++;
    return new Promise<T>((resolve, reject) => {
      // biome-ignore lint/nursery/noUnsafeTypeAssertion: the result type is the caller's contract with the host method
      this.#pending.set(id, { resolve: resolve as (value: unknown) => void, reject });
      const child = this.#child;
      if (child === null) {
        this.#pending.delete(id);
        reject(new BrowserHostError("EXITED", "codebot-browser-host is not running"));
        return;
      }
      child.stdin.write(`${JSON.stringify({ id, method, params })}\n`);
    });
  }

  call<T = unknown>(method: string, params: BrowserCallParams = {}): Promise<T> {
    if (this.#restarting) return this.#restarting.then(() => this.call<T>(method, params));
    if (this.#unparking) return this.#unparking.then(() => this.call<T>(method, params));
    if (this.#gone) return Promise.reject(this.#gone);
    if (REMEMBERED_CALLS.has(method)) this.#remembered.set(method, { ...params });
    if (this.#child === null) {
      if (this.#closed) return Promise.reject(new BrowserHostError("EXITED", "codebot-browser-host is closed"));
      // Without a launch the host refuses `tabs` and `downloads` ("not launched"): it is started to give that answer.
      const unlaunched = this.#launched === null && (method === "tabs" || method === "downloads");
      const local = unlaunched ? undefined : parkedAnswer(method);
      if (local !== undefined) {
        if (method === "close") this.#launched = null;
        // biome-ignore lint/nursery/noUnsafeTypeAssertion: the same shape the host answers for this method
        return Promise.resolve(local as T);
      }
      this.#unparking = (async () => {
        this.#child = this.#spawn();
        await this.#replay("started again");
      })().finally(() => {
        this.#unparking = null;
      });
      return this.#unparking.then(() => this.call<T>(method, params));
    }
    const sent = this.#sendWhenFree<T>(method, params);
    if (method === "launch")
      return sent.then((result) => {
        this.#launched = { ...params };
        return result;
      });
    if (method === "close")
      return sent.then((result) => {
        this.#launched = null;
        return result;
      });
    return sent;
  }

  /** What the host prints on its error stream (tests check that no secret is in it). */
  onStderr(listener: (text: string) => void): void {
    this.#stderrListeners.push(listener);
  }

  onEvent(listener: (event: BrowserHostEvent) => void): void {
    this.#listeners.push(listener);
  }

  /** Closing stdin makes the host close the browser (whole process tree) and exit. */
  close(): void {
    this.#closed = true;
    this.#child?.stdin.end();
  }

  launch(params: BrowserLaunchParams): Promise<BrowserLaunchResult> {
    return this.call("launch", { ...params });
  }
  /**
   * Download Chrome Headless Shell into `chromeRoot` (default: the folder of `launch`). Only after the person agreed;
   * `browser.download` events report the progress.
   */
  downloadBrowser(chromeRoot?: string): Promise<{ program: string }> {
    return this.call("downloadBrowser", chromeRoot === undefined ? {} : { chromeRoot });
  }
  /** What `openTab` asks when no browser is there (`NO_BROWSER`): true = there is one now, open the tab again. */
  onNoBrowser(handler: () => Promise<boolean>): void {
    this.#noBrowser = handler;
  }
  tabs(): Promise<{ tabId: string; url: string; title: string; openerId: string | null }[]> {
    return this.call("tabs");
  }
  async openTab(url = "about:blank", options: BrowserOpenTabOptions = {}): Promise<{ tabId: string }> {
    try {
      return await this.call<{ tabId: string }>("openTab", { url, ...options });
    } catch (error) {
      const ask = this.#noBrowser;
      if (!(error instanceof BrowserHostError) || error.code !== "NO_BROWSER" || ask === null || !(await ask()))
        throw error;
      return this.call<{ tabId: string }>("openTab", { url, ...options });
    }
  }
  closeTab(tabId: string): Promise<{ ok: true }> {
    return this.call("closeTab", { tabId });
  }
  activateTab(tabId: string): Promise<{ ok: true }> {
    return this.call("activateTab", { tabId });
  }
  navigate(
    tabId: string,
    url: string,
    waitUntil: BrowserWaitUntil = "load",
    timeoutMs = 30_000,
  ): Promise<{ url: string; sameDocument: boolean; aborted: boolean; elapsedMs: number }> {
    return this.call("navigate", { tabId, url, waitUntil, timeoutMs });
  }
  reload(tabId: string, waitUntil: BrowserWaitUntil = "load"): Promise<{ ok: true }> {
    return this.call("reload", { tabId, waitUntil });
  }
  back(tabId: string): Promise<{ moved: boolean }> {
    return this.call("back", { tabId });
  }
  forward(tabId: string): Promise<{ moved: boolean }> {
    return this.call("forward", { tabId });
  }
  location(tabId: string): Promise<{ url: string; title: string }> {
    return this.call("url", { tabId });
  }
  /**
   * Without `options`: the plain host `eval`. With `options` (TS `BrowserCdpEngine.evaluate`): the host `evaluate`, which
   * clamps `timeoutMs` to 1..30000 ms, can skip awaiting a promise, turns `undefined` into null on request, refuses a
   * result over `maxBytes` (adding `overflowNote`) and fails with the TS texts ("Browser evaluation failed: ...").
   */
  evaluate(
    tabId: string,
    expression: string,
    options?: {
      awaitPromise?: boolean;
      timeoutMs?: number;
      undefinedAsNull?: boolean;
      maxBytes?: number;
      overflowNote?: string;
    },
  ): Promise<{ value: unknown }> {
    if (options === undefined) return this.call("eval", { tabId, expression });
    return this.call("evaluate", { tabId, expression, ...options });
  }
  /** `settle` waits for skeletons and young empty pages like the TS tab (up to `timeoutMs`). Card values and typed secrets registered with `cardFilled`/`documentSecret` are hidden. */
  snapshot(
    tabId: string,
    includeText = true,
    options: { settle?: boolean; timeoutMs?: number } = {},
  ): Promise<RustBrowserSnapshot> {
    return this.call("snapshot", { tabId, includeText, ...options });
  }
  cardFilled(tabId: string, number: string, securityCode: string): Promise<{ ok: true }> {
    return this.call("cardFilled", { tabId, number, securityCode });
  }
  documentSecret(tabId: string, secret: string, shown = false): Promise<{ ok: true }> {
    return this.call("documentSecret", { tabId, secret, shown });
  }
  endDocument(tabId: string): Promise<{ ok: true }> {
    return this.call("endDocument", { tabId });
  }
  /** Secure submit: document requests whose address carries one of `secrets` fail until `secretGuardEnd` (TS `will-frame-navigate` guard). */
  secretGuardStart(tabId: string, secrets: string[]): Promise<{ ok: true }> {
    return this.call("secretGuardStart", { tabId, secrets });
  }
  secretGuardEnd(tabId: string): Promise<{ leaked: boolean }> {
    return this.call("secretGuardEnd", { tabId });
  }
  /** Runs `declaration(...args)` in the page's automation world (no element). */
  automationCall(tabId: string, declaration: string, args: BrowserParamValue[] = []): Promise<{ value: unknown }> {
    return this.call("automationCall", { tabId, function: declaration, args });
  }
  /** TS `navigationHistory.clear()`. */
  historyClear(tabId: string): Promise<{ ok: true }> {
    return this.call("historyClear", { tabId });
  }
  /**
   * What the person typed for the HTTP sign-in of `origin` and `realm` (from a `tab.httpSignIn` event): the next challenge of
   * the tab's main document uses it, once, match or not. Reload the tab after.
   */
  httpSignInAnswer(
    tabId: string,
    answer: { origin: string; realm: string; username: string; password: string },
  ): Promise<{ ok: true }> {
    return this.call("httpSignInAnswer", { tabId, ...answer });
  }
  /** Cookies of a sign-in into the cookie store of the tab's browser context; `set` = how many Chrome accepted. */
  signInCookies(tabId: string, cookies: readonly BrowserSignInCookie[]): Promise<{ set: number }> {
    return this.call("signInCookies", { tabId, cookies: [...cookies] });
  }
  /** The size last set with `setViewport` (`width` null = the window's own size). */
  viewportGet(tabId: string): Promise<{ width: number | null; height: number | null; scale: number | null }> {
    return this.call("viewportGet", { tabId });
  }
  /** Back to the window's own size. */
  viewportClear(tabId: string): Promise<{ ok: true }> {
    return this.call("viewportClear", { tabId });
  }
  /** Report the cursor shape under the pointer of `paneInput` as `cursor` events. */
  cursorWatch(tabId: string, enabled: boolean): Promise<{ ok: true }> {
    return this.call("cursorWatch", { tabId, enabled });
  }
  /** Stops a running download (`canceled` event follows). */
  cancelDownload(guid: string): Promise<{ ok: true }> {
    return this.call("cancelDownload", { guid });
  }
  scrubText(tabId: string, text: string): Promise<{ text: string }> {
    return this.call("scrubText", { tabId, text });
  }
  drag(
    tabId: string,
    from: RustBrowserTarget,
    to: RustBrowserTarget,
    options: ActionTimeout = {},
  ): Promise<ActionResult> {
    return this.call("drag", { tabId, from: targetValue(from), to: targetValue(to), ...options });
  }
  uploadFiles(
    tabId: string,
    target: RustBrowserTarget,
    paths: string[],
    options: ActionTimeout = {},
  ): Promise<{ ok: true }> {
    return this.call("uploadFiles", { tabId, ...targetParams(target), paths, ...options });
  }
  /**
   * Runs `declaration` with the element of `target` as `this` (the app's card fill of a hosted page): focus first when
   * `focus`, then `insertText` typed into it afterwards. The function runs in the page's automation world; returns its value.
   */
  nodeCall(
    tabId: string,
    target: RustBrowserTarget,
    declaration: string,
    args: BrowserParamValue[] = [],
    options: NodeCallOptions = {},
  ): Promise<{ value: unknown }> {
    return this.call("nodeCall", {
      tabId,
      ...targetParams(target),
      function: declaration,
      args,
      ...(options.focus ? { focus: true } : {}),
      ...(options.insertText === undefined ? {} : { insertText: options.insertText }),
      ...(options.frameWorld ? { frameWorld: true } : {}),
      ...(options.through === undefined ? {} : { through: options.through }),
    });
  }
  describeTargets(tabId: string, refs: string[]): Promise<(TargetCandidateText | null)[]> {
    return this.call("describeTargets", { tabId, refs });
  }
  paneInput(tabId: string, input: BrowserPaneInput): Promise<{ ok: true }> {
    return this.call("paneInput", { tabId, input });
  }
  selectionText(tabId: string, max = 10_000): Promise<{ text: string | null }> {
    return this.call("selectionText", { tabId, max });
  }
  recordingStart(
    tabId: string,
    frame: { viewportMode?: "fill" | "custom"; width?: number; height?: number; scale?: number } = {},
  ): Promise<{ ok: true }> {
    return this.call("recordingStart", { tabId, ...frame });
  }
  recordingStop(tabId: string, reason?: BrowserRecordingArtifact["stoppedReason"]): Promise<BrowserRecordingArtifact> {
    return this.call("recordingStop", { tabId, ...(reason === undefined ? {} : { reason }) });
  }
  recordingActive(tabId: string): Promise<{ recording: boolean }> {
    return this.call("recordingActive", { tabId });
  }
  /** Challenge (CAPTCHA, bot check, block page) on the page now; with `wait` also the TS wait loop and the model-facing text. */
  challenge(
    tabId: string,
    params: BrowserChallengeParams = {},
  ): Promise<{ detected: RustDetectedChallenge | null; challenge: RustBrowserChallenge | null }> {
    return this.call("challenge", { tabId, ...params });
  }
  /** The user took over this tab: a check that is still there afterwards is reported as a block. */
  challengeTakeover(tabId: string): Promise<{ ok: true }> {
    return this.call("challengeTakeover", { tabId });
  }
  /** Caller state for the limits: running control sessions (`tabId: null` = the owner's tabs) and running thread ids. */
  tabsControl(
    sessions: { tabId: string | null; threadId: string }[],
    runningThreadIds: string[],
  ): Promise<{ ok: true }> {
    return this.call("tabsControl", { sessions, runningThreadIds });
  }
  /** `held` = shown to the user, busy, signing in, take-over sign-in or teach recording: such a tab is never closed. */
  tabsHold(tabId: string, held: boolean): Promise<{ ok: true }> {
    return this.call("tabsHold", { tabId, held });
  }
  /** A tool used the tab (TS `tab.lastUsedAt = now`). */
  tabsTouch(tabId: string): Promise<{ ok: true }> {
    return this.call("tabsTouch", { tabId });
  }
  tabsShare(tabId: string, threadId: string): Promise<{ ok: true }> {
    return this.call("tabsShare", { tabId, threadId });
  }
  tabsSweep(idleCloseMs?: number): Promise<{ closed: string[] }> {
    return this.call("tabsSweep", idleCloseMs === undefined ? {} : { idleCloseMs });
  }
  /** The user changed the agent tab limit (TS `applyAgentTabLimit`). */
  tabsApplyLimit(agentTabLimit: number): Promise<{ closed: string[] }> {
    return this.call("tabsApplyLimit", { agentTabLimit });
  }
  /** Why a tab is gone: the exact TS message, or `message: null` when the host does not know the tab. */
  tabsClosedNote(
    tabId: string,
  ): Promise<{ message: string | null; ownerThreadId: string | null; ownerAgentId: string | null }> {
    return this.call("tabsClosedNote", { tabId });
  }
  /**
   * Flags the host cannot see. `held` is the in-use signal (see status file, For p4-core 1). `sharedContext` and `uploads`
   * keep a tab awake; `secret`, `takeover` and `userControl` stop cookie banner clicks (a take-over also stops a running one).
   */
  tabsFlags(tabId: string, flags: BrowserTabFlags): Promise<{ ok: true }> {
    return this.call("tabsFlags", { tabId, ...flags });
  }
  /** Memory is low: tabs sleep after 5 minutes instead of 15 (TS `memoryLow`). */
  tabsMemory(low: boolean): Promise<{ ok: true }> {
    return this.call("tabsMemory", { low });
  }
  /** One sleep sweep (TS `#sleepIdleTabs` with the freeze step); the host also does it on its own timer when `launch({sleep})` is set. */
  tabsSleepSweep(): Promise<{ frozen: string[]; slept: string[] }> {
    return this.call("tabsSleepSweep");
  }
  /** TS `releaseIdleTabs`: sleep tabs of owners whose threads are not running. */
  tabsRelease(runningThreadIds: string[]): Promise<{ slept: string[] }> {
    return this.call("tabsRelease", { runningThreadIds });
  }
  tabSleep(tabId: string): Promise<{ slept: boolean }> {
    return this.call("tabSleep", { tabId });
  }
  tabWake(tabId: string): Promise<{ woke: boolean }> {
    return this.call("tabWake", { tabId });
  }
  tabSleepState(tabId: string): Promise<{ sleeping: boolean; frozen: boolean; title: string | null }> {
    return this.call("tabSleepState", { tabId });
  }
  /** The preview saved when the tab fell asleep (base64 JPEG). */
  tabPreview(tabId: string): Promise<{ data: string; format: "jpeg" }> {
    return this.call("tabPreview", { tabId });
  }
  consentEnable(enabled: boolean): Promise<{ ok: true }> {
    return this.call("consentEnable", { enabled });
  }
  /** Run the cookie banner watcher now / stop it (TS `refuseCookieBanners` / `stopCookieBanners`). */
  consentRefuse(tabId: string): Promise<{ started: boolean }> {
    return this.call("consentRefuse", { tabId });
  }
  consentStop(tabId: string): Promise<{ ok: true }> {
    return this.call("consentStop", { tabId });
  }
  /** The user agent override the host applies to every tab (null when `identity: false`). */
  identity(): Promise<{
    userAgent: string;
    acceptLanguage: string;
    userAgentMetadata: BrowserUserAgentMetadata;
  } | null> {
    return this.call("identity");
  }
  /** The open geolocation question of a tab, if any. */
  locationRequest(tabId: string): Promise<{ request: BrowserPermissionRequest | null }> {
    return this.call("locationRequest", { tabId });
  }
  /** TS `answerPermission`. */
  locationAnswer(answer: {
    tabId: string;
    requestId: string;
    allow: boolean;
    always?: boolean;
    location?: BrowserGeoLocation;
  }): Promise<{ ok: true }> {
    return this.call("locationAnswer", answer);
  }
  locationForget(tabId: string): Promise<{ ok: true }> {
    return this.call("locationForget", { tabId });
  }
  locationClear(): Promise<{ ok: true }> {
    return this.call("locationClear");
  }
  /** Set (or with no argument clear) the position of one tab without a question. */
  locationSet(tabId: string, location?: BrowserGeoLocation): Promise<{ ok: true }> {
    return this.call("locationSet", { tabId, ...(location ?? {}) });
  }
  /** The team side could not open the stream for an `egress.open` event. */
  egressRefuse(requestId: string, reason: BrowserEgressRefusal): Promise<{ refused: boolean }> {
    return this.call("egressRefuse", { requestId, reason });
  }
  relayFailure(): Promise<{ failure: "unreachable" | "signIn" | "address" | null }> {
    return this.call("relayFailure");
  }
  /** `target` may be any `RustBrowserTarget` (also in `{target}`); `{x, y}` stays a point. */
  click(
    tabId: string,
    target:
      | { ref: string }
      | { target: RustBrowserTarget }
      | { x: number; y: number; button?: "left" | "middle" | "right"; clickCount?: number; modifiers?: number },
    options: { button?: "left" | "middle" | "right"; clickCount?: number; modifiers?: number; timeoutMs?: number } = {},
  ): Promise<ActionResult> {
    const resolved = "target" in target ? { target: targetValue(target.target) } : target;
    return this.call("click", { tabId, ...resolved, ...options });
  }
  /** TS `hover`: moves the pointer onto an element (page or frame in another process) or a point. */
  hover(tabId: string, target: RustBrowserTarget, options: ActionTimeout = {}): Promise<ActionResult> {
    return this.call("hover", { tabId, ...targetParams(target), ...options });
  }
  /** TS `setChecked`: checkbox or radio input; errors carry the TS texts. */
  setChecked(
    tabId: string,
    target: RustBrowserTarget,
    checked: boolean,
    options: ActionTimeout = {},
  ): Promise<ActionResult> {
    return this.call("setChecked", { tabId, ...targetParams(target), checked, ...options });
  }
  /**
   * `ref` stays for old callers; `target` takes any target kind. Without a target the focused element gets the text
   * (every character a key event). `mode` ("replace" is the TS default) wins over the older `clear` flag; `submit`
   * sends Enter at the end. With a target the focus chain is checked before typing (TS texts when the page moves focus).
   */
  type(
    tabId: string,
    text: string,
    options: {
      ref?: string;
      target?: RustBrowserTarget;
      clear?: boolean;
      mode?: "replace" | "append";
      submit?: boolean;
      timeoutMs?: number;
    } = {},
  ): Promise<ActionResult> {
    const { target, ...rest } = options;
    return this.call("type", {
      tabId,
      text,
      ...rest,
      ...(target === undefined ? {} : { target: targetValue(target) }),
    });
  }
  /** With a target the element is focused first and the key goes to its frame (TS `press`). */
  press(tabId: string, key: string, target?: RustBrowserTarget, options: ActionTimeout = {}): Promise<ActionResult> {
    return this.call("press", {
      tabId,
      key,
      ...(target === undefined ? {} : { target: targetValue(target) }),
      ...options,
    });
  }
  /**
   * TS `scroll`: no target = the page; an element target scrolls that element by `dx/dy`; a point gets a wheel event there.
   * A target without `dx`/`dy` scrolls the element into view. The old `{ref}` / `{x, y}` forms still work.
   */
  scroll(
    tabId: string,
    target:
      | { ref: string; dx?: number; dy?: number }
      | { target: RustBrowserTarget; dx?: number; dy?: number }
      | { dx?: number; dy?: number; x?: number; y?: number },
    options: ActionTimeout = {},
  ): Promise<{ ok: true }> {
    const resolved = "target" in target ? { ...target, target: targetValue(target.target) } : target;
    return this.call("scroll", { tabId, ...resolved, ...options });
  }
  select(
    tabId: string,
    target: RustBrowserTarget,
    values: string[],
    options: ActionTimeout = {},
  ): Promise<{ selected: string[] }> {
    return this.call("select", { tabId, ...targetParams(target), values, ...options });
  }
  /**
   * Look a target up without acting (TS `#resolveTargetEffect`): `ref` is the snapshot ref when the element is in the
   * last snapshot, else null. Throws the TS ambiguity / no-match / nth texts.
   */
  resolveTarget(
    tabId: string,
    target: RustBrowserTarget,
    options: { allowNonActionableRole?: boolean; describeAmbiguity?: boolean } = {},
  ): Promise<{ backendNodeId: number | null; targetId: string | null; x: number; y: number; ref: string | null }> {
    return this.call("resolveTarget", { tabId, ...targetParams(target), ...options });
  }
  /** TS `waitFor`: every given condition holds (text anywhere incl. frames, address, element target, `load` / `domcontentloaded` / `dom-quiet`). */
  waitFor(
    tabId: string,
    condition: {
      target?: RustBrowserTarget;
      text?: string;
      url?: string;
      state?: "load" | "domcontentloaded" | "dom-quiet";
    },
    timeoutMs = 30_000,
  ): Promise<{ ok: true }> {
    const { target, ...rest } = condition;
    return this.call("waitFor", {
      tabId,
      ...rest,
      ...(target === undefined ? {} : { target: targetValue(target) }),
      timeoutMs,
    });
  }
  /** Text lookup like the TS text target (AX tree, then visible text) over the page and its frames; up to 5 matches. */
  findText(
    tabId: string,
    text: string,
    exact = false,
  ): Promise<{ backendNodeId: number; targetId: string | null; role: string; name: string }[]> {
    return this.call("findText", { tabId, text, exact });
  }
  /** TS `pageStatus().focus` of the page. */
  focus(tabId: string): Promise<{ focus: RustBrowserFocus | null }> {
    return this.call("focus", { tabId });
  }
  /** TS `clickTargetAt`: role and name of the control under a user click (`inPage`) or under the pointer, through frames. */
  clickTargetAt(
    tabId: string,
    x: number,
    y: number,
    inPage = true,
  ): Promise<{ target: { role: string; name?: string } | null }> {
    return this.call("clickTargetAt", { tabId, x, y, inPage });
  }
  pageContains(tabId: string, text: string, timeoutMs = 5_000): Promise<{ matched: boolean }> {
    return this.call("pageContains", { tabId, text, timeoutMs });
  }
  handleDialog(tabId: string, accept: boolean, promptText?: string): Promise<{ ok: true }> {
    return this.call("handleDialog", { tabId, accept, ...(promptText === undefined ? {} : { promptText }) });
  }
  screenshot(
    tabId: string,
    options: {
      format?: "png" | "jpeg";
      quality?: number;
      fullPage?: boolean;
      target?: RustBrowserTarget;
      timeoutMs?: number;
    } = {},
  ): Promise<{ data: string }> {
    const { target, ...rest } = options;
    return this.call("screenshot", {
      tabId,
      ...rest,
      ...(target === undefined ? {} : { target: targetValue(target) }),
    });
  }
  setViewport(tabId: string, width: number, height: number, scale = 1): Promise<{ ok: true }> {
    return this.call("viewport", { tabId, width, height, scale });
  }
  screencastStart(
    tabId: string,
    options: { quality?: number; maxWidth?: number; maxHeight?: number } = {},
  ): Promise<{ ok: true }> {
    return this.call("screencastStart", { tabId, ...options });
  }
  screencastStop(tabId: string): Promise<{ ok: true }> {
    return this.call("screencastStop", { tabId });
  }
  downloads(): Promise<{ guid: string; url: string; filename: string; state: string; path: string | null }[]> {
    return this.call("downloads");
  }
  closeBrowser(): Promise<{ ok: true }> {
    return this.call("close");
  }
}
