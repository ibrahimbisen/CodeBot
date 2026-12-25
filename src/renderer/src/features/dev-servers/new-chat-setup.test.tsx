import type { ProjectScripts } from "@codebot/contracts/ipc";
import { cleanup, render, waitFor } from "@solidjs/testing-library";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { runSetupScriptsOfNewChats } from "../terminal/terminal-scope";
import { saveProjectScripts } from "./dev-servers-store";
import { newChatStarted } from "./new-chats";

const agents = [
  { id: "builder", workspacePath: "/agents/builder" },
  { id: "writer", workspacePath: "/agents/writer" },
];
const shop = {
  id: "shop",
  archivedAt: null,
  agentIds: ["builder"],
  mainFolder: "/shop",
  additionalFolders: [],
  agentWorkspaces: {},
};

vi.mock("../agents/agents-context", () => ({ useAgents: () => ({ agentList: () => agents }) }));
vi.mock("../projects/projects-context", () => ({ useProjects: () => ({ state: { projects: [shop] } }) }));

const start = vi.fn(async (_launch: { command: string; cwd: string }) => ({}));
const files: Record<string, ProjectScripts> = {};

function Host() {
  runSetupScriptsOfNewChats();
  return null;
}

function setup(command: string): ProjectScripts {
  const script = { id: "setup", name: "Setup", command, runAs: "server" } as const;
  return { scripts: [script], setupScriptId: "setup", runSetupOnNewChat: true };
}

beforeEach(() => {
  window.localStorage.clear();
  start.mockClear();
  Object.assign(window, {
    codebot: {
      terminal: { onData: () => () => {}, onExit: () => () => {} },
      projectScripts: {
        get: async ({ folder }: { folder: string }) => files[folder],
        save: async ({ folder, scripts }: { folder: string; scripts: ProjectScripts }) => {
          files[folder] = scripts;
          return scripts;
        },
      },
      devServers: { start, list: async () => [], onChanged: () => () => {}, onOutput: () => () => {} },
    },
  });
});

afterEach(cleanup);

describe("a new chat", () => {
  it("starts the setup script in the folder of the project, or in the folder of an agent without a project", async () => {
    await saveProjectScripts("local\u0000project\u0000shop", "/shop", setup("make shop"));
    await saveProjectScripts("local\u0000agent\u0000writer", "/agents/writer", setup("make texts"));
    render(() => <Host />);
    newChatStarted({ serverId: "local", agentId: "builder" });
    newChatStarted({ serverId: "local", agentId: "writer" });
    await waitFor(() => expect(start).toHaveBeenCalledTimes(2));
    expect(start.mock.calls.map(([launch]) => [launch.cwd, launch.command])).toEqual([
      ["/shop", "make shop"],
      ["/agents/writer", "make texts"],
    ]);
  });

  it("starts nothing for an agent of another computer", async () => {
    await saveProjectScripts("local\u0000project\u0000shop", "/shop", setup("make shop"));
    await saveProjectScripts("local\u0000agent\u0000writer", "/agents/writer", setup("make texts"));
    render(() => <Host />);
    newChatStarted({ serverId: "home", agentId: "builder" });
    newChatStarted({ serverId: "local", agentId: "writer" });
    await waitFor(() => expect(start).toHaveBeenCalled());
    expect(start.mock.calls.map(([launch]) => launch.command)).toEqual(["make texts"]);
  });
});
