import { execFile, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import {
  closeSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { chmod, mkdir, mkdtemp, rm } from "node:fs/promises";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { REPO } from "../harness/paths";
import { descendants, killTree, processTable } from "../harness/processes";
import { startEgressProxy } from "../mocks/egress-proxy";
import { importSmallBoard } from "../perf/velm-board";
import { check, fullScreenCheck, log, preferencesOf, results, sleep, text, topMemory, waitFor } from "./qa";

const BUILD = join(REPO, ".codebot-build", "velm-tauri");
const OUT = resolve(process.argv[2] ?? join(BUILD, "run"));
const SHELL_SOURCE = process.env.QA_SHELL ?? join(BUILD, "codebot-velm-qa-shell");
// velmd from the Velm clone's debug build: `QA_VELMD`, else the velm lane of `$OBC/tools/heavy.sh`, else the old place.
const VELMD_SOURCE =
  process.env.QA_VELMD ??
  (process.env.OBC
    ? join(process.env.OBC, "target", "velm", "debug", "velmd")
    : join(homedir(), "Developer", ".cargo-target-velm", "debug", "velmd"));
const PAGE_SCRIPT = join(REPO, "e2e", "velm", "tauri-page.js");
const WINDOWS_SCRIPT = join(REPO, "e2e", "fixtures", "windows.jxa.js");
mkdirSync(OUT, { recursive: true });

type Modifier = "meta" | "shift" | "alt" | "control";
type InputEvent =
  | { kind: "key"; chars: string; code: number; modifiers?: Modifier[] }
  | { kind: "mouse"; phase: "move" | "down" | "drag" | "up"; x: number; y: number };
interface Point {
  x: number;
  y: number;
}

const THEME_SWEEP_MS = 1_200 + 600;
const WHEEL_SWITCH = "Always zoom with the scroll wheel";

/** The ⌘Q probe of the quit check: each same-origin frame notes the key, its target and whether it was taken. */
/** Records, in every same-origin frame, whether a ⌘ key reached the page and whether a handler took it. */
const keyProbe = (store: string, key: string, code: string) => `(() => {
  const seen = [];
  window.${store} = seen;
  const install = (win, name) => {
    try {
      const focused = win.document.activeElement;
      seen.push({ frame: name, href: win.location.pathname, focus: focused ? focused.tagName + "." + focused.className : null, hasFocus: win.document.hasFocus() });
      win.addEventListener("keydown", (event) => {
        if (!event.metaKey || (event.key !== ${JSON.stringify(key)} && event.code !== ${JSON.stringify(code)})) return;
        const entry = { frame: name, key: true, target: event.target?.tagName ?? null, takenEarly: event.defaultPrevented };
        seen.push(entry);
        setTimeout(() => { entry.taken = event.defaultPrevented; }, 0);
      }, true);
      for (let index = 0; index < win.frames.length; index += 1) install(win.frames[index], name + "/" + index);
    } catch (error) {
      seen.push({ frame: name, error: String(error) });
    }
  };
  install(window, "main");
  return true;
})()`;
const QUIT_PROBE = keyProbe("__qaQuitProbe", "q", "KeyQ");

const KEYS = {
  comma: [",", 43],
  k: ["k", 40],
  p: ["p", 35],
  f: ["f", 3],
  v: ["v", 9],
  q: ["q", 12],
  n: ["n", 45],
  g: ["g", 5],
  s: ["s", 1],
  escape: ["\u001b", 53],
} as const satisfies Record<string, readonly [string, number]>;

interface Reply {
  id: number;
  ok?: unknown;
  value?: unknown;
  error?: unknown;
}

function isReply(value: unknown): value is Reply {
  return typeof value === "object" && value !== null && "id" in value && typeof value.id === "number";
}

interface GpuProbe {
  secure: boolean;
  origin: string;
  gpu: boolean;
  ua: string;
  adapter?: boolean;
  info?: { vendor: string; architecture: string; device: string; description: string };
  features?: string[];
  maxTextureDimension2D?: number;
  device?: boolean;
  format?: string;
}

interface Pending {
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
}

class Control {
  private readonly queue: { id: number; source: string }[] = [];
  private waiting: ServerResponse | null = null;
  private waitTimer: NodeJS.Timeout | null = null;
  private readonly pending = new Map<number, Pending>();
  private nextId = 1;
  hello: unknown = null;
  readonly server = createServer((request, response) => this.handle(request, response));

  listen(): Promise<string> {
    return new Promise((done) => {
      this.server.listen(0, "127.0.0.1", () => {
        const address = this.server.address();
        done(`http://127.0.0.1:${typeof address === "object" && address ? address.port : 0}`);
      });
    });
  }

  private handle(request: IncomingMessage, response: ServerResponse): void {
    response.setHeader("access-control-allow-origin", "*");
    response.setHeader("content-type", "application/json");
    if (request.method === "GET" && request.url === "/next") {
      this.park(response);
      return;
    }
    if (request.method !== "POST") {
      response.statusCode = 404;
      response.end("{}");
      return;
    }
    const chunks: Buffer[] = [];
    request.on("data", (chunk: Buffer) => chunks.push(chunk));
    request.on("end", () => {
      response.end("{}");
      let body: unknown = null;
      try {
        body = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      } catch {
        return;
      }
      if (request.url === "/hello") this.hello = body;
      if (request.url === "/result") this.settle(body);
    });
  }

  private settle(body: unknown): void {
    if (!isReply(body)) return;
    const pending = this.pending.get(body.id);
    if (!pending) return;
    this.pending.delete(body.id);
    if (body.ok === true) pending.resolve(body.value ?? null);
    else pending.reject(new Error(String(body.error)));
  }

  private park(response: ServerResponse): void {
    const command = this.queue.shift();
    if (command) {
      response.end(JSON.stringify(command));
      return;
    }
    if (this.waiting) this.waiting.end("{}");
    if (this.waitTimer) clearTimeout(this.waitTimer);
    this.waiting = response;
    this.waitTimer = setTimeout(() => {
      if (this.waiting !== response) return;
      this.waiting = null;
      response.end("{}");
    }, 15_000);
  }

  private flush(): void {
    if (!this.waiting) return;
    const command = this.queue.shift();
    if (!command) return;
    const response = this.waiting;
    this.waiting = null;
    if (this.waitTimer) clearTimeout(this.waitTimer);
    response.end(JSON.stringify(command));
  }

  evaluate(source: string, timeoutMs = 60_000): Promise<unknown> {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`the page did not answer in ${timeoutMs} ms`));
      }, timeoutMs);
      this.pending.set(id, {
        resolve: (value) => {
          clearTimeout(timer);
          resolve(value);
        },
        reject: (error) => {
          clearTimeout(timer);
          reject(error);
        },
      });
      this.queue.push({ id, source });
      this.flush();
    });
  }

  close(): void {
    if (this.waitTimer) clearTimeout(this.waitTimer);
    this.waiting?.end(JSON.stringify({ stop: true }));
    this.waiting = null;
    this.server.closeAllConnections();
    this.server.close();
  }
}

