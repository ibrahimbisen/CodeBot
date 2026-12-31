import { type CodeBotDesktopApi, LOCAL_SERVER_ID, type TerminalData, type TerminalExit } from "@codebot/contracts/ipc";
import { FitAddon } from "@xterm/addon-fit";
import { type ITheme, Terminal } from "@xterm/xterm";
import { createStore } from "solid-js";
import { matchesShortcut, shortcutEnvironment } from "../../keyboard-shortcut-preference";
import { onRemoteTerminalLink, remoteTerminalPort } from "./remote-terminal-port";
import { clipboardKey, connectClipboard } from "./terminal-clipboard";

export const MAX_SPLIT_PANES = 4;
const SCROLLBACK_LINES = 10_000;
const SHOWN_STEP = 64 * 1024;
const DIM = "\u001b[2m";
const RESET = "\u001b[0m";

type TerminalPort = CodeBotDesktopApi["terminal"];

type TerminalPaneStatus = "starting" | "running" | "exited" | "failed";

interface TerminalPaneState {
  key: string;
  number: number;
  shell: string;
  status: TerminalPaneStatus;
  lost: boolean;
}

export interface TerminalTabState {
  key: string;
  panes: string[];
}

interface TerminalScopeState {
  open: boolean;
  tabs: TerminalTabState[];
  activeTab: string | null;
  activePane: string | null;
}

interface PaneRuntime {
  scope: string;
  cwd: string | null;
  sessionId: string | null;
  input: string | null;
  shown: number;
  term: Terminal;
  fit: FitAddon;
  host: HTMLDivElement;
  opened: boolean;
  disposers: (() => void)[];
}

interface TerminalTexts {
  exited: (code: number | null) => string;
  failed: (reason: string) => string;
}

const [scopes, setScopes] = createStore<Record<string, TerminalScopeState>>({});
const [panes, setPanes] = createStore<Record<string, TerminalPaneState>>({});
const runtimes = new Map<string, PaneRuntime>();
const paneOfSession = new Map<string, string>();
const earlyOutput = new Map<string, string[]>();
const earlyExits = new Map<string, TerminalExit>();
const killedSessions = new Set<string>();
let numbers = 0;
const connected = new WeakSet<TerminalPort>();
let texts: TerminalTexts = { exited: (code) => `[${code ?? "?"}]`, failed: (reason) => reason };

export function projectScopeKey(serverId: string, projectId: string): string {
  return `${serverId}\u0000project\u0000${projectId}`;
}

export function terminalPort(): TerminalPort | null {
  return typeof window !== "undefined" && window.codebot?.terminal ? window.codebot.terminal : null;
}

export function serverOfScope(scope: string): string {
  return scope.split("\u0000", 1)[0] ?? LOCAL_SERVER_ID;
}

function scopePort(scope: string): TerminalPort | null {
  const serverId = serverOfScope(scope);
  return serverId === LOCAL_SERVER_ID ? terminalPort() : remoteTerminalPort(serverId);
}

export function terminalScope(scope: string): TerminalScopeState | undefined {
  return scopes[scope];
}

export function terminalPane(key: string): TerminalPaneState | undefined {
  return panes[key];
}

export function setTerminalTexts(next: TerminalTexts): void {
  texts = next;
}

function connect(scope: string): TerminalPort | null {
  const port = scopePort(scope);
  if (!port || connected.has(port)) return port;
  connected.add(port);
  port.onData(receive);
  port.onExit(finish);
  void port.reset().catch(() => undefined);
  return port;
}

onRemoteTerminalLink(({ id, lost }) => {
  const key = paneOfSession.get(id);
  if (!key) return;
  setPanes((state) => {
    const pane = state[key];
    if (pane) pane.lost = lost;
  });
});

// A program can write faster than the terminal shows: it waits until the page says how much is on the screen.
function show(runtime: PaneRuntime, id: string, data: string): void {
  runtime.term.write(data, () => {
    runtime.shown += data.length;
    if (runtime.shown < SHOWN_STEP) return;
    const length = runtime.shown;
    runtime.shown = 0;
    void scopePort(runtime.scope)
      ?.shown({ id, length })
      .catch(() => undefined);
  });
}

