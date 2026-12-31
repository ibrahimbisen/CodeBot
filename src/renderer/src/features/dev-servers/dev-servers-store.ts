import {
  type CodeBotDesktopApi,
  type DevServer,
  type DevServerOutput,
  type DevServersChanged,
  LOCAL_SERVER_ID,
  type ProjectScript,
  type ProjectScripts,
  type ServerSummary,
  type StartDevServerInput,
} from "@codebot/contracts/ipc";
import { createSignal, createStore } from "solid-js";
import { remoteToolsPort, usesRemoteDevServers } from "../servers/remote-tools-access";
import { openTerminalTab, serverOfScope } from "../terminal/terminal-sessions";
import { rememberSetupAnswer, setupAnswer } from "./setup-script-consent";

type DevServersPort = CodeBotDesktopApi["devServers"];

interface SetupQuestion {
  scope: string;
  folder: string;
  script: ProjectScript;
}

interface DevServerCalls {
  start(input: StartDevServerInput): Promise<DevServer>;
  stop(id: string): Promise<DevServer>;
  restart(id: string): Promise<DevServer>;
  remove(id: string): Promise<void>;
  logs(id: string): Promise<string>;
  setPath(id: string, path: string): Promise<DevServer>;
  scripts(folder: string): Promise<ProjectScripts>;
  saveScripts(folder: string, scripts: ProjectScripts): Promise<ProjectScripts>;
}

const LOG_LIMIT = 256 * 1024;
const OPEN_LIST_PAUSE = 2_000;
const LIST_PAUSE = 10_000;
const LOG_PAUSE = 2_000;
const EMPTY_SCRIPTS: ProjectScripts = { scripts: [], setupScriptId: null, runSetupOnNewChat: false };

const [servers, setServers] = createStore<Record<string, DevServer[]>>({});
const [logs, setLogs] = createStore<Record<string, string>>({});
const [scripts, setScripts] = createStore<Record<string, ProjectScripts>>({});
const [setupQuestion, setSetupQuestion] = createSignal<SetupQuestion | null>(null);
const watched = new Map<string, () => void>();
const loadingScripts = new Map<string, Promise<ProjectScripts>>();
let connected: DevServersPort | null = null;

/** The setup command that waits for the answer of the user. */
export { setupQuestion };

export function devServersPort(): DevServersPort | null {
  return typeof window !== "undefined" && window.codebot?.devServers ? window.codebot.devServers : null;
}

export function usesDevServers(server: ServerSummary | undefined): boolean {
  return server?.kind === "remote" ? usesRemoteDevServers(server) : devServersPort() !== null;
}

export async function openRemoteDevServer(
  serverId: string,
  id: string,
  port: number,
  agent: { id: string; threadId: string | null },
): Promise<void> {
  await remoteToolsPort()?.openDevServer(
    { id, port, agentId: agent.id, ...(agent.threadId ? { threadId: agent.threadId } : {}) },
    serverId,
  );
}

const onServer = (serverId: string, name: string) => `${serverId}\u0000${name}`;

function trimLog(text: string): string {
  return text.length > LOG_LIMIT ? text.slice(text.length - LOG_LIMIT) : text;
}

function keepServers(serverId: string, list: DevServer[]): void {
  setServers((state) => {
    state[serverId] = list;
  });
}

function keepLog(key: string, text: string): void {
  if (!watched.has(key)) return;
  setLogs((state) => {
    state[key] = trimLog(text);
  });
}

function receiveChanged(event: DevServersChanged): void {
  keepServers(LOCAL_SERVER_ID, event.servers);
}

function receiveOutput(event: DevServerOutput): void {
  const key = onServer(LOCAL_SERVER_ID, event.id);
  keepLog(key, `${logs[key] ?? ""}${event.data}`);
}

function connectLocal(): DevServersPort | null {
  const port = devServersPort();
  if (!port || connected === port) return port;
  connected = port;
  port.onChanged(receiveChanged);
  port.onOutput(receiveOutput);
  void port.list({}).then(
    (list) => keepServers(LOCAL_SERVER_ID, list),
    () => undefined,
  );
  return port;
}

function localCalls(): DevServerCalls | null {
  const port = connectLocal();
  const files = window.codebot?.projectScripts;
  if (!port || !files) return null;
  return {
    start: (input) => port.start(input),
    stop: (id) => port.stop({ id }),
    restart: (id) => port.restart({ id }),
    remove: (id) => port.remove({ id }),
    logs: async (id) => (await port.logs({ id })).text,
    setPath: (id, path) => port.setPath({ id, path }),
    scripts: (folder) => files.get({ folder }),
    saveScripts: (folder, value) => files.save({ folder, scripts: value }),
  };
}

function remoteCalls(serverId: string): DevServerCalls | null {
  const port = remoteToolsPort();
  if (!port) return null;
  const listed = async <Answer>(work: Promise<Answer>): Promise<Answer> => {
    const answer = await work;
    await readRemoteServers(serverId);
    return answer;
  };
  return {
    start: (input) => listed(port.startDevServer(input, serverId)),
    stop: (id) => listed(port.stopDevServer({ id }, serverId)),
    restart: (id) => listed(port.restartDevServer({ id }, serverId)),
    remove: (id) => listed(port.removeDevServer({ id }, serverId)),
    logs: async (id) => (await port.devServerLogs({ id }, serverId)).text,
    setPath: (id, path) => port.setDevServerPath({ id, path }, serverId),
    scripts: (folder) => port.getScripts({ folder }, serverId),
    saveScripts: (folder, value) => port.saveScripts({ folder, scripts: value }, serverId),
  };
}

