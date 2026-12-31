import type { AgentTask, AgentTasksSnapshot, ConversationSnapshot } from "@codebot/contracts/ipc";
import { createRoot, flush } from "solid-js";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { AgentTasksPort } from "./agent-tasks-port";
import { createAgentTasks } from "./agent-tasks-state";

const AT = "2026-12-16T23:47:55.010Z";
const list: AgentTasksSnapshot = {
  agentId: "a1",
  limit: 2,
  tasks: [
    {
      id: "t1",
      agentId: "a1",
      threadId: "th1",
      origin: "user",
      title: "Do",
      state: "running",
      outcome: null,
      hold: null,
      activeTurnId: null,
      progress: null,
      error: null,
      queuedMessages: [],
      createdAt: AT,
      updatedAt: AT,
      closedAt: null,
    } satisfies AgentTask,
  ],
};

function conversation(revision: number, ids: string[]): ConversationSnapshot {
  return {
    agentId: "a1",
    threadId: "th1",
    activeTurnId: null,
    revision,
    messages: ids.map((id) => ({
      id,
      turnId: "u1",
      author: "assistant" as const,
      text: id,
      createdAt: AT,
      status: "completed" as const,
    })),
  };
}

function later<T>() {
  let resolve: (value: T) => void = () => undefined;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

async function pass(): Promise<void> {
  for (let turn = 0; turn < 5; turn += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    flush();
  }
}

let tasks: ReturnType<typeof createAgentTasks>;
let dispose: () => void;
let port: AgentTasksPort;

beforeEach(async () => {
  port = {
    listTasks: vi.fn(async () => list),
    readTask: vi.fn(async () => conversation(1, ["m1"])),
    startTask: vi.fn(),
    sendToTask: vi.fn(),
    stopTask: vi.fn(),
    closeTask: vi.fn(),
    reopenTask: vi.fn(),
    renameTask: vi.fn(),
    deleteTask: vi.fn(async () => undefined),
    markTaskRead: vi.fn(),
  };
  const yes = () => true;
  const no = () => false;
  dispose = createRoot((disposeRoot) => {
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
      aroundReadable: yes,
      archivedPageable: no,
      reloadKey: () => "same",
    });
    return disposeRoot;
  });
  await pass();
  tasks.openTask("a1", "t1");
  await pass();
  return () => dispose();
});

describe("threads", () => {
  it("reads an open thread again after a reconnect, also when a newer list came first", async () => {
    const read = later<AgentTasksSnapshot>();
    vi.mocked(port.listTasks).mockReturnValueOnce(read.promise);
    vi.mocked(port.readTask).mockClear();
    tasks.reload();
    tasks.applyEvent({ type: "agent-tasks-changed", snapshot: list });
    read.resolve(list);
    await pass();
    expect(port.readTask).toHaveBeenCalledWith({ agentId: "a1", taskId: "t1" });
  });

  it("does not read the threads when the list could not be read", async () => {
    vi.mocked(port.listTasks).mockRejectedValueOnce(new Error("offline"));
    vi.mocked(port.readTask).mockClear();
    tasks.reload();
    await pass();
    expect(port.readTask).not.toHaveBeenCalled();
  });

  it("goes to the latest messages also when another read of the thread came between", async () => {
    port.readTaskAround = vi.fn(async () => ({
      conversation: conversation(1, ["old"]),
      hasOlder: true,
      hasNewer: true,
    }));
    await tasks.loadMessage("a1", "t1", "old");
    await pass();
    expect(tasks.newerMessages("t1")).toEqual({ loading: false });
    const slow = later<ConversationSnapshot>();
    vi.mocked(port.readTask).mockReturnValueOnce(slow.promise);
    vi.mocked(port.readTask).mockResolvedValue(conversation(5, ["m8", "m9"]));
    void tasks.loadLatest("a1", "t1");
    await pass();
    tasks.openTask("a1", "t1");
    await pass();
    slow.resolve(conversation(4, ["m8"]));
    await pass();
    expect(tasks.newerMessages("t1")).toBeUndefined();
    expect(tasks.conversation("t1")?.messages.map((entry) => entry.id)).toEqual(["m8", "m9"]);
  });

  it("says that a thread is deleted when the server changed during the delete", async () => {
    const deleted = later<undefined>();
    vi.mocked(port.deleteTask).mockReturnValueOnce(deleted.promise);
    const result = tasks.deleteTask("a1", "t1", "studio");
    dispose();
    deleted.resolve(undefined);
    expect(await result).toBe(true);
  });
});