function receive(event: TerminalData): void {
  const key = paneOfSession.get(event.id);
  const runtime = key ? runtimes.get(key) : undefined;
  if (runtime) {
    show(runtime, event.id, event.data);
    return;
  }
  if (killedSessions.has(event.id)) return;
  const waiting = earlyOutput.get(event.id);
  if (waiting) waiting.push(event.data);
  else earlyOutput.set(event.id, [event.data]);
}

function finish(event: TerminalExit): void {
  const key = paneOfSession.get(event.id);
  if (!key) {
    if (!killedSessions.delete(event.id)) earlyExits.set(event.id, event);
    return;
  }
  paneOfSession.delete(event.id);
  const runtime = runtimes.get(key);
  if (!runtime) return;
  runtime.sessionId = null;
  runtime.term.write(`\r\n${DIM}${texts.exited(event.code)}${RESET}\r\n`);
  setPanes((state) => {
    const pane = state[key];
    if (pane) pane.status = "exited";
  });
}

function ensureScope(scope: string): void {
  if (scopes[scope]) return;
  setScopes((state) => {
    state[scope] = { open: false, tabs: [], activeTab: null, activePane: null };
  });
}

const DARK_ANSI = {
  black: "#45454a",
  red: "#f2646c",
  green: "#4fd08a",
  yellow: "#f0c45c",
  blue: "#5aa8ff",
  magenta: "#d58cf5",
  cyan: "#4ccfd6",
  white: "#d4d4d8",
  brightBlack: "#6c6c72",
  brightRed: "#ff8b91",
  brightGreen: "#7fe2a9",
  brightYellow: "#ffd97e",
  brightBlue: "#88c0ff",
  brightMagenta: "#e5aaff",
  brightCyan: "#80e3e9",
  brightWhite: "#ffffff",
} as const satisfies ITheme;

const LIGHT_ANSI = {
  black: "#1f2328",
  red: "#cf222e",
  green: "#116329",
  yellow: "#7d4e00",
  blue: "#0969da",
  magenta: "#8250df",
  cyan: "#1b7c83",
  white: "#6e7781",
  brightBlack: "#57606a",
  brightRed: "#a40e26",
  brightGreen: "#1a7f37",
  brightYellow: "#633c01",
  brightBlue: "#218bff",
  brightMagenta: "#a475f9",
  brightCyan: "#3192aa",
  brightWhite: "#8c959f",
} as const satisfies ITheme;

function cssColor(probe: HTMLElement, value: string): string | undefined {
  probe.style.color = "";
  probe.style.color = value;
  if (probe.style.color === "") return undefined;
  return normalColor(getComputedStyle(probe).color);
}

function normalColor(color: string): string | undefined {
  const value = color.trim().toLowerCase();
  if (value.startsWith("#") || value.startsWith("rgb")) return value;
  const srgb = /^color\(srgb\s+(.+)\)$/u.exec(value);
  if (!srgb?.[1]) return undefined;
  const parts = srgb[1]
    .split(/[\s/]+/u)
    .filter((part) => part.length > 0)
    .map((part) => (part.endsWith("%") ? Number.parseFloat(part) / 100 : Number.parseFloat(part)));
  const [red, green, blue, alpha = 1] = parts;
  if (![red, green, blue, alpha].every((part) => part !== undefined && Number.isFinite(part))) return undefined;
  const channel = (part: number | undefined) => Math.round(Math.min(1, Math.max(0, part ?? 0)) * 255);
  return `rgba(${channel(red)}, ${channel(green)}, ${channel(blue)}, ${Math.round(Math.min(1, Math.max(0, alpha)) * 1000) / 1000})`;
}

function lightScheme(): boolean {
  return document.documentElement.dataset.codebotColorScheme === "light";
}

