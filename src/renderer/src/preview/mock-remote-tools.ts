import { type CodeBotDesktopApi, DEFAULT_REMOTE_TOOLS_POLICY, type RemoteTerminal } from "@codebot/contracts/ipc";
import { createMockDevServers } from "./mock-dev-servers";
import { createMockTerminal } from "./mock-terminal";

const READ_PAUSE = 100;

interface MockSession {
  info: RemoteTerminal;
  output: string;
  sequence: number;
  code: number | null;
}

export function createMockRemoteTools(): Pick<CodeBotDesktopApi, "remoteTools"> {
  const terminal = createMockTerminal();
  const { devServers, projectScripts } = createMockDevServers();
  const sessions = new Map<string, MockSession>();
  const waiting = new Map<string, string>();
  let policy = DEFAULT_REMOTE_TOOLS_POLICY;
  terminal.onData(({ id, data }) => {
    const session = sessions.get(id);
    if (session) session.output += data;
    else waiting.set(id, `${waiting.get(id) ?? ""}${data}`);
  });
  terminal.onExit(({ id, code }) => {
    const session = sessions.get(id);
    if (!session) return;
    session.info.running = false;
    session.code = code;
  });
  const sessionOf = (id: string): MockSession => {
    const session = sessions.get(id);
    if (!session) throw new Error("This terminal is closed.");
    return session;
  };
  return {
    remoteTools: {
      getPolicy: async () => policy,
      setPolicy: async (next) => {
        policy = next;
        return policy;
      },
      openTerminal: async ({ cwd, cols, rows }) => {
        const opened = await terminal.open({ cwd, cols, rows });
        const info = { ...opened, startedAt: Date.now(), running: true };
        sessions.set(opened.id, { info, output: waiting.get(opened.id) ?? "", sequence: 0, code: null });
        waiting.delete(opened.id);
        return { ...info };
      },
      listTerminals: async () => ({ terminals: [...sessions.values()].map(({ info }) => ({ ...info })) }),
      readTerminal: async ({ id, after, waitMs }) => {
        const session = sessionOf(id);
        if (session.output.length <= after && session.info.running && waitMs > 0)
          await new Promise((resolve) => setTimeout(resolve, READ_PAUSE));
        return {
          data: session.output.slice(after),
          from: after,
          next: session.output.length,
          inputSequence: session.sequence,
          running: session.info.running,
          exitCode: session.code,
        };
      },
      writeTerminal: async ({ id, sequence, data }) => {
        const session = sessionOf(id);
        if (sequence > session.sequence) {
          session.sequence = sequence;
          await terminal.write({ id, data });
        }
        return { sequence: session.sequence };
      },
      resizeTerminal: async ({ id, cols, rows }) => terminal.resize({ id, cols, rows }),
      closeTerminal: async ({ id }) => {
        sessions.delete(id);
        await terminal.kill({ id });
      },
      listDevServers: async () => ({ servers: await devServers.list({}) }),
      startDevServer: async (input) => devServers.start(input),
      stopDevServer: async (input) => devServers.stop(input),
      restartDevServer: async (input) => devServers.restart(input),
      removeDevServer: async (input) => devServers.remove(input),
      devServerLogs: async (input) => devServers.logs(input),
      setDevServerPath: async (input) => devServers.setPath(input),
      openDevServer: async ({ port }) => ({ tabId: `preview-dev-server-${port}` }),
      getScripts: async (input) => projectScripts.get(input),
      saveScripts: async (input) => projectScripts.save(input),
    },
  };
}
