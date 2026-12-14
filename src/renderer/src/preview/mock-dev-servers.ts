import type {
  CodeBotDesktopApi,
  DevServer,
  DevServerOutput,
  DevServersChanged,
  ProjectScripts,
} from "@codebot/contracts/ipc";

export function createMockDevServers(): Pick<CodeBotDesktopApi, "devServers" | "projectScripts"> {
  const servers = new Map<string, DevServer>();
  const logs = new Map<string, string>();
  const scripts = new Map<string, ProjectScripts>();
  const changedListeners = new Set<(event: DevServersChanged) => void>();
  const outputListeners = new Set<(event: DevServerOutput) => void>();
  let next = 0;
  const list = (cwd?: string) => [...servers.values()].filter((server) => !cwd || server.cwd.startsWith(cwd));
  const changed = () => {
    const event = { servers: list() };
    queueMicrotask(() => {
      for (const listener of [...changedListeners]) listener(event);
    });
  };
  const output = (id: string, data: string) => {
    logs.set(id, `${logs.get(id) ?? ""}${data}`);
    queueMicrotask(() => {
      for (const listener of [...outputListeners]) listener({ id, data });
    });
  };
  const update = (id: string, patch: Partial<DevServer>): DevServer => {
    const server = servers.get(id);
    if (!server) throw new Error(`There is no dev server ${id}.`);
    const updated = { ...server, ...patch };
    servers.set(id, updated);
    changed();
    return updated;
  };
  const run = (id: string) => {
    const port = 5173 + next;
    output(id, `\n  VITE ready\n\n  ➜  Local:   http://localhost:${port}/\n`);
    return update(id, { status: "running", ports: [port], pid: 40_000 + next, exitCode: null });
  };
  return {
    devServers: {
      list: async (input) => list(input?.cwd),
      start: async (input) => {
        next += 1;
        const id = `preview-dev-${next}`;
        servers.set(id, {
          id,
          name: input.name || input.command,
          command: input.command,
          cwd: input.cwd,
          status: "starting",
          pid: null,
          ports: [],
          startedAt: Date.now(),
          exitCode: null,
          agentId: null,
          scriptId: input.scriptId ?? null,
        });
        output(id, `$ ${input.command}\n`);
        return run(id);
      },
      stop: async ({ id }) => {
        output(id, "\n[stopped]\n");
        return update(id, { status: "stopped", ports: [], pid: null });
      },
      restart: async ({ id }) => {
        output(id, "\n[restarted]\n");
        return run(id);
      },
      remove: async ({ id }) => {
        servers.delete(id);
        logs.delete(id);
        changed();
      },
      logs: async ({ id }) => ({ id, text: logs.get(id) ?? "" }),
      stopFolder: async ({ cwd }) => {
        for (const server of list(cwd)) update(server.id, { status: "stopped", ports: [], pid: null });
      },
      setPath: async ({ id, path }) => {
        const page = path.trim();
        return update(id, { path: page === "" || page === "/" ? null : page.startsWith("/") ? page : `/${page}` });
      },
      onChanged: (listener) => {
        changedListeners.add(listener);
        return () => changedListeners.delete(listener);
      },
      onOutput: (listener) => {
        outputListeners.add(listener);
        return () => outputListeners.delete(listener);
      },
    },
    projectScripts: {
      get: async ({ folder }) =>
        scripts.get(folder) ?? {
          scripts: [
            { id: "setup", name: "Setup", command: "bun install", runAs: "terminal" },
            { id: "dev", name: "Dev", command: "bun dev", runAs: "server" },
            { id: "test", name: "Test", command: "bun test", runAs: "terminal" },
          ],
          setupScriptId: "setup",
          runSetupOnNewChat: false,
        },
      save: async ({ folder, scripts: saved }) => {
        scripts.set(folder, saved);
        return saved;
      },
    },
  };
}