function terminalTheme(within?: HTMLElement): ITheme {
  const light = lightScheme();
  const probe = document.createElement("span");
  probe.hidden = true;
  (within?.isConnected ? within : document.body).append(probe);
  try {
    const background = cssColor(probe, "var(--terminal-bg, var(--codebot-bg-surface))");
    const foreground = cssColor(probe, "var(--codebot-text-primary)");
    const cursor = cssColor(probe, "var(--codebot-text-primary)");
    const selection = cssColor(
      probe,
      `color-mix(in srgb, var(--codebot-accent) ${light ? "22%" : "34%"}, transparent)`,
    );
    const slider = cssColor(probe, `color-mix(in srgb, var(--codebot-text-muted) 30%, transparent)`);
    const sliderHover = cssColor(probe, `color-mix(in srgb, var(--codebot-text-muted) 50%, transparent)`);
    const sliderActive = cssColor(probe, `color-mix(in srgb, var(--codebot-text-muted) 65%, transparent)`);
    return {
      ...(light ? LIGHT_ANSI : DARK_ANSI),
      ...(background ? { background, cursorAccent: background } : {}),
      ...(foreground ? { foreground } : {}),
      ...(cursor ? { cursor } : {}),
      ...(selection ? { selectionBackground: selection, selectionInactiveBackground: selection } : {}),
      ...(slider ? { scrollbarSliderBackground: slider } : {}),
      ...(sliderHover ? { scrollbarSliderHoverBackground: sliderHover } : {}),
      ...(sliderActive ? { scrollbarSliderActiveBackground: sliderActive } : {}),
    };
  } finally {
    probe.remove();
  }
}

function monoFont(): string {
  const value = getComputedStyle(document.documentElement).getPropertyValue("--codebot-font-mono").trim();
  return value === "" ? 'ui-monospace, SFMono-Regular, "SF Mono", Menlo, monospace' : value;
}

let themeObserver: MutationObserver | null = null;

function fontWeight(): "normal" | "500" {
  return lightScheme() ? "normal" : "500";
}

function applyLook(): void {
  const fontFamily = monoFont();
  const weight = fontWeight();
  for (const runtime of runtimes.values()) {
    runtime.term.options.theme = terminalTheme(runtime.host);
    if (runtime.term.options.fontFamily !== fontFamily) runtime.term.options.fontFamily = fontFamily;
    if (runtime.term.options.fontWeight !== weight) runtime.term.options.fontWeight = weight;
    resizeSession(runtime);
  }
}

function watchLook(): void {
  if (themeObserver || typeof MutationObserver === "undefined") return;
  let frame = 0;
  themeObserver = new MutationObserver(() => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(applyLook);
  });
  themeObserver.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-codebot-color-scheme", "data-codebot-palette", "style", "class"],
  });
  void document.fonts?.ready.then(() => {
    for (const runtime of runtimes.values()) resizeSession(runtime);
  });
}

function keyHandler(term: Terminal, platform: string): (event: KeyboardEvent) => boolean {
  return (event) => {
    if (event.type !== "keydown") return true;
    if (matchesShortcut(event, "toggleTerminal")) return false;
    // macOS: Cmd+C and Cmd+V are the keys of the Edit menu, which sends the copy and paste events.
    if (platform === "darwin") {
      if (event.metaKey && event.code === "KeyK") {
        event.preventDefault();
        term.clear();
        return false;
      }
      if (event.metaKey && !event.shiftKey && !event.altKey && event.key.toLowerCase() === "a") {
        event.preventDefault();
        term.selectAll();
        return false;
      }
      return true;
    }
    if (event.ctrlKey && !event.shiftKey && !event.altKey && event.code === "KeyW") return false;
    return clipboardKey(term, event, platform);
  };
}

function createRuntime(scope: string, cwd: string | null, input: string | null): PaneRuntime {
  const platform = shortcutEnvironment().platform;
  watchLook();
  const term = new Terminal({
    allowProposedApi: false,
    cursorBlink: true,
    cursorStyle: "bar",
    cursorWidth: 2,
    cursorInactiveStyle: "none",
    drawBoldTextInBrightColors: false,
    fontFamily: monoFont(),
    fontSize: 13,
    fontWeight: fontWeight(),
    fontWeightBold: "700",
    lineHeight: 1.35,
    letterSpacing: 0,
    minimumContrastRatio: 1,
    macOptionIsMeta: true,
    // Option+drag selects in a program that takes the mouse (Shift+drag on Windows and Linux).
    macOptionClickForcesSelection: true,
    scrollback: SCROLLBACK_LINES,
    theme: terminalTheme(),
  });
  const fit = new FitAddon();
  term.loadAddon(fit);
  term.attachCustomKeyEventHandler(keyHandler(term, platform));
  const host = document.createElement("div");
  host.className = "terminal-host";
  const disposers = [connectClipboard(term, host, platform)];
  return { scope, cwd, sessionId: null, input, shown: 0, term, fit, host, opened: false, disposers };
}

