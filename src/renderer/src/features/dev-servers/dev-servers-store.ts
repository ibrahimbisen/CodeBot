import type {
  CodeBotDesktopApi,
  DevServer,
  DevServerOutput,
  DevServersChanged,
  ProjectScript,
  ProjectScripts,
} from "@codebot/contracts/ipc";
import { createSignal, createStore } from "solid-js";
import { openTerminalTab } from "../terminal/terminal-sessions";
import { rememberSetupAnswer, setupAnswer } from "./setup-script-consent";

type DevServersPort = CodeBotDesktopApi["devServers"];
type ProjectScriptsPort = CodeBotDesktopApi["projectScripts"];

interface SetupQuestion {
  scope: string;
  folder: string;
  script: ProjectScript;
}

const LOG_LIMIT = 256 * 1024;
const EMPTY_SCRIPTS: ProjectScripts = { scripts: [], setupScriptId: null, runSetupOnNewChat: false };

const [servers, setServers] = createSignal<DevServer[]>([]);
const [logs, setLogs] = createStore<Record<string, string>>({});
const [scripts, setScripts] = createStore<Record<string, ProjectScripts>>({});
const [setupQuestion, setSetupQuestion] = createSignal<SetupQuestion | null>(null);
const watched = new Set<string>();
const loadingScripts = new Map<string, Promise<ProjectScripts>>();
let connected: DevServersPort | null = null;

/** The setup command that waits for the answer of the user. */
export { setupQuestion };

export function devServersPort(): DevServersPort | null {
  return typeof window !== "undefined" && window.codebot?.devServers ? window.codebot.devServers : null;
}

function projectScriptsPort(): ProjectScriptsPort | null {
  return typeof window !== "undefined" && window.codebot?.projectScripts ? window.codebot.projectScripts : null;
}

function trimLog(text: string): string {
  return text.length > LOG_LIMIT ? text.slice(text.length - LOG_LIMIT) : text;
}

function receiveChanged(event: DevServersChanged): void {
  setServers(event.servers);
}

function receiveOutput(event: DevServerOutput): void {
  if (!watched.has(event.id)) return;
  setLogs((state) => {
    state[event.id] = trimLog(`${state[event.id] ?? ""}${event.data}`);
  });
}

export function connectDevServers(): DevServersPort | null {
  const port = devServersPort();
  if (!port || connected === port) return port;
  connected = port;
  port.onChanged(receiveChanged);
  port.onOutput(receiveOutput);
  void port.list({}).then(setServers, () => undefined);
  return port;
}

function within(cwd: string, folder: string): boolean {
  if (cwd === folder) return true;
  const base = folder.endsWith("/") || folder.endsWith("\\") ? folder : `${folder}/`;
  return cwd.startsWith(base) || cwd.startsWith(base.replace(/\/$/u, "\\"));
}

export function devServersIn(folder: string | null, agentId?: string | null): DevServer[] {
  if (!folder && !agentId) return [];
  return servers().filter(
    (server) => (agentId != null && server.agentId === agentId) || (folder != null && within(server.cwd, folder)),
  );
}

export function isRunning(server: DevServer): boolean {
  return server.status === "starting" || server.status === "running";
}

export function devServerLog(id: string): string {
  return logs[id] ?? "";
}

export async function watchDevServerLog(id: string): Promise<void> {
  const port = connectDevServers();
  if (!port || watched.has(id)) return;
  watched.add(id);
  const { text } = await port.logs({ id });
  setLogs((state) => {
    state[id] = trimLog(text);
  });
}

export function unwatchDevServerLog(id: string): void {
  watched.delete(id);
  setLogs((state) => {
    delete state[id];
  });
}

async function startDevServer(input: {
  cwd: string;
  command: string;
  name?: string;
  scriptId?: string;
}): Promise<DevServer | null> {
  const port = connectDevServers();
  if (!port) return null;
  return port.start(input);
}

export async function stopDevServer(id: string): Promise<void> {
  await connectDevServers()?.stop({ id });
}

export async function restartDevServer(id: string): Promise<void> {
  const port = connectDevServers();
  if (!port) return;
  await port.restart({ id });
}

export async function setDevServerPath(id: string, path: string): Promise<void> {
  const port = connectDevServers();
  if (!port?.setPath) return;
  const updated = await port.setPath({ id, path });
  setServers((list) => list.map((server) => (server.id === id ? updated : server)));
}

/** The page that the open button opens: the server's page on `port`, or the root page. */
export function devServerUrl(server: DevServer, port: number): string {
  return `http://localhost:${port}${server.path ?? ""}`;
}

export async function removeDevServer(id: string): Promise<void> {
  unwatchDevServerLog(id);
  await connectDevServers()?.remove({ id });
}

export function stopDevServersIn(folder: string): void {
  void connectDevServers()
    ?.stopFolder({ cwd: folder })
    .catch(() => undefined);
}

export function projectScriptsOf(folder: string | null): ProjectScripts {
  return (folder ? scripts[folder] : undefined) ?? EMPTY_SCRIPTS;
}

export function loadProjectScripts(folder: string): Promise<ProjectScripts> {
  const port = projectScriptsPort();
  if (!port) return Promise.resolve(EMPTY_SCRIPTS);
  const loading = loadingScripts.get(folder);
  if (loading) return loading;
  const request = port.get({ folder }).then(
    (value) => {
      loadingScripts.delete(folder);
      setScripts((state) => {
        state[folder] = value;
      });
      return value;
    },
    () => {
      loadingScripts.delete(folder);
      return EMPTY_SCRIPTS;
    },
  );
  loadingScripts.set(folder, request);
  return request;
}

function setupScriptOf(value: ProjectScripts): ProjectScript | undefined {
  return value.runSetupOnNewChat ? value.scripts.find((entry) => entry.id === value.setupScriptId) : undefined;
}

/** Saves the scripts of the dialog. The user saw the setup command there, so the save allows it to start by itself. */
export async function saveProjectScripts(
  scope: string,
  folder: string,
  value: ProjectScripts,
): Promise<ProjectScripts> {
  const port = projectScriptsPort();
  if (!port) return value;
  const saved = await port.save({ folder, scripts: value });
  const setup = setupScriptOf(saved);
  if (setup) rememberSetupAnswer(scope, setup.command, "run");
  setScripts((state) => {
    state[folder] = saved;
  });
  return saved;
}

export async function runProjectScript(scope: string, folder: string, script: ProjectScript): Promise<void> {
  if (script.runAs === "server") {
    await startDevServer({ cwd: folder, command: script.command, name: script.name, scriptId: script.id });
    return;
  }
  openTerminalTab(scope, folder, `${script.command}\r`);
}

/** The setup script for a new chat. The file comes with the project folder, so the user allows each command first. */
export async function runSetupScript(scope: string, folder: string): Promise<void> {
  const script = setupScriptOf(await loadProjectScripts(folder));
  if (!script) return;
  const answer = setupAnswer(scope, script.command);
  if (answer === "run") await runProjectScript(scope, folder, script);
  else if (answer === null) setSetupQuestion({ scope, folder, script });
}

export async function answerSetupQuestion(run: boolean): Promise<void> {
  const question = setupQuestion();
  if (!question) return;
  setSetupQuestion(null);
  rememberSetupAnswer(question.scope, question.script.command, run ? "run" : "skip");
  if (run) await runProjectScript(question.scope, question.folder, question.script);
}
