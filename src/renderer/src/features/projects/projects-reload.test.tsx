import type { ProjectSummary, ProjectsChangedEvent } from "@codebot/contracts/ipc";
import { render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ProjectsProvider, useProjects } from "./projects-context";

const SERVER_ID = "mac-mini";

interface LoadRequest {
  serverId: string;
  nonce: number;
}

interface FakeHost {
  projects: ProjectSummary[];
  lists: number;
  changed?: (event: ProjectsChangedEvent) => void;
  sharing?: (event: { serverId: string; projectId: string }) => void;
  loadRequest?: () => LoadRequest | null;
}

const host = vi.hoisted<FakeHost>(() => ({ projects: [], lists: 0 }));

vi.mock("../servers/servers-context", () => ({
  useServers: () => ({ activeServerId: () => "mac-mini", serverLoadRequest: () => host.loadRequest?.() ?? null }),
}));
vi.mock("../agents/agents-context", () => ({ useAgents: () => ({}) }));
vi.mock("../agents/agent-actions", () => ({ useAgentActions: () => ({}) }));
vi.mock("../agent-tasks/agent-tasks-context", () => ({ useAgentTasks: () => ({}) }));
vi.mock("../sidebar/sidebar-context", () => ({ useSidebar: () => ({}) }));
vi.mock("../../turns", () => ({ useTurns: () => ({}) }));
vi.mock("./projects-port", () => ({
  projectChatKey: () => "",
  createProjectsPort: () => ({
    list: async () => {
      host.lists += 1;
      return host.projects;
    },
    listActivity: async () => [],
    listChats: async () => ({ chats: [], nextCursor: null }),
    get: async () => {
      throw new Error("not used");
    },
    onChanged: (listener: (event: ProjectsChangedEvent) => void) => {
      host.changed = listener;
      return () => undefined;
    },
    onSharingChanged: (listener: (event: { serverId: string; projectId: string }) => void) => {
      host.sharing = listener;
      return () => undefined;
    },
    onChatsChanged: () => () => undefined,
    onActivityChanged: () => () => undefined,
  }),
}));

function project(id: string, agentIds: string[]): ProjectSummary {
  return {
    id,
    name: id,
    color: null,
    mainFolder: `/work/${id}`,
    additionalFolders: [],
    accessLevel: "normal",
    defaultRuntime: null,
    replyRule: null,
    instructions: "",
    agentIds,
    ownerId: null,
    createdAt: "2026-12-16T00:00:00.000Z",
    updatedAt: "2026-12-16T00:00:00.000Z",
    archivedAt: null,
  };
}

function Groups() {
  const projects = useProjects();
  return (
    <p role="status" aria-label="Groups">
      {projects
        .visibleProjects()
        .map((entry) => `${entry.id}:${entry.agentIds.join("+")}${entry.sharing ? `(${entry.sharing.myLevel})` : ""}`)
        .join(" ")}
    </p>
  );
}

function mount() {
  const [request, setRequest] = createSignal<LoadRequest | null>({ serverId: SERVER_ID, nonce: 1 });
  host.loadRequest = request;
  render(() => (
    <ProjectsProvider>
      <Groups />
    </ProjectsProvider>
  ));
  return (next: LoadRequest) => flush(() => setRequest(next));
}

const shows = (text: string) =>
  waitFor(() => expect(screen.getByRole("status", { name: "Groups" }).textContent).toBe(text));

describe("the projects of a joined server", () => {
  beforeEach(() => {
    host.projects = [project("sibrs", ["a"])];
    host.lists = 0;
  });

  it("shows a project and its agent when the server says that they changed", async () => {
    mount();
    await shows("sibrs:a");
    const projects = [project("sibrs", ["a"]), project("city", ["b"])];
    flush(() => host.changed?.({ serverId: SERVER_ID, projectId: "city", projects }));
    await shows("sibrs:a city:b");
    expect(host.lists).toBe(1);
  });

  it("loads the projects again when the sharing of a project changed", async () => {
    mount();
    await shows("sibrs:a");
    host.projects = [project("sibrs", ["a"]), project("shared", ["c"])];
    flush(() => host.sharing?.({ serverId: "local", projectId: "p1" }));
    await shows("sibrs:a shared:c");
    expect(host.lists).toBe(2);
  });

  it("keeps the access of a project when a change comes without it, and asks for the access of a new project", async () => {
    const owned = (id: string, agentIds: string[]): ProjectSummary => ({
      ...project(id, agentIds),
      sharing: { myLevel: "owner", shared: false, chats: "all", ownerName: null },
    });
    host.projects = [owned("sibrs", ["a"])];
    mount();
    await shows("sibrs:a(owner)");
    host.projects = [owned("sibrs", ["a", "x"]), owned("city", ["b"])];
    const projects = [project("sibrs", ["a", "x"]), project("city", ["b"])];
    flush(() => host.changed?.({ serverId: SERVER_ID, projectId: "city", projects }));
    expect(screen.getByRole("status", { name: "Groups" }).textContent).toBe("sibrs:a+x(owner) city:b");
    await shows("sibrs:a+x(owner) city:b(owner)");
    expect(host.lists).toBe(2);
  });

  it("loads the projects again after a reconnect", async () => {
    const reconnect = mount();
    await shows("sibrs:a");
    expect(host.lists).toBe(1);
    host.projects = [project("sibrs", ["a"]), project("city", ["b"])];
    reconnect({ serverId: "other", nonce: 2 });
    expect(host.lists).toBe(1);
    reconnect({ serverId: SERVER_ID, nonce: 3 });
    await shows("sibrs:a city:b");
    expect(host.lists).toBe(2);
  });
});
