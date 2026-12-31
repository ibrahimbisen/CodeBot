import type { CodeBotDesktopApi, TerminalData, TerminalExit } from "@codebot/contracts/ipc";
import {
  closeLeftRemoteTerminals,
  openRemoteTerminal,
  type RemoteTerminalCalls,
  type RemoteTerminalClient,
  type RemoteTerminalEnd,
  remoteTerminalFailure,
} from "@codebot/team-client/remote-terminal";
import { errorReference } from "@codebot/user-errors/reference";
import { remoteToolsPort } from "../servers/remote-tools-access";

type TerminalPort = CodeBotDesktopApi["terminal"];

interface RemoteTerminalTexts {
  gap: string;
  refused: string;
  closed: string;
  forbidden: string;
}

const DIM = "\u001b[2m";
const RESET = "\u001b[0m";

interface RemoteTerminalLink {
  id: string;
  lost: boolean;
}

const linkListeners = new Set<(link: RemoteTerminalLink) => void>();
const ports = new Map<string, TerminalPort>();
let texts: RemoteTerminalTexts = { gap: "", refused: "", closed: "", forbidden: "" };

export function setRemoteTerminalTexts(next: RemoteTerminalTexts): void {
  texts = next;
}

export function onRemoteTerminalLink(listener: (link: RemoteTerminalLink) => void): () => void {
  linkListeners.add(listener);
  return () => linkListeners.delete(listener);
}

function requestFailure(error: unknown) {
  const status = /^http\/(\d{3})(?:\/|$)/u.exec(errorReference(error) ?? "")?.[1];
  return remoteTerminalFailure(status ? Number(status) : null);
}

function remoteCalls(api: CodeBotDesktopApi["remoteTools"], serverId: string): RemoteTerminalCalls {
  return {
    open: (input) => api.openTerminal(input, serverId),
    list: () => api.listTerminals(serverId),
    read: (input) => api.readTerminal(input, serverId),
    write: (input) => api.writeTerminal(input, serverId),
    resize: (input) => api.resizeTerminal(input, serverId),
    close: (input) => api.closeTerminal(input, serverId),
  };
}

export function remoteTerminalPort(serverId: string): TerminalPort | null {
  const known = ports.get(serverId);
  if (known) return known;
  const api = remoteToolsPort();
  if (!api) return null;
  const port = createPort(remoteCalls(api, serverId));
  ports.set(serverId, port);
  return port;
}

function createPort(calls: RemoteTerminalCalls): TerminalPort {
  const clients = new Map<string, RemoteTerminalClient>();
  const dataListeners = new Set<(event: TerminalData) => void>();
  const exitListeners = new Set<(event: TerminalExit) => void>();
  let ready: Promise<void> | null = null;

  const open: TerminalPort["open"] = async (input) => {
    ready ??= closeLeftRemoteTerminals(calls).catch(() => undefined);
    await ready;
    let id = "";
    const waiting: (() => void)[] = [];
    const later = (work: () => void) => (id === "" ? waiting.push(work) : work());
    const send = (data: string) => {
      for (const listener of [...dataListeners]) listener({ id, data });
    };
    const note = (text: string) => send(`\r\n${DIM}${text}${RESET}\r\n`);
    const client = await openRemoteTerminal(
      {
        calls,
        failure: requestFailure,
        onData: (data) => later(() => send(data)),
        onGap: () => later(() => note(texts.gap)),
        onRefused: () => later(() => note(texts.refused)),
        onLost: (lost) =>
          later(() => {
            for (const listener of [...linkListeners]) listener({ id, lost });
          }),
        onEnd: (end: RemoteTerminalEnd) =>
          later(() => {
            clients.delete(id);
            if (end.reason !== "exited") note(texts[end.reason]);
            for (const listener of [...exitListeners]) listener({ id, code: end.code });
          }),
      },
      input,
    );
    id = client.terminal.id;
    clients.set(id, client);
    for (const work of waiting) work();
    return { id, shell: client.terminal.shell, cwd: client.terminal.cwd };
  };

  return {
    open,
    write: async ({ id, data }) => {
      clients.get(id)?.write(data);
    },
    shown: async ({ id, length }) => clients.get(id)?.shown(length),
    resize: async ({ id, cols, rows }) => clients.get(id)?.resize(cols, rows),
    kill: async ({ id }) => {
      const client = clients.get(id);
      clients.delete(id);
      await client?.close();
    },
    reset: async () => undefined,
    onData: (listener) => {
      dataListeners.add(listener);
      return () => dataListeners.delete(listener);
    },
    onExit: (listener) => {
      exitListeners.add(listener);
      return () => exitListeners.delete(listener);
    },
  };
}
