import type { AgentEvent, AgentTask, ConversationSnapshot } from "@codebot/contracts/ipc";
import { render, screen, waitFor } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { AgentTasksPort } from "../agent-tasks/agent-tasks-port";
import { createAgentTasks } from "../agent-tasks/agent-tasks-state";
import { AgentEventBridge } from "./agent-event-bridge";

type Tasks = ReturnType<typeof createAgentTasks>;

const AT = "2026-12-16T23:47:55.010Z";
const EMPTY_SNAPSHOT = {
  agents: [],
  activeTurns: [],
  work: [],
  latestMessages: [],
  attentionComplete: true,
  pendingPrompts: [],
  pendingApprovals: [],
  pendingBrowserTakeovers: [],
  failedTurns: [],
};

const host = vi.hoisted(() => {
  const anything = <T extends object>(known: T): T =>
    new Proxy(known, {
      get: (target, key) => Object.getOwnPropertyDescriptor(target, key)?.value ?? (() => undefined),
    });
  const state: { emit?: (event: AgentEvent) => void; tasks?: Tasks } = {};
  return { state, anything };
});

vi.mock("../channels/channels-context", () => ({ useChannels: () => host.anything({}) }));
vi.mock("../../platform", () => ({ usePlatform: () => ({}) }));
vi.mock("../servers/servers-context", () => ({
  useServers: () => host.anything({ activeServerId: () => "mac-mini" }),
}));
vi.mock("../settings/settings-context", () => ({ useSettings: () => host.anything({}) }));
vi.mock("../account/account-context", () => ({ useAuth: () => host.anything({}) }));
vi.mock("../team/team-context", () => ({ usePresence: () => host.anything({}) }));
vi.mock("../../providers", () => ({ useProviders: () => host.anything({}) }));
vi.mock("./agents-context", () => ({
  useAgents: () => host.anything({ agentList: () => [], modelOptions: () => [] }),
}));
vi.mock("../conversation/conversation-controller-context", () => ({
  useConversationController: () => host.anything({}),
}));
vi.mock("../../ui-errors", () => ({ useUiErrors: () => host.anything({}) }));
vi.mock("../agent-tasks/agent-tasks-context", () => ({ useAgentTasks: () => host.state.tasks }));
vi.mock("../conversation/conversation-context", () => ({
  useConversation: () => host.anything({ conversations: () => ({}) }),
}));
vi.mock("../../turns", () => ({
  useTurns: () =>
    host.anything({
      completedTurnByAgent: new Map(),
      queueSnapshotRequests: new Map(),
      waitSnapshotRequests: new Map(),
    }),
}));
vi.mock("../browser/browser-context", () => ({ useBrowserTabs: () => host.anything({}) }));
vi.mock("../sidebar/sidebar-context", () => ({ useSidebar: () => host.anything({}) }));
vi.mock("../../completion-sound", () => ({
  prepareCompletionSound: () => undefined,
  playCompletionSoundForAgentEvent: () => undefined,
}));
vi.mock("./agents-port", () => ({
  agentsPort: () => ({
    agent: {
      onEvent: (listener: (event: AgentEvent) => void) => {
        host.state.emit = listener;
        return () => undefined;
      },
      getRuntimeSnapshot: async () => null,
    },
  }),
}));

function message(id: string, author: "user" | "assistant", text: string) {
  return { id, turnId: "u1", author, text, createdAt: AT, status: "completed" as const };
}

function conversation(revision: number, messages: ConversationSnapshot["messages"]): ConversationSnapshot {
  return { agentId: "a1", threadId: "th1", activeTurnId: null, revision, messages };
}

function task(state: AgentTask["state"]): AgentTask {
  return {
    id: "t1",
    agentId: "a1",
    threadId: "th1",
    origin: "user",
    title: "Do",
    state,
    outcome: null,
    hold: null,
    activeTurnId: null,
    progress: null,
    error: null,
    queuedMessages: [],
    createdAt: AT,
    updatedAt: AT,
    closedAt: null,
  };
}

const server: { conversation: ConversationSnapshot; state: AgentTask["state"] } = {
  conversation: conversation(1, []),
  state: "running",
};
let tasks: Tasks;