const HELPERS = `(() => {
  if (window.__qa) return true;
  const squash = (value) => String(value ?? "").replace(/\\s+/gu, " ").trim();
  const visible = (el) => el.getClientRects().length > 0 && getComputedStyle(el).visibility !== "hidden";
  const implicitRole = (el) => {
    if (el.tagName === "BUTTON") return "button";
    if (el.tagName === "A" && el.hasAttribute("href")) return "link";
    if (el.tagName === "INPUT") return el.type === "checkbox" ? "checkbox" : "textbox";
    return null;
  };
  const roleOf = (el) => el.getAttribute("role") ?? implicitRole(el);
  const nameOf = (el) => {
    const label = el.getAttribute("aria-label");
    if (label) return squash(label);
    const by = el.getAttribute("aria-labelledby");
    if (by) return squash(by.split(/\\s+/u).map((id) => el.ownerDocument.getElementById(id)?.textContent ?? "").join(" "));
    if (el.labels && el.labels.length > 0) return squash([...el.labels].map((label) => label.textContent).join(" "));
    return squash(el.textContent);
  };
  const all = (role, name, root = document) =>
    [...root.querySelectorAll("*")].filter((el) => roleOf(el) === role && (name === null || nameOf(el) === name) && visible(el));
  const offset = (el) => {
    let x = 0;
    let y = 0;
    let view = el.ownerDocument.defaultView;
    while (view && view !== window) {
      const frame = view.frameElement;
      if (!frame) break;
      const rect = frame.getBoundingClientRect();
      x += rect.left + frame.clientLeft;
      y += rect.top + frame.clientTop;
      view = frame.ownerDocument.defaultView;
    }
    return { x, y };
  };
  const center = (el) => {
    const rect = el.getBoundingClientRect();
    const base = offset(el);
    return { x: base.x + rect.left + rect.width / 2, y: base.y + rect.top + rect.height / 2, width: rect.width, height: rect.height };
  };
  const velmShell = () => document.querySelector("iframe.velm-frame")?.contentDocument ?? null;
  const boardFrames = () => {
    const shell = velmShell();
    return shell ? [...shell.querySelectorAll("iframe")] : [];
  };
  const dialogsOf = (doc, extra) =>
    [...doc.querySelectorAll("dialog[open], [role='dialog']" + extra)].map((node) => squash(node.textContent).slice(0, 80));
  const fullscreen = { enabled: document.fullscreenEnabled === true, calls: [], mode: "refuse", fake: null };
  const refuse = function (options) {
    fullscreen.calls.push({
      target: String(this.className || this.tagName),
      active: navigator.userActivation ? navigator.userActivation.isActive : null,
      navigationUI: options?.navigationUI ?? null,
      mode: fullscreen.mode,
    });
    if (fullscreen.mode === "fake" && this.ownerDocument === document) {
      fullscreen.fake = this;
      queueMicrotask(() => document.dispatchEvent(new Event("fullscreenchange")));
      return Promise.resolve();
    }
    return Promise.reject(new TypeError("The test harness keeps the window out of full screen."));
  };
  const element = Object.getOwnPropertyDescriptor(Document.prototype, "fullscreenElement");
  Object.defineProperty(document, "fullscreenElement", {
    configurable: true,
    get: () => fullscreen.fake ?? element.get.call(document),
  });
  const exit = Document.prototype.exitFullscreen;
  document.exitFullscreen = function () {
    if (fullscreen.fake) {
      fullscreen.fake = null;
      queueMicrotask(() => document.dispatchEvent(new Event("fullscreenchange")));
      return Promise.resolve();
    }
    return exit.call(document);
  };
  const guard = (view) => {
    if (!view || view.__qaGuarded) return;
    view.__qaGuarded = true;
    view.Element.prototype.requestFullscreen = refuse;
    if ("webkitRequestFullscreen" in view.Element.prototype) view.Element.prototype.webkitRequestFullscreen = refuse;
  };
  guard(window);
  const guardFrames = () => {
    const shell = document.querySelector("iframe.velm-frame");
    guard(shell?.contentWindow);
    for (const frame of boardFrames()) guard(frame.contentWindow);
  };
  const state = () => {
    guardFrames();
    const surface = document.querySelector(".velm-surface");
    const section = document.querySelector("section.velm-page");
    const outer = {
      presenting: section?.hasAttribute("data-presenting") ?? false,
      fullscreen: document.fullscreenElement?.className ?? null,
      popoverOpen: surface ? surface.matches(":popover-open") : false,
      activeIsFrame: document.activeElement?.classList.contains("velm-frame") ?? false,
      settingsOpen: document.querySelector(".settings-modal-tab-panel[data-tab='velm']") !== null,
      velmTabSelected: document.querySelector("[role='tab'][aria-selected='true']")?.textContent?.trim() ?? null,
      stageHidden: document.querySelector(".velm-stage")?.hasAttribute("data-hidden") ?? null,
    };
    const shell = velmShell();
    const inner = shell
      ? { presentingTab: shell.documentElement.getAttribute("data-velm-presenting-tab"), dialogs: dialogsOf(shell, "") }
      : null;
    const boards = boardFrames().map((frame) => {
      const doc = frame.contentDocument;
      if (!doc || !doc.documentElement) return null;
      return {
        url: doc.location.pathname + doc.location.search,
        presenting: doc.documentElement.hasAttribute("data-velm-presenting"),
        dialogs: dialogsOf(doc, ", [role='listbox']"),
        canvas: doc.querySelectorAll("canvas").length,
        gpu: Boolean(frame.contentWindow?.navigator.gpu),
      };
    });
    return { outer, inner, boards };
  };
  const frameClock = () => {
    let count = 0;
    for (const frame of boardFrames()) {
      const view = frame.contentWindow;
      if (!view || typeof view.GPUCanvasContext !== "function") continue;
      count += 1;
      if (Array.isArray(view.__qaFrames)) continue;
      const frames = [];
      view.__qaFrames = frames;
      const proto = view.GPUCanvasContext.prototype;
      const original = proto.getCurrentTexture;
      proto.getCurrentTexture = function (...args) {
        frames.push(performance.timeOrigin + performance.now());
        return original.apply(this, args);
      };
    }
    return count;
  };
  const frameTimes = () =>
    boardFrames().flatMap((frame) => frame.contentWindow?.__qaFrames ?? []).sort((a, b) => a - b);
  const viewsOf = () => [velmShell()?.defaultView, ...boardFrames().map((frame) => frame.contentWindow)].filter(Boolean);
  const markThemes = () => {
    for (const view of viewsOf()) {
      if (view.__qaThemes) continue;
      view.__qaThemes = [];
      view.addEventListener("velm:themechange", () =>
        view.__qaThemes.push(view.document.documentElement.getAttribute("data-velm-theme")),
      );
    }
    return true;
  };
  const themes = () => {
    const views = viewsOf();
    return {
      obc: document.documentElement.dataset.codebotColorScheme ?? null,
      shell: velmShell()?.documentElement.getAttribute("data-velm-theme") ?? null,
      boards: boardFrames().map((frame) => frame.contentDocument?.documentElement?.getAttribute("data-velm-theme") ?? null),
      kept: views.length > 1 && views.every((view) => Array.isArray(view.__qaThemes)),
      changes: views.map((view) => view.__qaThemes ?? null),
    };
  };
  const byCommand = (id) => {
    for (const doc of [velmShell(), ...boardFrames().map((frame) => frame.contentDocument)]) {
      const row = doc?.querySelector(\`[role='option'][data-command='\${id}']\`);
      if (row && visible(row)) return center(row);
    }
    return null;
  };
  const exportButton = () => {
    for (const doc of boardFrames().map((frame) => frame.contentDocument)) {
      const button = [...(doc?.querySelectorAll("dialog[open] button[type='submit']") ?? [])].find(
        (node) => squash(node.textContent) === "Export" && !node.disabled,
      );
      if (button && visible(button)) return center(button);
    }
    return null;
  };
  const paletteOpen = () =>
    [velmShell(), ...boardFrames().map((frame) => frame.contentDocument)].some(
      (doc) => doc?.querySelector("dialog.velm-palette[open]") != null,
    );
  const boardText = () => boardFrames().map((frame) => squash(frame.contentDocument?.body?.textContent ?? "")).join(" ");
  const pointer = [];
  window.addEventListener("pointerdown", (event) => pointer.push({ x: event.clientX, y: event.clientY, trusted: event.isTrusted }), true);
  window.__qa = {
    all,
    nameOf,
    center,
    state,
    frameClock,
    frameTimes,
    fullscreen,
    guardFrames,
    pointer,
    boardFrames,
    markThemes,
    themes,
    byCommand,
    exportButton,
    boardText,
    paletteOpen,
  };
  return true;
})()`;

class ShellPage {
  constructor(private readonly control: Control) {}

  evaluate(source: string, timeoutMs?: number): Promise<unknown> {
    return this.control.evaluate(source, timeoutMs);
  }

  async json<T>(source: string, timeoutMs?: number): Promise<T> {
    const value = await this.evaluate(`(async () => JSON.stringify(await (${source})))()`, timeoutMs);
    if (typeof value !== "string") throw new Error(`no JSON from ${source.slice(0, 80)}`);
    return JSON.parse(value);
  }

  async input(events: InputEvent[]): Promise<void> {
    await this.evaluate(`window.__TAURI__.core.invoke("shell_test_input", { events: ${JSON.stringify(events)} })`);
  }

  async press(key: keyof typeof KEYS, modifiers: Modifier[] = []): Promise<void> {
    const [chars, code] = KEYS[key];
    await this.input([
      { kind: "key", chars: modifiers.includes("shift") ? chars.toUpperCase() : chars, code, modifiers },
    ]);
  }