async function start(key: string, runtime: PaneRuntime): Promise<void> {
  const port = connect(runtime.scope);
  if (!port) return;
  try {
    const session = await port.open({ cwd: runtime.cwd, cols: runtime.term.cols, rows: runtime.term.rows });
    if (!runtimes.has(key)) {
      void port.kill({ id: session.id }).catch(() => undefined);
      return;
    }
    runtime.sessionId = session.id;
    paneOfSession.set(session.id, key);
    for (const chunk of earlyOutput.get(session.id) ?? []) show(runtime, session.id, chunk);
    earlyOutput.delete(session.id);
    const exited = earlyExits.get(session.id);
    earlyExits.delete(session.id);
    const input = runtime.term.onData((data) => {
      if (runtime.sessionId) void port.write({ id: runtime.sessionId, data }).catch(() => undefined);
    });
    runtime.disposers.push(() => input.dispose());
    const firstInput = runtime.input;
    runtime.input = null;
    if (firstInput) void port.write({ id: session.id, data: firstInput }).catch(() => undefined);
    setPanes((state) => {
      const pane = state[key];
      if (pane && pane.status === "starting") {
        pane.status = "running";
        pane.shell = session.shell;
      }
    });
    if (exited) finish(exited);
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    runtime.term.write(`${DIM}${texts.failed(reason)}${RESET}\r\n`);
    setPanes((state) => {
      const pane = state[key];
      if (pane) pane.status = "failed";
    });
  }
}

function newPane(scope: string, cwd: string | null, input: string | null = null): string {
  numbers += 1;
  const key = `pane-${crypto.randomUUID()}`;
  runtimes.set(key, createRuntime(scope, cwd, input));
  setPanes((state) => {
    state[key] = { key, number: numbers, shell: "", status: "starting", lost: false };
  });
  return key;
}

export function openTerminalTab(scope: string, cwd: string | null, input: string | null = null): void {
  ensureScope(scope);
  const pane = newPane(scope, cwd, input);
  const tab = `tab-${crypto.randomUUID()}`;
  setScopes((state) => {
    const entry = state[scope];
    if (!entry) return;
    entry.tabs.push({ key: tab, panes: [pane] });
    entry.activeTab = tab;
    entry.activePane = pane;
    entry.open = true;
  });
}

export function splitTerminal(scope: string, cwd: string | null): void {
  const entry = scopes[scope];
  const tab = entry?.tabs.find((candidate) => candidate.key === entry.activeTab);
  if (!entry || !tab) {
    openTerminalTab(scope, cwd);
    return;
  }
  if (tab.panes.length >= MAX_SPLIT_PANES) return;
  const pane = newPane(scope, cwd);
  setScopes((state) => {
    const target = state[scope]?.tabs.find((candidate) => candidate.key === tab.key);
    if (!target) return;
    const at = target.panes.indexOf(entry.activePane ?? "");
    target.panes.splice(at < 0 ? target.panes.length : at + 1, 0, pane);
    const current = state[scope];
    if (current) current.activePane = pane;
  });
}

export function toggleTerminalPanel(scope: string, cwd: string | null): void {
  const entry = scopes[scope];
  if (!entry || entry.tabs.length === 0) {
    openTerminalTab(scope, cwd);
    return;
  }
  setScopes((state) => {
    const current = state[scope];
    if (current) current.open = !current.open;
  });
}

export function hideTerminalPanel(scope: string): void {
  setScopes((state) => {
    const current = state[scope];
    if (current) current.open = false;
  });
}

export function activateTerminalTab(scope: string, tab: string): void {
  setScopes((state) => {
    const current = state[scope];
    const target = current?.tabs.find((candidate) => candidate.key === tab);
    if (!current || !target) return;
    current.activeTab = tab;
    current.activePane = target.panes[0] ?? null;
  });
}

