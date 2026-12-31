import { createRoot, flush } from "solid-js";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { SendMessageResult } from "../conversation-types";
import { createPendingSendStore } from "./pending-send-store";

const target = { agentId: "trip", serverId: "host-1" };

let store: ReturnType<typeof createPendingSendStore>;
let received: string[];
let answers: Record<string, SendMessageResult>;

function send(text: string): void {
  store.add(
    target,
    { draft: { text, attachments: [], replyToMessageId: null }, text, retrySafe: true },
    async (pending, sender) => {
      received.push(pending.text);
      if (sender) return await sender(pending.text, [], null, target, pending.clientMessageId);
      return answers[pending.text] ?? { messageId: `host-${pending.text}` };
    },
  );
}

async function pass(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
  flush();
}

const shown = () => store.list(target).map((item) => [item.text, item.state, item.blocked]);
const idOf = (text: string) => store.list(target).find((item) => item.text === text)?.clientMessageId ?? "";

describe("messages after one that failed", () => {
  beforeEach(async () => {
    vi.useFakeTimers();
    received = [];
    answers = { one: { error: "The agent is busy." } };
    createRoot(() => {
      store = createPendingSendStore();
    });
    send("one");
    send("two");
    await pass();
    return () => vi.useRealTimers();
  });

  it("wait and say so", () => {
    expect(shown()).toEqual([
      ["one", "failed", false],
      ["two", "waiting", true],
    ]);
    expect(received).toEqual(["one"]);
  });

  it("go out in order after a retry", async () => {
    answers = {};
    store.retry(target, idOf("one"));
    await pass();
    expect(received).toEqual(["one", "one", "two"]);
    expect(shown().map(([, state]) => state)).toEqual(["sent", "sent"]);
  });

  it("go out when the failed one is removed", async () => {
    store.remove(target, idOf("one"));
    await pass();
    expect(received).toEqual(["one", "two"]);
    expect(shown()).toEqual([["two", "sent", false]]);
  });

  it("can be removed while they wait", async () => {
    expect(store.remove(target, idOf("two"))?.draft.text).toBe("two");
    await pass();
    expect(shown()).toEqual([["one", "failed", false]]);
  });

  it("use the chat that is open now for a retry", async () => {
    const sender = vi.fn(async () => ({ messageId: "host-1" }));
    store.retry(target, idOf("one"), sender);
    await pass();
    expect(sender).toHaveBeenCalledTimes(1);
    expect(received).toEqual(["one", "one", "two"]);
  });

  it("settle only by the ID of the drawn message", async () => {
    store.remove(target, idOf("one"));
    await pass();
    store.settle(target, new Set(["other"]));
    flush();
    expect(shown()).toHaveLength(1);
    store.settle(target, new Set([idOf("two")]));
    flush();
    expect(shown()).toHaveLength(0);
  });
});