  async clickAt(point: Point): Promise<void> {
    await this.input([
      { kind: "mouse", phase: "move", x: point.x, y: point.y },
      { kind: "mouse", phase: "down", x: point.x, y: point.y },
      { kind: "mouse", phase: "up", x: point.x, y: point.y },
    ]);
  }

  async centerOf(role: string, name: string | null, scope = "document"): Promise<Point> {
    const point = await this.json<Point | null>(
      `(() => { const el = window.__qa.all(${JSON.stringify(role)}, ${JSON.stringify(name)}, ${scope})[0]; return el ? window.__qa.center(el) : null; })()`,
    );
    if (!point) throw new Error(`no ${role} named ${JSON.stringify(name)}`);
    return point;
  }

  async click(role: string, name: string | null, scope?: string): Promise<void> {
    await this.clickAt(await this.centerOf(role, name, scope));
  }

  async snapshot(name: string): Promise<void> {
    await this.evaluate(`window.__TAURI__.core.invoke("shell_test_snapshot", { name: ${JSON.stringify(name)} })`).catch(
      () => undefined,
    );
  }
}

interface VelmState {
  outer: {
    presenting: boolean;
    fullscreen: string | null;
    popoverOpen: boolean;
    activeIsFrame: boolean;
    settingsOpen: boolean;
    velmTabSelected: string | null;
    stageHidden: boolean | null;
  };
  inner: { presentingTab: string | null; dialogs: string[] } | null;
  boards: ({ url: string; presenting: boolean; dialogs: string[]; canvas: number; gpu: boolean } | null)[];
}

interface FullscreenRecord {
  enabled: boolean;
  calls: { target: string; active: boolean | null; navigationUI: string | null; mode: string }[];
  mode: string;
}

function run(command: string, args: string[], env?: NodeJS.ProcessEnv): Promise<string> {
  return new Promise((done) => {
    execFile(command, args, { timeout: 10_000, maxBuffer: 8 << 20, env }, (_error, stdout) =>
      done(String(stdout ?? "")),
    );
  });
}

interface WebkitPids {
  webContent: number | null;
  gpu: number | null;
  networking: number | null;
}

async function ownedProcesses(shellPid: number, page: ShellPage): Promise<Map<number, string>> {
  const table = processTable();
  const live = new Set(table.map((row) => row.pid));
  const owned = new Map<number, string>([[shellPid, "shell"]]);
  for (const row of descendants(shellPid, table)) owned.set(row.pid, /velmd/u.test(row.command) ? "velmd" : "child");
  const webkit = await page.json<WebkitPids>(`window.__TAURI__.core.invoke("shell_test_processes")`);
  for (const [kind, pid] of [
    ["webkit-webcontent", webkit.webContent],
    ["webkit-gpu", webkit.gpu],
    ["webkit-networking", webkit.networking],
  ] as const) {
    if (pid === null || !live.has(pid))
      throw new Error(`the shell named no live ${kind} process: ${JSON.stringify(webkit)}`);
    owned.set(pid, kind);
  }
  return owned;
}

async function memoryPoint(shellPid: number, page: ShellPage) {
  const readings: Record<string, number>[] = [];
  for (let index = 0; index < 3; index += 1) {
    const owned = await ownedProcesses(shellPid, page);
    const memory = await topMemory();
    const byKind: Record<string, number> = {};
    let total = 0;
    for (const [pid, kind] of owned) {
      const bytes = memory.get(pid) ?? 0;
      byKind[kind] = (byKind[kind] ?? 0) + bytes;
      total += bytes;
    }
    byKind.total = total;
    readings.push(byKind);
    if (index < 2) await sleep(2_000);
  }
  const median = (key: string) => {
    const values = readings.map((entry) => entry[key] ?? 0).sort((a, b) => a - b);
    return Math.round((values[1] ?? 0) / 1048576);
  };
  return {
    totalMiB: median("total"),
    webContentMiB: median("webkit-webcontent"),
    gpuMiB: median("webkit-gpu"),
    networkingMiB: median("webkit-networking"),
    shellMiB: median("shell"),
    velmdMiB: median("velmd"),
  };
}

interface WindowRow {
  onscreen: boolean;
  alpha: number;
  layer: number;
  bounds: unknown;
}

async function shellWindows(pid: number): Promise<WindowRow[]> {
  const out = await run("/usr/bin/osascript", ["-l", "JavaScript", WINDOWS_SCRIPT], {
    ...process.env,
    CODEBOT_E2E_PID: String(pid),
  });
  try {
    return JSON.parse(out.trim() || "[]");
  } catch {
    return [];
  }
}

async function frontApp(): Promise<string | null> {
  const out = await run("/usr/bin/lsappinfo", ["front"]);
  return /ASN:(0x[0-9a-f]+-0x[0-9a-f]+)/iu.exec(out)?.[1] ?? null;
}

async function asnOf(pid: number): Promise<string | null> {
  const out = await run("/usr/bin/lsappinfo", ["find", `pid=${pid}`]);
  return /ASN:(0x[0-9a-f]+-0x[0-9a-f]+)/iu.exec(out)?.[1] ?? null;
}

interface Watch {
  seen: number;
  visible: WindowRow[];
  frontWasShell: number;
  samples: number;
  stop: () => void;
}

function watchWindows(pid: number, onVisible: () => void): Watch {
  const watch: Watch = { seen: 0, visible: [], frontWasShell: 0, samples: 0, stop: () => undefined };
  let running = true;
  let shellAsn: string | null = null;
  const loop = async () => {
    while (running) {
      const windows = await shellWindows(pid);
      watch.seen = Math.max(watch.seen, windows.length);
      const shown = windows.filter((row) => row.onscreen && row.alpha > 0);
      if (shown.length > 0 && watch.visible.length === 0) {
        watch.visible.push(...shown);
        onVisible();
      }
      shellAsn ??= await asnOf(pid);
      const front = await frontApp();
      watch.samples += 1;
      if (shellAsn && front === shellAsn) watch.frontWasShell += 1;
      await sleep(400);
    }
  };
  void loop();
  watch.stop = () => {
    running = false;
  };
  return watch;
}