function callsOf(serverId: string): DevServerCalls | null {
  return serverId === LOCAL_SERVER_ID ? localCalls() : remoteCalls(serverId);
}

async function readRemoteServers(serverId: string): Promise<void> {
  await remoteToolsPort()
    ?.listDevServers(serverId)
    .then(
      (answer) => keepServers(serverId, answer.servers),
      () => undefined,
    );
}

function repeat(work: () => Promise<void>, pause: () => number): () => void {
  let stopped = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const next = async () => {
    if (!document.hidden) await work();
    if (!stopped) timer = setTimeout(() => void next(), pause());
  };
  void next();
  return () => {
    stopped = true;
    clearTimeout(timer);
  };
}

export function followDevServers(serverId: string, open: () => boolean): () => void {
  if (serverId === LOCAL_SERVER_ID) {
    connectLocal();
    return () => undefined;
  }
  return repeat(
    () => readRemoteServers(serverId),
    () => (open() ? OPEN_LIST_PAUSE : LIST_PAUSE),
  );
}

function within(cwd: string, folder: string): boolean {
  if (cwd === folder) return true;
  const base = folder.endsWith("/") || folder.endsWith("\\") ? folder : `${folder}/`;
  return cwd.startsWith(base) || cwd.startsWith(base.replace(/\/$/u, "\\"));
}

export function devServersIn(serverId: string, folder: string | null, agentId?: string | null): DevServer[] {
  if (!folder && !agentId) return [];
  return (servers[serverId] ?? []).filter(
    (server) => (agentId != null && server.agentId === agentId) || (folder != null && within(server.cwd, folder)),
  );
}

export function isRunning(server: DevServer): boolean {
  return server.status === "starting" || server.status === "running";
}

export function devServerLog(serverId: string, id: string): string {
  return logs[onServer(serverId, id)] ?? "";
}

export async function watchDevServerLog(serverId: string, id: string): Promise<void> {
  const calls = callsOf(serverId);
  const key = onServer(serverId, id);
  if (!calls || watched.has(key)) return;
  watched.set(key, () => undefined);
  keepLog(key, await calls.logs(id));
  if (serverId === LOCAL_SERVER_ID || !watched.has(key)) return;
  const read = () =>
    calls.logs(id).then(
      (text) => keepLog(key, text),
      () => undefined,
    );
  watched.set(
    key,
    repeat(read, () => LOG_PAUSE),
  );
}

export function unwatchDevServerLog(serverId: string, id: string): void {
  const key = onServer(serverId, id);
  watched.get(key)?.();
  watched.delete(key);
  setLogs((state) => {
    delete state[key];
  });
}

export async function stopDevServer(serverId: string, id: string): Promise<void> {
  await callsOf(serverId)?.stop(id);
}

export async function restartDevServer(serverId: string, id: string): Promise<void> {
  await callsOf(serverId)?.restart(id);
}

export async function setDevServerPath(serverId: string, id: string, path: string): Promise<void> {
  const updated = await callsOf(serverId)?.setPath(id, path);
  if (!updated) return;
  keepServers(
    serverId,
    (servers[serverId] ?? []).map((server) => (server.id === id ? updated : server)),
  );
}

/** The page that the open button opens: the server's page on `port`, or the root page. */
export function devServerUrl(server: DevServer, port: number): string {
  return `http://localhost:${port}${server.path ?? ""}`;
}

export async function removeDevServer(serverId: string, id: string): Promise<void> {
  unwatchDevServerLog(serverId, id);
  await callsOf(serverId)?.remove(id);
}

export function stopDevServersIn(folder: string): void {
  void connectLocal()
    ?.stopFolder({ cwd: folder })
    .catch(() => undefined);
}

export function projectScriptsOf(serverId: string, folder: string | null): ProjectScripts {
  return (folder ? scripts[onServer(serverId, folder)] : undefined) ?? EMPTY_SCRIPTS;
}

export function loadProjectScripts(serverId: string, folder: string): Promise<ProjectScripts> {
  const calls = callsOf(serverId);
  if (!calls) return Promise.resolve(EMPTY_SCRIPTS);
  const key = onServer(serverId, folder);
  const loading = loadingScripts.get(key);
  if (loading) return loading;
  const request = calls.scripts(folder).then(
    (value) => {
      loadingScripts.delete(key);
      setScripts((state) => {
        state[key] = value;
      });
      return value;
    },
    () => {
      loadingScripts.delete(key);
      return EMPTY_SCRIPTS;
    },
  );
  loadingScripts.set(key, request);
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
  const serverId = serverOfScope(scope);
  const calls = callsOf(serverId);
  if (!calls) return value;
  const saved = await calls.saveScripts(folder, value);
  const setup = setupScriptOf(saved);
  if (setup) rememberSetupAnswer(scope, setup.command, "run");
  setScripts((state) => {
    state[onServer(serverId, folder)] = saved;
  });
  return saved;
}

export async function runProjectScript(scope: string, folder: string, script: ProjectScript): Promise<void> {
  if (script.runAs === "server") {
    await callsOf(serverOfScope(scope))?.start({
      cwd: folder,
      command: script.command,
      name: script.name,
      scriptId: script.id,
    });
    return;
  }
  openTerminalTab(scope, folder, `${script.command}\r`);
}

/** The setup script for a new chat. The file comes with the project folder, so the user allows each command first. */
export async function runSetupScript(scope: string, folder: string): Promise<void> {
  const script = setupScriptOf(await loadProjectScripts(serverOfScope(scope), folder));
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
