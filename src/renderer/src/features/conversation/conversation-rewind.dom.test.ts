import type { AgentMessage } from "@codebot/ui/data";
import { createRoot, createSignal, flush } from "solid-js";
import { expect, it, vi } from "vitest";
import { canRewindToMessage, createConversationRewind } from "./conversation-rewind";

const own = (id: string, extra: Partial<AgentMessage> = {}): AgentMessage => ({
  id,
  author: "you",
  body: id,
  time: "10:00",
  ...extra,
});

function setup(messages: AgentMessage[]) {
  const [shown, setShown] = createSignal<readonly AgentMessage[]>(messages);
  const [failed, setFailed] = createSignal<string | undefined>();
  let undo: { rewindId: string; messageCount: number } | null = null;
  const port = {
    readChatRewind: vi.fn(async () => ({ offer: null, undo })),
    rewindChat: vi.fn(async () => {
      undo = { rewindId: "w1", messageCount: 2 };
      return undo;
    }),
    undoChatRewind: vi.fn(async () => {
      undo = null;
    }),
  };
  const { rewind, dispose } = createRoot((end) => ({
    dispose: end,
    rewind: createConversationRewind({
      agentId: () => "a1",
      serverId: () => "local",
      supported: () => true,
      messages: shown,
      waitingIds: () => new Set(["waiting"]),
      activeTurnId: () => null,
      failedTurnId: failed,
      port: () => port,
      reload: async () => undefined,
    }),
  }));
  flush();
  return { rewind, port, setShown, setFailed, dispose, end: () => (undo = null) };
}

it("offers only own messages that were sent", () => {
  expect(canRewindToMessage(own("m1"))).toBe(true);
  expect(canRewindToMessage(own("m1", { author: "agent" }))).toBe(false);
  expect(canRewindToMessage(own("m1", { routine: { routineId: "r", runId: "x", name: "n", scheduledFor: "" } }))).toBe(
    false,
  );
  const { rewind, dispose } = setup([own("m1"), own("waiting")]);
  expect(rewind.available(own("m1"))).toBe(true);
  expect(rewind.available(own("waiting"))).toBe(false);
  dispose();
});

it("offers the undo until the next message", async () => {
  const { rewind, port, setShown, dispose, end } = setup([own("m1"), own("m2")]);
  await rewind.run(own("m2"));
  flush();
  expect(port.rewindChat).toHaveBeenCalledWith({ agentId: "a1", messageId: "m2" }, "local");
  expect(rewind.undo()).toMatchObject({ rewindId: "w1", messageCount: 2 });
  end();
  setShown([own("m1"), own("m3")]);
  flush();
  await vi.waitFor(() => expect(rewind.undo()).toBeNull());
  dispose();
});

it("undoes the open rewind", async () => {
  const { rewind, port, dispose } = setup([own("m1"), own("m2")]);
  await rewind.run(own("m2"));
  flush();
  await rewind.runUndo();
  flush();
  expect(port.undoChatRewind).toHaveBeenCalledWith({ agentId: "a1", rewindId: "w1" }, "local");
  expect(rewind.undo()).toBeNull();
  dispose();
});

it("names the message of a failed turn", () => {
  const { rewind, setFailed, dispose } = setup([own("m1"), own("m2")]);
  expect(rewind.failedMessage()).toBeNull();
  setFailed("t1");
  flush();
  expect(rewind.failedMessage()?.id).toBe("m2");
  dispose();
});