async function runShell(): Promise<void> {
  for (const path of [SHELL_SOURCE, VELMD_SOURCE, PAGE_SCRIPT]) {
    if (!existsSync(path)) throw new Error(`${path} is missing; build first (e2e/velm/run.sh --tauri).`);
  }
  if (!readFileSync(SHELL_SOURCE).includes("CODEBOT_SHELL_TEST_SAVE_DIR")) {
    throw new Error(`${SHELL_SOURCE} has no test save answer, so an export would show a save panel; rebuild it.`);
  }
  const others = processTable().filter((row) => /codebot-velm-qa-shell/u.test(row.command));
  if (others.length > 0) throw new Error(`another velm-qa shell runs: ${others.map((row) => row.pid).join(", ")}`);
  const root = await mkdtemp(join(tmpdir(), "codebot-velm-tauri-"));
  const home = join(root, "home");
  const userData = join(root, "user-data");
  const saves = join(root, "saves");
  for (const dir of [home, userData, saves]) await mkdir(dir, { recursive: true });
  const shell = join(root, "codebot-velm-qa-shell");
  copyFileSync(SHELL_SOURCE, shell);
  await chmod(shell, 0o755);
  const velmd = join(root, "velmd");
  copyFileSync(VELMD_SOURCE, velmd);
  await chmod(velmd, 0o755);
  const control = new Control();
  const origin = await control.listen();
  const script = join(root, "page.js");
  writeFileSync(script, readFileSync(PAGE_SCRIPT, "utf8").replace("__VELM_QA_CONTROL__", origin));
  const egress = await startEgressProxy();
  const env: NodeJS.ProcessEnv = {
    PATH: "/usr/bin:/bin:/usr/sbin:/sbin",
    HOME: home,
    TMPDIR: process.env.TMPDIR,
    USER: process.env.USER,
    LOGNAME: process.env.LOGNAME,
    LANG: "en_US.UTF-8",
    CODEBOT_SHELL_TEST: "1",
    CODEBOT_SHELL_TEST_RENDER: "1",
    CODEBOT_SHELL_LOG: "info,codebot_velm_host=debug",
    SPIKE_MODE: "mock",
    CODEBOT_USER_DATA: userData,
    SPIKE_EVAL_FILE: script,
    SPIKE_REPORT_DIR: OUT,
    CODEBOT_VELM: "1",
    CODEBOT_VELMD_PATH: velmd,
    CODEBOT_SHELL_TEST_SAVE_DIR: saves,
    HTTP_PROXY: egress.origin,
    HTTPS_PROXY: egress.origin,
    ALL_PROXY: egress.origin,
    NO_PROXY: "127.0.0.1,localhost,::1",
    // For an A/B of the shell's own windows (the island, dock and Picture in Picture are on by default).
    ...(process.env.CODEBOT_TAURI_OVERLAYS ? { CODEBOT_TAURI_OVERLAYS: process.env.CODEBOT_TAURI_OVERLAYS } : {}),
  };
  const logFd = openSync(join(OUT, "shell.log"), "w");
  const child = spawn(shell, [], { env, cwd: root, stdio: ["ignore", logFd, logFd], detached: true });
  closeSync(logFd);
  const pid = child.pid ?? -1;
  let exit: string | null = null;
  child.on("exit", (code, signal) => {
    exit = signal ?? `code ${code}`;
  });
  const kill = () => {
    try {
      process.kill(-pid, "SIGKILL");
    } catch {}
  };
  const watch = watchWindows(pid, () => {
    log("a shell window is visible on screen: stopping the shell at once");
    kill();
  });
  const page = new ShellPage(control);
  try {
    await waitFor(
      "page hello",
      async () => control.hello,
      (value) => value !== null || exit !== null,
      120_000,
    );
    if (exit !== null) throw new Error(`the shell ended (${exit}) before its page loaded`);
    await page.evaluate(HELPERS);
    await waitFor(
      "the app with the real Velm group",
      () =>
        page.json<{ agents: boolean; velm: string | null }>(`(async () => {
          const api = window.codebot;
          if (!api?.velm?.status || !api.agent?.listAgents) return { agents: false, velm: null };
          const agents = await api.agent.listAgents();
          const name = agents?.[0]?.name ?? "";
          const status = await api.velm.status().catch(() => null);
          return { agents: name !== "" && document.body.textContent.includes(name), velm: status?.state ?? null };
        })()`),
      (value) => value.agents && value.velm !== null && value.velm !== "disabled",
      120_000,
    );
    await sleep(1_500);
    await page.snapshot("00-start");
    if (process.env.QA_DEBUG === "1") await debug(page);
    else await checks(page, pid, () => exit, watch, { shell, env, userData, saves });
  } finally {
    watch.stop();
    control.close();
    const tree = [pid, ...descendants(pid, processTable()).map((row) => row.pid)];
    if (exit === null) {
      try {
        process.kill(pid, "SIGTERM");
      } catch {}
      for (let index = 0; index < 40 && exit === null; index += 1) await sleep(250);
    }
    kill();
    killTree(
      processTable().filter((row) => tree.includes(row.pid)),
      "SIGKILL",
    );
    await egress.close().catch(() => undefined);
    await rm(root, { recursive: true, force: true, maxRetries: 3 }).catch(() => undefined);
  }
}

async function debug(page: ShellPage): Promise<void> {
  const probe = () =>
    page.json<unknown>(`(async () => {
      const errors = window.__velmQaErrors ?? [];
      const counts = {};
      for (const line of errors) counts[line.slice(0, 160)] = (counts[line.slice(0, 160)] ?? 0) + 1;
      const api = window.codebot;
      return {
        appInfo: await api.getAppInfo?.().catch((error) => String(error)),
        status: await api.velm.status().catch((error) => String(error)),
        stage: document.querySelector(".velm-stage")?.outerHTML.slice(0, 300) ?? null,
        velmNodes: [...document.querySelectorAll("[class*='velm']")].map((node) => node.className).slice(0, 20),
        tabs: window.__qa.all("tab", null).map((node) => window.__qa.nameOf(node)),
        buttons: window.__qa.all("button", null).map((node) => window.__qa.nameOf(node)).slice(0, 60),
        errors: Object.entries(counts).sort((a, b) => b[1] - a[1]).slice(0, 15),
      };
    })()`);
  log(`DEBUG start ${JSON.stringify(await probe())}`);
  await page.snapshot("debug-0");
  const info = await page.json<{ url: string; token: string }>("window.codebot.velm.connectInfo()");
  await importSmallBoard(new URL(info.url).origin, info.token);
  const boards = await page.json<unknown>("window.codebot.velm.listBoards()").catch((error) => text(error));
  log(`DEBUG boards ${JSON.stringify(boards).slice(0, 400)}`);
  const opened = await page
    .json<unknown>(
      `(async () => { const list = await window.codebot.velm.listBoards(); if (!list[0]) return "no board"; return window.codebot.velm.openBoard({ id: list[0].id }); })()`,
    )
    .catch((error) => text(error));
  log(`DEBUG open ${JSON.stringify(opened).slice(0, 400)}`);
  await sleep(10_000);
  log(`DEBUG after ${JSON.stringify(await probe())}`);
  log(
    `DEBUG webkit ${JSON.stringify(await page.json<unknown>(`window.__TAURI__.core.invoke("shell_test_processes")`))}`,
  );
  await page.snapshot("debug-1");
}

