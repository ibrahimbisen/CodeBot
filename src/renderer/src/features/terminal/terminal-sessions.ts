import type { CodeBotDesktopApi, TerminalData, TerminalExit } from "@codebot/contracts/ipc";
import { FitAddon } from "@xterm/addon-fit";
import { type ITheme, Terminal } from "@xterm/xterm";
import { createStore } from "solid-js";
import { matchesShortcut, shortcutEnvironment } from "../../keyboard-shortcut-preference";

export const MAX_SPLIT_PANES = 4;
const SCROLLBACK_LINES = 10_000;
const DIM = "\u001b[2m";
const RESET = "\u001b[0m";

type TerminalPort = CodeBotDesktopApi["terminal"];

type TerminalPaneStatus = "starting" | "running" | "exited" | "failed";

interface TerminalPaneState {
  key: string;
  number: number;
  shell: string;
  status: TerminalPaneStatus;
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
let connected: TerminalPort | null = null;
let texts: TerminalTexts = { exited: (code) => `[${code ?? "?"}]`, failed: (reason) => reason };

export function projectScopeKey(serverId: string, projectId: string): string {
  return `${serverId}\u0000project\u0000${projectId}`;
}

export function terminalPort(): TerminalPort | null {
  return typeof window !== "undefined" && window.codebot?.terminal ? window.codebot.terminal : null;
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

function connect(): TerminalPort | null {
  const port = terminalPort();
  if (!port || connected === port) return port;
  connected = port;
  port.onData(receive);
  port.onExit(finish);
  void port.reset().catch(() => undefined);
  return port;
}

function receive(event: TerminalData): void {
  const key = paneOfSession.get(event.id);
  const runtime = key ? runtimes.get(key) : undefined;
  if (runtime) {
    runtime.term.write(event.data);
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

function cssColor(probe: HTMLElement, token: string): string | undefined {
  probe.style.color = `var(${token})`;
  const value = getComputedStyle(probe).color;
  return value === "" ? undefined : value;
}

function terminalTheme(): ITheme {
  const probe = document.createElement("span");
  probe.hidden = true;
  document.body.append(probe);
  try {
    const background = cssColor(probe, "--codebot-bg-canvas");
    const foreground = cssColor(probe, "--codebot-text-primary");
    const selection = cssColor(probe, "--codebot-accent-soft");
    return {
      ...(background ? { background } : {}),
      ...(foreground ? { foreground, cursor: foreground } : {}),
      ...(selection ? { selectionBackground: selection } : {}),
    };
  } finally {
    probe.remove();
  }
}

function monoFont(): string {
  const value = getComputedStyle(document.documentElement).getPropertyValue("--codebot-font-mono").trim();
  return value === "" ? "monospace" : value;
}

function copySelection(term: Terminal): void {
  if (term.hasSelection()) void navigator.clipboard.writeText(term.getSelection()).catch(() => undefined);
}

function pasteClipboard(term: Terminal): void {
  void navigator.clipboard.readText().then(
    (text) => {
      if (text) term.paste(text);
    },
    () => undefined,
  );
}

function keyHandler(term: Terminal, mac: boolean): (event: KeyboardEvent) => boolean {
  return (event) => {
    if (event.type !== "keydown") return true;
    if (matchesShortcut(event, "toggleTerminal")) return false;
    if (mac) {
      if (event.metaKey && event.code === "KeyK") {
        event.preventDefault();
        term.clear();
        return false;
      }
      return true;
    }
    const chord = event.ctrlKey && event.shiftKey && !event.altKey;
    if (chord && event.code === "KeyC") {
      event.preventDefault();
      copySelection(term);
      return false;
    }
    if (chord && event.code === "KeyV") {
      event.preventDefault();
      pasteClipboard(term);
      return false;
    }
    return true;
  };
}

function createRuntime(scope: string, cwd: string | null, input: string | null): PaneRuntime {
  const mac = shortcutEnvironment().platform === "darwin";
  const term = new Terminal({
    allowProposedApi: false,
    cursorBlink: true,
    fontFamily: monoFont(),
    fontSize: 12,
    lineHeight: 1.15,
    macOptionIsMeta: true,
    scrollback: SCROLLBACK_LINES,
    theme: terminalTheme(),
  });
  const fit = new FitAddon();
  term.loadAddon(fit);
  term.attachCustomKeyEventHandler(keyHandler(term, mac));
  const host = document.createElement("div");
  host.className = "terminal-host";
  return { scope, cwd, sessionId: null, input, term, fit, host, opened: false, disposers: [] };
}

async function start(key: string, runtime: PaneRuntime): Promise<void> {
  const port = connect();
  if (!port) return;
  try {
    const session = await port.open({ cwd: runtime.cwd, cols: runtime.term.cols, rows: runtime.term.rows });
    if (!runtimes.has(key)) {
      void port.kill({ id: session.id }).catch(() => undefined);
      return;
    }
    runtime.sessionId = session.id;
    paneOfSession.set(session.id, key);
    for (const chunk of earlyOutput.get(session.id) ?? []) runtime.term.write(chunk);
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
    state[key] = { key, number: numbers, shell: "", status: "starting" };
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
    const port = terminalPort();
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
    void terminalPort()
      ?.resize({ id: runtime.sessionId, cols, rows })
      .catch(() => undefined);
}

export function mountTerminalPane(pane: string, container: HTMLElement): () => void {
  const runtime = runtimes.get(pane);
  if (!runtime) return () => undefined;
  container.append(runtime.host);
  if (!runtime.opened) {
    runtime.term.open(runtime.host);
    runtime.opened = true;
    resizeSession(runtime);
    void start(pane, runtime);
  } else {
    runtime.term.options.theme = terminalTheme();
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
