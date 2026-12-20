import type { ProjectDetail, ProjectSummary, ProjectSummarySharing } from "@codebot/contracts/ipc";
import { render } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { createEndedChat } from "./project-ended-chat";
import { publishProjectScope } from "./project-scope";

interface Probe {
  agentId?: () => string;
  agents?: () => string[];
  settled?: () => boolean;
  thread?: () => string;
  tasks?: () => string[];
}

const state = vi.hoisted((): Probe => ({}));

vi.mock("../agents/agents-context", () => ({
  useAgents: () => ({
    activeAgentId: () => state.agentId?.() ?? "",
    agentList: () => (state.agents?.() ?? []).map((id) => ({ id })),
    agentListSettled: () => state.settled?.() ?? true,
  }),
}));
vi.mock("../agent-threads/agent-threads-context", () => ({
  useAgentThreads: () => ({ activeId: () => state.thread?.() ?? "main" }),
}));
vi.mock("../agent-tasks/agent-tasks-context", () => ({
  useAgentTasks: () => ({
    snapshot: () => ({ tasks: (state.tasks?.() ?? []).map((id) => ({ id })) }),
  }),
}));

const summary = (sharing: ProjectSummarySharing): ProjectSummary => ({
  id: "p1",
  name: "Docs site",
  color: null,
  mainFolder: "/work",
  additionalFolders: [],
  accessLevel: "normal",
  defaultRuntime: null,
  replyRule: null,
  instructions: "",
  agentIds: ["a1"],
  sharing,
  ownerId: null,
  createdAt: "",
  updatedAt: "",
  archivedAt: null,
});

function mount() {
  const [agentId, setAgentId] = createSignal("a1");
  const [agents, setAgents] = createSignal(["a1"]);
  const [thread, setThread] = createSignal("main");
  const [tasks, setTasks] = createSignal(["t1"]);
  const [mainShared, setMainShared] = createSignal(true);
  const [settled, setSettled] = createSignal(true);
  state.agentId = agentId;
  state.agents = agents;
  state.thread = thread;
  state.tasks = tasks;
  state.settled = settled;
  const sharing: ProjectSummarySharing = { myLevel: "chat", shared: true, chats: "picked", ownerName: "Anna" };
  const project = summary(sharing);
  const stop = publishProjectScope({
    serverId: "s",
    projects: () => [project],
    detail: (): ProjectDetail => ({
      project,
      folders: [],
      agents: [
        {
          id: "a1",
          projectId: "p1",
          name: "Ada",
          role: "Developer",
          instructions: "",
          runtime: { provider: "claude", model: "claude-sonnet-4-5", reasoningEffort: "medium" },
          avatarSeed: "a1",
          avatarHue: null,
          avatarColor: null,
          chatCount: 1,
          mainChatShared: mainShared(),
        },
      ],
    }),
  });
  let result: ReturnType<typeof createEndedChat> | undefined;
  function Probe() {
    result = createEndedChat();
    return null;
  }
  render(() => <Probe />);
  flush();
  const ended = () => result?.ended() ?? null;
  return {
    ended,
    close: () => result?.close(),
    setAgents,
    setAgentId,
    setThread,
    setTasks,
    setMainShared,
    setSettled,
    stop,
  };
}

describe("a chat that the owner takes away while it is open", () => {
  it("stays quiet while nothing changes", () => {
    const view = mount();
    expect(view.ended()).toBeNull();
    view.stop();
  });

  it("ends when the agent leaves the list of a member who had it open", () => {
    const view = mount();
    view.setAgents([]);
    flush();
    expect(view.ended()).toMatchObject({ agentId: "a1", owner: "Anna", project: "Docs site", reason: "gone" });
    view.setAgents(["a1"]);
    flush();
    expect(view.ended()).toBeNull();
    view.stop();
  });

  it("does not end while the agent list is still loading", () => {
    const view = mount();
    view.setSettled(false);
    view.setAgents([]);
    flush();
    expect(view.ended()).toBeNull();
    view.stop();
  });

  it("ends when the open thread disappears from the list of the member", () => {
    const view = mount();
    view.setThread("t1");
    flush();
    expect(view.ended()).toBeNull();
    view.setTasks([]);
    view.setThread("main");
    flush();
    expect(view.ended()).toMatchObject({ reason: "thread" });
    view.close();
    flush();
    expect(view.ended()).toBeNull();
    view.stop();
  });

  it("does not end when the member only closes a thread tab", () => {
    const view = mount();
    view.setThread("t1");
    flush();
    view.setThread("main");
    flush();
    expect(view.ended()).toBeNull();
    view.stop();
  });

  it("ends when the main chat that was open is closed", () => {
    const view = mount();
    view.setMainShared(false);
    flush();
    expect(view.ended()).toMatchObject({ reason: "main", owner: "Anna" });
    view.stop();
  });

  it("drops the notice when the member opens another agent", () => {
    const view = mount();
    view.setAgents([]);
    flush();
    expect(view.ended()).not.toBeNull();
    view.setAgents(["a2"]);
    view.setAgentId("a2");
    flush();
    expect(view.ended()).toBeNull();
    view.stop();
  });
});