async function checks(
  page: ShellPage,
  pid: number,
  exited: () => string | null,
  watch: Watch,
  launch: Launch,
): Promise<void> {
  const state = () => page.json<VelmState>("window.__qa.state()");
  const fullscreen = () => page.json<FullscreenRecord>("window.__qa.fullscreen");

  await check("click calibration: a trusted click lands where the page put it", async () => {
    await page.clickAt({ x: 600, y: 300 });
    const seen = await waitFor(
      "pointerdown",
      () => page.json<{ x: number; y: number; trusted: boolean }[]>("window.__qa.pointer"),
      (rows) => rows.length > 0,
      5_000,
    );
    const first = seen[0];
    if (!first || Math.abs(first.x - 600) > 1 || Math.abs(first.y - 300) > 1 || !first.trusted) {
      throw new Error(JSON.stringify(seen));
    }
    return first;
  });

  await check("WebGPU in the shell's WKWebView: navigator.gpu, an adapter and a device", async () => {
    const gpu = await page.json<GpuProbe>(`(async () => {
      const result = { secure: window.isSecureContext, origin: location.origin, gpu: "gpu" in navigator, ua: navigator.userAgent };
      if (!navigator.gpu) return result;
      const adapter = await navigator.gpu.requestAdapter();
      result.adapter = adapter !== null;
      if (!adapter) return result;
      const info = adapter.info ?? {};
      result.info = { vendor: info.vendor, architecture: info.architecture, device: info.device, description: info.description };
      result.features = [...adapter.features].sort();
      result.maxTextureDimension2D = adapter.limits.maxTextureDimension2D;
      const device = await adapter.requestDevice();
      result.device = Boolean(device);
      result.format = navigator.gpu.getPreferredCanvasFormat();
      device.destroy();
      return result;
    })()`);
    if (gpu.secure !== true || gpu.gpu !== true || gpu.adapter !== true || gpu.device !== true) {
      throw new Error(JSON.stringify(gpu));
    }
    return gpu;
  });

  await check("7a: Velm tab in the settings page starts Velm in the background and shows its settings", async () => {
    await page.click("button", "Settings");
    await waitFor(
      "settings tab Velm",
      () => page.json<boolean>(`window.__qa.all("tab", "Velm").length > 0`),
      (value) => value,
      30_000,
    );
    await page.click("tab", "Velm");
    const starting = await page.json<boolean>(
      `document.body.textContent.includes("Starting Velm to read its settings")`,
    );
    await waitFor(
      "switch Snap to grid",
      () => page.json<boolean>(`window.__qa.all("switch", "Snap to grid").length > 0`),
      (value) => value,
      120_000,
    );
    const names = await page.json<string[]>(
      `[...document.querySelectorAll(".settings-modal-tab-panel[data-tab='velm'] .ui-switch-label")].map((node) => node.textContent.trim())`,
    );
    await page.snapshot("01-settings-velm");
    if (!["Align objects", "Fetch link previews", WHEEL_SWITCH].every((name) => names.includes(name))) {
      throw new Error(`rows ${JSON.stringify(names)}`);
    }
    return { startingShown: starting, rows: names };
  });

  const info = await page.json<{ url: string; token: string }>("window.codebot.velm.connectInfo()");
  const api = new URL(info.url).origin;
  const prefs = async () => {
    const response = await fetch(`${api}/api/v1/preferences`, { headers: { authorization: `Bearer ${info.token}` } });
    return preferencesOf(await response.text());
  };
  const velmSwitch = (name: string) =>
    page.json<{ checked: boolean; enabled: boolean } | null>(`(() => {
      const node = window.__qa.all("switch", ${JSON.stringify(name)})[0];
      return node ? { checked: node.checked ?? node.getAttribute("aria-checked") === "true", enabled: !node.disabled } : null;
    })()`);
  const changeAndBack = async (name: string, preference: "snapToGrid" | "wheelZooms") => {
    const before = await prefs();
    const was = (await velmSwitch(name))?.checked;
    if (was !== before[preference]) throw new Error(`switch ${was} but velmd ${before[preference]}`);
    const label = `(() => [...document.querySelectorAll(".settings-modal-tab-panel[data-tab='velm'] label")].find((node) => node.textContent.includes(${JSON.stringify(name)})))()`;
    const labelPoint = await page.json<Point>(`window.__qa.center(${label})`);
    await page.clickAt(labelPoint);
    await waitFor("velmd has the new value", prefs, (value) => value[preference] === !was);
    await waitFor(
      "switch settled",
      () => velmSwitch(name),
      (value) => value?.checked === !was && value.enabled,
    );
    await page.clickAt(labelPoint);
    await waitFor("velmd back", prefs, (value) => value[preference] === was);
    await waitFor(
      "switch back",
      () => velmSwitch(name),
      (value) => value?.checked === was && value.enabled,
    );
    return { before, after: await prefs() };
  };

  await check("7a: a switch in OBC changes velmd's preference through Velm, and back", async () => {
    return {
      snap: await changeAndBack("Snap to grid", "snapToGrid"),
      wheel: await changeAndBack(WHEEL_SWITCH, "wheelZooms"),
    };
  });

  const board = await importSmallBoard(api, info.token);
  const openBoard = () => page.evaluate(`window.codebot.velm.openBoard({ id: ${JSON.stringify(board.id)} })`);

  await check("deep link: velm.openBoard opens the Velm tab with the board, drawn with WebGPU", async () => {
    await openBoard();
    const shown = await waitFor(
      "board frame with a canvas",
      state,
      (value) => value.boards.some((entry) => entry !== null && entry.canvas > 0) && !value.outer.settingsOpen,
      90_000,
    );
    const clocks = await page.json<number>("window.__qa.frameClock()");
    await sleep(1_500);
    await page.snapshot("02-board");
    const frames = await page.json<number[]>("window.__qa.frameTimes()");
    const failure = await page.json<string | null>(
      `(() => { const doc = window.__qa.boardFrames()[0]?.contentDocument; return doc ? (doc.body.textContent.includes("no WebGPU") ? doc.body.textContent.trim().slice(0, 200) : null) : null; })()`,
    );
    if (failure) throw new Error(failure);
    return { boards: shown.boards, clocks, framesInFirstSecond: frames.length };
  });

  await check(
    "memory: Velm tab visible, hidden 30 s, shown again; frames stop while hidden and come back at once",
    async () => {
      await sleep(20_000);
      const visible = await memoryPoint(pid, page);
      const clocks = await page.json<number>("window.__qa.frameClock()");
      const framesVisible = (await page.json<number[]>("window.__qa.frameTimes()")).length;
      const back = await page.json<boolean>(
        `window.__qa.all("button", "Back", document.querySelector("section.velm-page")).length > 0`,
      );
      if (back) await page.click("button", "Back", `document.querySelector("section.velm-page")`);
      else {
        await page.evaluate(`(() => {
          if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
          document.querySelector(".velm-page h2")?.focus();
          return true;
        })()`);
        await page.press("escape");
      }
      const hiddenAt = await page.json<number>("performance.timeOrigin + performance.now()");
      await waitFor("Velm stage hidden", state, (value) => value.outer.stageHidden === true, 10_000);
      await sleep(30_000);
      const hidden = await memoryPoint(pid, page);
      const whileHidden = (await page.json<number[]>("window.__qa.frameTimes()")).filter(
        (at) => at > hiddenAt + 1_000,
      ).length;
      const shownAt = await page.json<number>(`(() => {
        const stage = document.querySelector(".velm-stage");
        window.__qaShown = undefined;
        if (stage) {
          new MutationObserver(() => {
            if (!stage.hasAttribute("data-hidden") && window.__qaShown === undefined) {
              window.__qaShown = performance.timeOrigin + performance.now();
            }
          }).observe(stage, { attributes: true, attributeFilter: ["data-hidden"] });
        }
        return performance.timeOrigin + performance.now();
      })()`);
      await openBoard();
      const firstFrame = await waitFor(
        "a board frame after showing",
        async () => {
          const shown = await page.json<number | null>("window.__qaShown ?? null");
          const since = shown ?? shownAt;
          const frames = (await page.json<number[]>("window.__qa.frameTimes()")).filter((time) => time > since);
          return { shown, first: frames[0] ?? null };
        },
        (value) => value.shown !== null && value.first !== null,
        10_000,
      );
      await sleep(30_000);
      const again = await memoryPoint(pid, page);
      if (whileHidden > 0) throw new Error(`${whileHidden} frames while hidden`);
      return {
        clocks,
        framesVisible,
        visible,
        hidden,
        again,
        framesWhileHidden: whileHidden,
        firstFrameAfterShowMs: Math.round((firstFrame.first ?? 0) - (firstFrame.shown ?? 0)),
      };
    },
  );

  const focusBoard = async () => {
    const frame = await page.json<Point>(`window.__qa.center(document.querySelector("iframe.velm-frame"))`);
    await page.clickAt(frame);
    await waitFor("focus in Velm", state, (value) => value.outer.activeIsFrame, 5_000);
  };
  const backToBoard = async () => {
    await openBoard();
    await waitFor(
      "Velm tab in front",
      state,
      (value) => !value.outer.settingsOpen && value.outer.stageHidden === false,
      20_000,
    );
    await sleep(500);
  };
  const settingsOpenAtVelm = () => waitFor("settings at Velm", state, (value) => value.outer.settingsOpen, 10_000);
  const closeSettings = async () => {
    await page.press("escape");
    await waitFor("settings closed", state, (value) => !value.outer.settingsOpen, 10_000).catch(() => undefined);
  };

  await check("7e: ⌘K in the focused Velm frame opens Velm's palette, not OBC's search", async () => {
    await focusBoard();
    await page.press("k", ["meta"]);
    const shown = await waitFor(
      "Velm palette",
      state,
      (value) =>
        (value.inner?.dialogs.length ?? 0) > 0 || value.boards.some((entry) => (entry?.dialogs.length ?? 0) > 0),
      10_000,
    );
    const obcDialogs = await page.json<number>(`window.__qa.all("dialog", null).length`);
    await page.snapshot("03-palette");
    await page.press("escape");
    if (obcDialogs > 0) throw new Error(`OBC dialogs open: ${obcDialogs}`);
    return { inner: shown.inner, boards: shown.boards.map((entry) => entry?.dialogs) };
  });

  // A ⌘ key meets the app menu before the page (the main web view is a wry child web view, CORE3 05:19), so ⌘, is
  // the Settings item's. That item acts on the key window only, and these hidden windows never are one: the item
  // itself is the check "the app menu's Settings item" below.
  await check("7e: ⌘, in the focused Velm frame goes to the app menu (Settings), not to the page", async () => {
    await focusBoard();
    await page.evaluate(keyProbe("__qaCommaProbe", ",", "Comma"));
    await page.press("comma", ["meta"]);
    await sleep(500);
    const probe = await page.json<Array<{ key?: boolean }>>("window.__qaCommaProbe ?? []", 2_000);
    const reached = probe.filter((entry) => entry.key === true);
    const now = await state();
    if (now.outer.settingsOpen) await closeSettings();
    if (reached.length > 0) throw new Error(JSON.stringify({ reachedPage: reached, outer: now.outer }));
    return { settingsOpen: now.outer.settingsOpen, frames: probe.length };
  });

  await check("a frame drawn on the board with the frame tool (F), so it can be presented", async () => {
    await backToBoard();
    await focusBoard();
    const box = await page.json<{ x: number; y: number; width: number; height: number }>(
      `window.__qa.center(document.querySelector("iframe.velm-frame"))`,
    );
    await page.press("f");
    await sleep(300);
    const left = box.x - box.width / 2;
    const top = box.y - box.height / 2;
    const from = { x: left + box.width * 0.3, y: top + box.height * 0.3 };
    const to = { x: left + box.width * 0.65, y: top + box.height * 0.65 };
    await page.input([
      { kind: "mouse", phase: "move", x: from.x, y: from.y },
      { kind: "mouse", phase: "down", x: from.x, y: from.y },
    ]);
    for (let step = 1; step <= 10; step += 1) {
      await page.input([
        {
          kind: "mouse",
          phase: "drag",
          x: from.x + ((to.x - from.x) * step) / 10,
          y: from.y + ((to.y - from.y) * step) / 10,
        },
      ]);
      await sleep(30);
    }
    await page.input([{ kind: "mouse", phase: "up", x: to.x, y: to.y }]);
    await sleep(500);
    await page.press("v");
    await page.press("escape");
    await sleep(500);
    await page.snapshot("03b-frame");
    return null;
  });

  await fullScreenCheck(
    "7b: ⇧⌘P asks for real full screen with the key press as activation (refused here); the board fills the window; Esc ends it",
    async () => {
      await backToBoard();
      await focusBoard();
      await page.evaluate(`window.__qa.fullscreen.mode = "refuse", window.__qa.fullscreen.calls.length = 0, true`);
      await page.press("p", ["meta", "shift"]);
      const on = await waitFor(
        "presenting",
        state,
        (value) => value.outer.presenting && value.outer.popoverOpen,
        15_000,
      );
      const asked = await fullscreen();
      await page.snapshot("04-presenting");
      await page.press("escape");
      const off = await waitFor(
        "presentation over",
        state,
        (value) => !value.outer.presenting && !value.outer.popoverOpen && !value.inner?.presentingTab,
        15_000,
      );
      const call = asked.calls[0];
      if (!asked.enabled || !call || call.target !== "velm-surface" || call.active !== true) {
        throw new Error(`full screen not asked as Electron asks: ${JSON.stringify(asked)}`);
      }
      return { fullscreen: asked, on: on.outer, velmOn: on.inner?.presentingTab, off: off.outer };
    },
  );

  await fullScreenCheck("7b: leaving full screen by the window (exitFullscreen) ends Velm's presentation", async () => {
    await focusBoard();
    await page.evaluate(`window.__qa.fullscreen.mode = "fake", window.__qa.fullscreen.calls.length = 0, true`);
    await page.press("p", ["meta", "shift"]);
    await waitFor(
      "presenting in full screen",
      state,
      (value) => value.outer.presenting && value.outer.fullscreen !== null,
      15_000,
    );
    await page.evaluate("document.exitFullscreen(), true");
    const off = await waitFor(
      "presentation over",
      state,
      (value) => !value.outer.presenting && !value.inner?.presentingTab,
      15_000,
    );
    await page.evaluate(`window.__qa.fullscreen.mode = "refuse", true`);
    return off.outer;
  });

  await fullScreenCheck("7c: the header menu lists Velm's commands; Presentation mode presents", async () => {
    await page.click("button", "Velm commands");
    await waitFor(
      "menu",
      () => page.json<number>(`window.__qa.all("menuitem", null).length`),
      (count) => count > 0,
      5_000,
    );
    const items = await page.json<string[]>(
      `window.__qa.all("menuitem", null).map((node) => window.__qa.nameOf(node))`,
    );
    await page.snapshot("05-menu");
    await page.click("menuitem", "Presentation mode");
    const on = await waitFor("presenting", state, (value) => value.outer.presenting, 15_000);
    await page.press("escape");
    await waitFor("over", state, (value) => !value.outer.presenting && !value.inner?.presentingTab, 15_000);
    return { items, popover: on.outer.popoverOpen, fullscreen: (await fullscreen()).calls.length };
  });

  await fullScreenCheck("7c: Keyboard shortcuts, About Velm and Commands open in Velm", async () => {
    const seen: { label: string; dialogs: (string[] | undefined)[]; focus: boolean }[] = [];
    for (const [label, needle] of [
      ["Keyboard shortcuts", "shortcut"],
      ["About Velm", "Velm"],
      ["Commands", ""],
    ] as const) {
      await page.click("button", "Velm commands");
      await waitFor(
        "menu",
        () => page.json<number>(`window.__qa.all("menuitem", ${JSON.stringify(label)}).length`),
        (count) => count > 0,
        5_000,
      );
      await page.click("menuitem", label);
      const shown = await waitFor(
        label,
        state,
        (value) =>
          [...(value.inner?.dialogs ?? []), ...value.boards.flatMap((entry) => entry?.dialogs ?? [])].some((line) =>
            line.toLowerCase().includes(needle.toLowerCase()),
          ),
        10_000,
      );
      seen.push({
        label,
        dialogs: [shown.inner?.dialogs, ...shown.boards.map((entry) => entry?.dialogs)],
        focus: shown.outer.activeIsFrame,
      });
      await page.snapshot(`06-${label.replaceAll(" ", "-")}`);
      await page.press("escape");
      await sleep(400);
    }
    return seen;
  });

  await fullScreenCheck("7c: Documentation opens Velm's documents", async () => {
    await page.click("button", "Velm commands");
    await waitFor(
      "menu",
      () => page.json<number>(`window.__qa.all("menuitem", "Documentation").length`),
      (count) => count > 0,
      5_000,
    );
    await page.click("menuitem", "Documentation");
    const shown = await waitFor(
      "documentation",
      state,
      (value) => value.boards.some((entry) => entry?.dialogs.some((line) => line.startsWith("Documentation"))),
      10_000,
    );
    await page.press("escape");
    await sleep(400);
    return shown.boards.map((entry) => entry?.dialogs);
  });

  await fullScreenCheck("7c: Velm settings from the menu opens OBC's settings at Velm", async () => {
    await page.click("button", "Velm commands");
    await waitFor(
      "menu",
      () => page.json<number>(`window.__qa.all("menuitem", "Velm settings").length`),
      (count) => count > 0,
      5_000,
    );
    await page.click("menuitem", "Velm settings");
    const shown = await settingsOpenAtVelm();
    await closeSettings();
    return shown.outer.velmTabSelected;
  });

  await check("theme: OBC's light and dark reach Velm's page and the open board live, with no reload", async () => {
    await backToBoard();
    const themes = () => page.json<Themes>("window.__qa.themes()");
    const original = await page.json<{ appearance: string }>("window.codebot.getAppAppearancePreference()");
    await page.evaluate("window.__qa.markThemes()");
    const seen: Record<string, Themes> = {};
    try {
      for (const appearance of ["light", "dark"] as const) {
        await page.evaluate(`window.codebot.setAppAppearancePreference({ appearance: "${appearance}" })`);
        seen[appearance] = await waitFor(
          `Velm in ${appearance}`,
          themes,
          (value) =>
            value.obc === appearance &&
            value.shell === appearance &&
            value.boards.length > 0 &&
            value.boards.every((theme) => theme === appearance),
          10_000,
        );
        await sleep(THEME_SWEEP_MS);
        await page.snapshot(`07-theme-${appearance}`);
      }
    } finally {
      await page.evaluate(
        `window.codebot.setAppAppearancePreference({ appearance: ${JSON.stringify(original.appearance)} })`,
      );
      await sleep(THEME_SWEEP_MS);
    }
    const after = await themes();
    if (!after.kept) throw new Error(`a Velm page reloaded: ${JSON.stringify(after)}`);
    if (!after.changes.every((list) => list?.includes("light") && list.includes("dark"))) {
      throw new Error(`no live theme change in every Velm page: ${JSON.stringify(after.changes)}`);
    }
    return { original: original.appearance, light: seen.light, dark: seen.dark, changes: after.changes };
  });

  await check(
    "export: PNG and SVG from Velm's palette are saved whole by the shell, with no panel in the test",
    async () => {
      const saved: { name: string; bytes: number }[] = [];
      for (const [keys, command, extension] of [
        [["p", "n", "g"], "ExportPng", ".png"],
        [["s", "v", "g"], "ExportSvg", ".svg"],
      ] as const) {
        await backToBoard();
        await focusBoard();
        const before = new Set(readdirSync(launch.saves));
        await page.press("k", ["meta"]);
        await waitFor("palette", () => page.json<boolean>("window.__qa.paletteOpen()"), Boolean, 10_000);
        for (const key of keys) await page.press(key);
        const row = await waitFor(
          command,
          () => page.json<Point | null>(`window.__qa.byCommand(${JSON.stringify(command)})`),
          (point) => point !== null,
          10_000,
        );
        if (row) await page.clickAt(row);
        const button = await waitFor(
          "Export button",
          () => page.json<Point | null>("window.__qa.exportButton()"),
          (point) => point !== null,
          15_000,
        );
        if (button) await page.clickAt(button);
        const name = await waitFor(
          `${extension} file`,
          async () =>
            readdirSync(launch.saves).find((entry) => !before.has(entry) && entry.endsWith(extension)) ?? null,
          (entry) => entry !== null,
          60_000,
        );
        const told = await waitFor(
          "Exported",
          () => page.json<string>("window.__qa.boardText()"),
          (words) => words.includes("Exported"),
          15_000,
        );
        if (!name || !told) throw new Error(`no ${extension} export`);
        const bytes = readFileSync(join(launch.saves, name));
        const whole =
          extension === ".png"
            ? bytes.subarray(0, 8).equals(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])) &&
              bytes.subarray(-8, -4).toString("latin1") === "IEND"
            : /<svg[\s>]/u.test(bytes.toString("utf8")) && bytes.toString("utf8").trimEnd().endsWith("</svg>");
        if (!whole || bytes.length < 200)
          throw new Error(`${name}: ${bytes.length} bytes, not a whole ${extension} file`);
        saved.push({ name, bytes: bytes.length });
        await page.snapshot(`08-export${extension.replace(".", "-")}`);
        await page.press("escape");
        await sleep(300);
      }
      return saved;
    },
  );

  await check("CSP: Velm's pages reach velmd on loopback and nothing else", async () => {
    const result = await page.json<{
      policy: string | null;
      outside: string;
      loopback: number | string;
      violations: string[];
    }>(`(async () => {
      const view = document.querySelector("iframe.velm-frame").contentWindow;
      const violations = [];
      view.document.addEventListener("securitypolicyviolation", (event) =>
        violations.push(event.effectiveDirective + " " + event.blockedURI),
      );
      const info = await window.codebot.velm.connectInfo();
      let outside = "fetched";
      try {
        await view.fetch("https://example.com/velm-qa");
      } catch (error) {
        outside = String(error);
      }
      let loopback = "refused";
      try {
        loopback = (await view.fetch(new URL("/api/v1/health", info.url))).status;
      } catch (error) {
        loopback = String(error);
      }
      await new Promise((done) => setTimeout(done, 300));
      const policy = view.document.querySelector('meta[http-equiv="Content-Security-Policy"]')?.content ?? null;
      return { policy, outside, loopback, violations };
    })()`);
    const blocked = result.outside !== "fetched" && result.violations.some((line) => line.startsWith("connect-src"));
    if (
      !blocked ||
      result.loopback !== 200 ||
      !result.policy?.includes("connect-src 'self' blob: data: http://127.0.0.1:*")
    ) {
      throw new Error(JSON.stringify(result));
    }
    return result;
  });

  await check("7e: the app menu's Settings item while Velm has focus opens the Velm section", async () => {
    await backToBoard();
    await focusBoard();
    const fired = await page.evaluate(`window.__TAURI__.core.invoke("shell_test_menu", { id: "app-settings" })`);
    const shown = await settingsOpenAtVelm();
    await closeSettings();
    return { fired, selected: shown.outer.velmTabSelected };
  });

  await fullScreenCheck("7b: hiding the Velm tab while presenting ends the presentation", async () => {
    await backToBoard();
    await focusBoard();
    await page.press("p", ["meta", "shift"]);
    await waitFor("presenting", state, (value) => value.outer.presenting, 15_000);
    try {
      const clicked = await page.evaluate(`window.__TAURI__.core.invoke("shell_test_menu", { id: "app-settings" })`);
      const off = await waitFor(
        "ended",
        state,
        (value) => !value.outer.presenting && !value.outer.popoverOpen && !value.inner?.presentingTab,
        15_000,
      );
      return { clicked, outer: off.outer };
    } finally {
      await closeSettings();
      if ((await state()).outer.presenting) {
        await focusBoard().catch(() => undefined);
        await page.press("escape");
        await waitFor("presentation over", state, (value) => !value.outer.presenting, 10_000).catch(() => undefined);
      }
    }
  });

  // A/B (`QA_SKIP_SINGLE=1`): no second start before the quit check.
  if (process.env.QA_SKIP_SINGLE !== "1") await singleInstanceCheck(page, pid, launch, exited);

  await check("safety: the shell window never went full screen or on screen, and never took the focus", async () => {
    const record = await fullscreen();
    const native = await page.json<{ fullScreen: boolean; focused: boolean }>(
      `window.__TAURI__.core.invoke("shell_test_window")`,
    );
    const detail = {
      fullscreenCalls: record.calls.length,
      nativeFullscreen: native.fullScreen,
      focused: native.focused,
      windowsSeen: watch.seen,
      visibleWindows: watch.visible.length,
      frontWasShell: watch.frontWasShell,
      samples: watch.samples,
      exited: exited(),
    };
    if (
      native.fullScreen ||
      native.focused ||
      watch.visible.length > 0 ||
      watch.frontWasShell > 0 ||
      exited() !== null
    ) {
      throw new Error(JSON.stringify(detail));
    }
    return detail;
  });

  // `QA_SKIP_SEARCH=1` leaves this check out (it moves the camera and selects a note just before the quit check).
  if (process.env.QA_SKIP_SEARCH !== "1") {
    await check(
      "search: a hit on the open board brings its words to the board's find bar, no reload (velm:reveal)",
      async () => {
        await backToBoard();
        const words = "measurement";
        const findBar = `(() => {
      const frame = window.__qa.boardFrames()[0];
      const doc = frame?.contentDocument;
      const panel = doc?.querySelector(".velm-find-panel");
      return {
        open: Boolean(panel && !panel.hidden),
        words: doc?.querySelector(".velm-find-input")?.value ?? null,
        count: doc?.querySelector(".velm-find-count")?.textContent ?? null,
        kept: frame?.contentWindow?.__qaKept === true,
        tabs: window.__qa.boardFrames().length,
      };
    })()`;
        const before = await page.json<{ tabs: number }>(`(() => {
      const frame = window.__qa.boardFrames()[0];
      if (frame?.contentWindow) frame.contentWindow.__qaKept = true;
      return { tabs: window.__qa.boardFrames().length };
    })()`);
        // What a search hit on a board already open sends: the host's own `velm:open-board` with the words (Velm's
        // protocol.md). The shell answers with `velm:reveal {find}` to that board's tab, with no reload.
        await page.evaluate(`(() => {
      const shell = document.querySelector("iframe.velm-frame");
      shell.contentWindow.postMessage(
        { type: "velm:open-board", protocol: 1, id: ${JSON.stringify(board.id)}, find: ${JSON.stringify(words)} },
        location.origin,
      );
      return true;
    })()`);
        const shown = await waitFor(
          "the words in the board's find bar",
          () =>
            page.json<{ open: boolean; words: string | null; count: string | null; kept: boolean; tabs: number }>(
              findBar,
            ),
          (value) => value.open && value.words === words && /\b12\b/u.test(value.count ?? ""),
          15_000,
        );
        if (!shown.kept || shown.tabs !== before.tabs) throw new Error(JSON.stringify({ before, shown }));
        // The bar is shut again for the checks after this one.
        await page.evaluate(`(() => {
      const view = window.__qa.boardFrames()[0]?.contentWindow;
      view?.dispatchEvent(new view.KeyboardEvent("keydown", { key: "Escape", code: "Escape", bubbles: true, cancelable: true }));
      return true;
    })()`);
        await waitFor(
          "the find bar shut",
          () => page.json<{ open: boolean }>(findBar),
          (value) => !value.open,
          5_000,
        );
        return { before, shown };
      },
    );
  }

  await check("no page errors in the main window", async () => {
    const errors = await page.json<string[]>("window.__velmQaErrors ?? []");
    const own = errors.filter((line) => /velm/iu.test(line));
    if (own.length > 0) throw new Error(JSON.stringify(own.slice(0, 5)));
    return { errors: errors.length, sample: errors.slice(0, 3) };
  });

  await quitCheck(page, pid, launch, exited, { backToBoard, focusBoard });
}