export function activateTerminalPane(scope: string, pane: string): void {
  setScopes((state) => {
    const current = state[scope];
    if (current && current.activePane !== pane) current.activePane = pane;
  });
}

function disposePane(key: string): void {
  const runtime = runtimes.get(key);
  runtimes.delete(key);
  if (runtime) {
    const port = scopePort(runtime.scope);
    if (runtime.sessionId) {
      paneOfSession.delete(runtime.sessionId);
      killedSessions.add(runtime.sessionId);
      if (port) void port.kill({ id: runtime.sessionId }).catch(() => undefined);
    }
    for (const dispose of runtime.disposers) dispose();
    runtime.term.dispose();
    runtime.host.remove();
  }
  setPanes((state) => {
    delete state[key];
  });
}

export function closeTerminalPane(scope: string, pane: string): void {
  disposePane(pane);
  setScopes((state) => {
    const current = state[scope];
    if (!current) return;
    for (const tab of current.tabs) tab.panes = tab.panes.filter((key) => key !== pane);
    const emptied = current.tabs.findIndex((tab) => tab.panes.length === 0);
    if (emptied >= 0) current.tabs.splice(emptied, 1);
    const activeTab =
      current.tabs.find((tab) => tab.key === current.activeTab) ?? current.tabs[Math.max(0, emptied - 1)];
    current.activeTab = activeTab?.key ?? null;
    if (!activeTab?.panes.includes(current.activePane ?? "")) current.activePane = activeTab?.panes[0] ?? null;
    if (current.tabs.length === 0) current.open = false;
  });
}

export function closeTerminalTab(scope: string, tab: string): void {
  const target = scopes[scope]?.tabs.find((candidate) => candidate.key === tab);
  for (const pane of [...(target?.panes ?? [])]) closeTerminalPane(scope, pane);
}

export function closeTerminalScope(scope: string): void {
  for (const tab of [...(scopes[scope]?.tabs ?? [])]) closeTerminalTab(scope, tab.key);
  setScopes((state) => {
    delete state[scope];
  });
}

export function terminalScopesOfServer(serverId: string): string[] {
  return Object.keys(scopes).filter((scope) => scope.startsWith(`${serverId}\u0000`));
}

export function clearTerminalPane(pane: string): void {
  runtimes.get(pane)?.term.clear();
}

export function focusTerminalPane(pane: string): void {
  runtimes.get(pane)?.term.focus();
}

function resizeSession(runtime: PaneRuntime): void {
  if (!runtime.opened || runtime.host.offsetWidth === 0 || runtime.host.offsetHeight === 0) return;
  const before = { cols: runtime.term.cols, rows: runtime.term.rows };
  runtime.fit.fit();
  const { cols, rows } = runtime.term;
  if (runtime.sessionId && (cols !== before.cols || rows !== before.rows))
    void scopePort(runtime.scope)
      ?.resize({ id: runtime.sessionId, cols, rows })
      .catch(() => undefined);
}

// xterm.css fills the viewport with an opaque color under the padding of .xterm.
function clearViewportFill(host: HTMLElement): void {
  const viewport = host.querySelector<HTMLElement>(".xterm-viewport");
  if (viewport) viewport.style.backgroundColor = "transparent";
}

export function mountTerminalPane(pane: string, container: HTMLElement): () => void {
  const runtime = runtimes.get(pane);
  if (!runtime) return () => undefined;
  container.append(runtime.host);
  if (!runtime.opened) {
    runtime.term.open(runtime.host);
    runtime.opened = true;
    clearViewportFill(runtime.host);
    runtime.term.options.theme = terminalTheme(runtime.host);
    resizeSession(runtime);
    void start(pane, runtime);
  } else {
    runtime.term.options.theme = terminalTheme(runtime.host);
    resizeSession(runtime);
    runtime.term.refresh(0, runtime.term.rows - 1);
  }
  let frame = 0;
  const observer = new ResizeObserver(() => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => resizeSession(runtime));
  });
  observer.observe(container);
  return () => {
    cancelAnimationFrame(frame);
    observer.disconnect();
    if (runtime.host.parentElement === container) runtime.host.remove();
  };
}