function Thread() {
  const port: AgentTasksPort = {
    listTasks: async () => ({ agentId: "a1", limit: 2, tasks: [task(server.state)] }),
    readTask: async () => server.conversation,
    startTask: vi.fn(),
    sendToTask: vi.fn(),
    stopTask: vi.fn(),
    closeTask: vi.fn(),
    reopenTask: vi.fn(),
    renameTask: vi.fn(),
    deleteTask: vi.fn(),
    markTaskRead: vi.fn(),
  };
  const yes = () => true;
  const no = () => false;
  tasks = createAgentTasks({
    port: () => port,
    activeAgentId: () => "a1",
    queuedMessageMovable: no,
    available: yes,
    editable: yes,
    readable: no,
    branchable: no,
    filesAccepted: no,
    repliable: no,
    messageDeletable: no,
    pageable: no,
    aroundReadable: no,
    archivedPageable: no,
    reloadKey: () => "same",
  });
  host.state.tasks = tasks;
  return (
    <>
      <AgentEventBridge />
      <p role="status" aria-label="Thread">
        {tasks.snapshot("a1")?.tasks[0]?.state}:
        {tasks
          .conversation("t1")
          ?.messages.map((entry) => entry.text)
          .join("|")}
      </p>
    </>
  );
}

function send(event: AgentEvent) {
  host.state.emit?.(event);
}

async function shows(text: string) {
  await waitFor(() => expect(screen.getByRole("status", { name: "Thread" }).textContent).toBe(text));
}

describe("an open thread of a joined computer", () => {
  beforeEach(async () => {
    server.state = "running";
    server.conversation = conversation(1, [message("m1", "user", "Question")]);
    render(() => <Thread />);
    await waitFor(() => expect(host.state.emit).toBeDefined());
    flush(() => tasks.openTask("a1", "t1"));
    await shows("running:Question");
  });

  it("shows the live answer and a message from another computer", async () => {
    const delta = { type: "agent-task-conversation-delta", taskId: "t1", agentId: "a1", threadId: "th1" } as const;
    send({ ...delta, turnId: "u1", messageId: "m2", delta: "Ans", createdAt: AT, revision: 2 });
    send({ ...delta, turnId: "u1", messageId: "m2", delta: "wer", createdAt: AT, revision: 3 });
    await shows("running:Question|Answer");
    const messages = [
      message("m1", "user", "Question"),
      message("m2", "assistant", "Answer"),
      message("m3", "user", "More"),
    ];
    send({ type: "agent-task-conversation", taskId: "t1", snapshot: conversation(4, messages) });
    send({ type: "agent-tasks-changed", snapshot: { agentId: "a1", limit: 2, tasks: [task("idle")] } });
    await shows("idle:Question|Answer|More");
  });

  it("keeps the messages between an old one that still waits and the newest hundred", async () => {
    const messages = Array.from({ length: 151 }, (_, index) => message(`m${index}`, "assistant", String(index)));
    const texts = (from: number, to: number) => messages.slice(from, to).map((entry) => entry.text);
    const [waits] = messages.splice(10, 1, { ...message("m10", "assistant", "waits"), status: "completed" });
    if (!waits) return;
    send({ type: "agent-task-conversation", taskId: "t1", snapshot: conversation(2, messages.slice(0, 150)) });
    await shows(`running:${[...texts(0, 10), "waits", ...texts(11, 150)].join("|")}`);
    const sent = [{ ...waits, text: "arrived" }, ...messages.slice(50)];
    send({ type: "agent-task-conversation", taskId: "t1", snapshot: conversation(3, sent) });
    await shows(`running:${["arrived", ...texts(11, 151)].join("|")}`);
  });

  it("gets the messages that it missed when the connection comes back", async () => {
    server.state = "idle";
    server.conversation = conversation(5, [message("m1", "user", "Question"), message("m2", "assistant", "Answer")]);
    send({ type: "runtime-snapshot", snapshot: EMPTY_SNAPSHOT });
    await shows("idle:Question|Answer");
  });
});