interface BoardRow {
  id: string;
  items: number;
}

function boardRows(value: unknown): BoardRow[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((row): BoardRow[] =>
    typeof row === "object" && row !== null && "id" in row && typeof row.id === "string"
      ? [{ id: row.id, items: "items" in row && typeof row.items === "number" ? row.items : -1 }]
      : [],
  );
}

interface Launch {
  shell: string;
  env: NodeJS.ProcessEnv;
  userData: string;
  saves: string;
}

interface Themes {
  obc: string | null;
  shell: string | null;
  boards: (string | null)[];
  kept: boolean;
  changes: (string | null)[][];
}

interface BoardMoves {
  backToBoard: () => Promise<void>;
  focusBoard: () => Promise<void>;
}

function velmdOf(pid: number): number[] {
  return descendants(pid, processTable())
    .filter((row) => /\/velmd(\s|$)/u.test(row.command))
    .map((row) => row.pid);
}

function itemCount(value: unknown): number {
  return boardRows(value).reduce((sum, row) => sum + Math.max(0, row.items), 0);
}

async function boardsOnDisk(velmd: string, dataDir: string, home: string): Promise<BoardRow[]> {
  const token = randomBytes(32).toString("hex");
  const child = spawn(
    velmd,
    ["serve", "--sidecar", "--data-dir", dataDir, "--port", "0", "--parent-pid", String(process.pid)],
    { env: { PATH: "/usr/bin:/bin", HOME: home, TMPDIR: process.env.TMPDIR, VELMD_TOKEN: token }, stdio: "pipe" },
  );
  child.stderr.resume();
  try {
    const url = await new Promise<string>((done, fail) => {
      let buffer = "";
      const timer = setTimeout(() => fail(new Error("velmd printed no ready line in 20 s")), 20_000);
      child.stdout.on("data", (chunk: Buffer) => {
        buffer += chunk.toString("utf8");
        for (const line of buffer.split("\n")) {
          const match = /"url"\s*:\s*"(http:\/\/127\.0\.0\.1:\d+)"/u.exec(line);
          if (line.includes('"ready"') && match?.[1]) {
            clearTimeout(timer);
            done(match[1]);
          }
        }
      });
      child.on("exit", (code) => {
        clearTimeout(timer);
        fail(new Error(`velmd ended (${code}) before it was ready`));
      });
    });
    const response = await fetch(`${url}/api/v1/boards`, { headers: { authorization: `Bearer ${token}` } });
    if (!response.ok) throw new Error(`velmd answered the board list with ${response.status}`);
    return boardRows(await response.json());
  } finally {
    child.stdin.end();
    for (let index = 0; index < 40 && child.exitCode === null; index += 1) await sleep(250);
    if (child.exitCode === null) child.kill("SIGKILL");
  }
}

async function singleInstanceCheck(page: ShellPage, pid: number, launch: Launch, exited: () => string | null) {
  await check("single instance: a second start hands over to the running app and leaves one velmd", async () => {
    const before = velmdOf(pid);
    const { SPIKE_EVAL_FILE: _script, ...env } = launch.env;
    const logFd = openSync(join(OUT, "second-start.log"), "w");
    const second = spawn(launch.shell, [], {
      env,
      cwd: launch.userData,
      stdio: ["ignore", logFd, logFd],
      detached: true,
    });
    closeSync(logFd);
    const code = await new Promise<number | string | null>((done) => {
      const timer = setTimeout(() => done("still running after 20 s"), 20_000);
      second.on("exit", (exit, signal) => {
        clearTimeout(timer);
        done(signal ?? exit);
      });
    });
    if (code !== 0) {
      try {
        process.kill(-(second.pid ?? 0), "SIGKILL");
      } catch {}
    }
    await sleep(1_000);
    const after = velmdOf(pid);
    const writers = processTable().filter(
      (row) => /\/velmd(\s|$)/u.test(row.command) && row.command.includes(launch.userData),
    );
    const status = await page.json<{ state: string; pid?: number }>("window.codebot.velm.status()");
    const detail = {
      secondExit: code,
      shellRuns: exited() === null,
      before,
      after,
      writers: writers.length,
      status: status.state,
    };
    if (code !== 0 || exited() !== null || after.length !== 1 || writers.length !== 1 || before[0] !== after[0]) {
      throw new Error(JSON.stringify(detail));
    }
    if (status.state !== "running") throw new Error(JSON.stringify(detail));
    return detail;
  });
}

async function quitCheck(
  page: ShellPage,
  pid: number,
  launch: Launch,
  exited: () => string | null,
  moves: BoardMoves,
): Promise<void> {
  await check("⌘Q quits in order: the page pushes its last edit, velmd stops, nothing is left over", async () => {
    const dataDir = join(launch.userData, "velm");
    const runtimeFile = join(dataDir, "runtime.json");
    if (!existsSync(runtimeFile)) throw new Error(`no ${runtimeFile} while velmd runs`);
    await moves.backToBoard();
    const before = itemCount(await page.json<unknown>("window.codebot.velm.listBoards()"));
    await moves.focusBoard();
    const box = await page.json<{ x: number; y: number; width: number; height: number }>(
      `window.__qa.center(document.querySelector("iframe.velm-frame"))`,
    );
    await page.press("f");
    await sleep(300);
    const left = box.x - box.width / 2;
    const top = box.y - box.height / 2;
    const from = { x: left + box.width * 0.7, y: top + box.height * 0.7 };
    const to = { x: left + box.width * 0.85, y: top + box.height * 0.85 };
    await page.input([
      { kind: "mouse", phase: "move", x: from.x, y: from.y },
      { kind: "mouse", phase: "down", x: from.x, y: from.y },
    ]);
    for (let step = 1; step <= 10; step += 1) {
      await page.input([
        {
          kind: "mouse",
          phase: "drag",
          x: from.x + ((to.x - from.x) * step) / 10,
          y: from.y + ((to.y - from.y) * step) / 10,
        },
      ]);
      await sleep(30);
    }
    await page.input([{ kind: "mouse", phase: "up", x: to.x, y: to.y }]);
    // A/B (`QA_QUIT_CARET=close`): the new frame's name field is shut (Escape) before ⌘Q, so no text field has focus.
    if (process.env.QA_QUIT_CARET === "close") {
      await sleep(500);
      await page.press("escape");
      await sleep(500);
    }
    const velmd = velmdOf(pid);
    // Where the ⌘Q goes: every same-origin frame records whether it saw the key and whether a page handler took it,
    // so a failure says whether the page, the shell or the injection kept it.
    await page.evaluate(QUIT_PROBE).catch(() => undefined);
    const logBefore = readFileSync(join(OUT, "shell.log"), "utf8").length;
    const asked = Date.now();
    await page.press("q", ["meta"]).catch(() => undefined);
    await sleep(400);
    const probe = await page.json<unknown>("window.__qaQuitProbe ?? null", 2_000).catch((error) => text(error));
    await waitFor(
      "the shell has quit",
      async () => exited(),
      (value) => value !== null,
      30_000,
    ).catch(() => undefined);
    const quitMs = Date.now() - asked;
    await sleep(1_000);
    const log = readFileSync(join(OUT, "shell.log"), "utf8").slice(logBefore);
    const lines = log.split("\n").filter((line) => /velm|quit/u.test(line));
    if (exited() === null) {
      throw new Error(JSON.stringify({ quit: "no quit within 30 s", probe, log: lines.slice(-12), velmd }));
    }
    const after = itemCount(await boardsOnDisk(VELMD_SOURCE, dataDir, launch.env.HOME ?? launch.userData));
    const detail = {
      exit: exited(),
      quitMs,
      pushed: lines.some((line) => /velm: the page pushed its edits/u.test(line) && /why="?stop/u.test(line)),
      stopped: lines.some((line) => /velm: stopped before exit/u.test(line) && /flush=true/u.test(line)),
      leftover: processTable().filter((row) => velmd.includes(row.pid)).length,
      runtimeFile: existsSync(runtimeFile),
      itemsBefore: before,
      itemsAfter: after,
      probe,
    };
    const ok =
      detail.exit === "code 0" &&
      detail.pushed &&
      detail.stopped &&
      detail.leftover === 0 &&
      !detail.runtimeFile &&
      velmd.length === 1 &&
      after > before;
    if (!ok) throw new Error(JSON.stringify({ ...detail, velmd, log: lines.slice(-10) }));
    return detail;
  });
}

try {
  await runShell();
} catch (error) {
  results.push({ name: "driver", ok: false, detail: text(error) });
  log(`DRIVER ERROR ${text(error)}`);
}
writeFileSync(join(OUT, "results.json"), `${JSON.stringify(results, null, 2)}\n`);
log(`done: ${results.filter((entry) => entry.ok).length}/${results.length} passed`);
process.exit(0);
