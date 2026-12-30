import { createRoot, flush } from "solid-js";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { SendMessageResult } from "../conversation-types";
import { createPendingSendStore, type PendingSend } from "./pending-send-store";

const target = { agentId: "trip", serverId: "host-1" };
const LOST: SendMessageResult = { error: "The connection to the server was lost.", interrupted: true };

let store: ReturnType<typeof createPendingSendStore>;
let received: PendingSend[];
let answers: SendMessageResult[];

function send(text: string, input: { retrySafe?: boolean; channel?: boolean } = {}): void {
  store.add(
    target,
    { draft: { text, attachments: [], replyToMessageId: null }, text, retrySafe: true, ...input },
    async (pending) => {
      received.push(pending);
      return answers.shift() ?? { messageId: `host-${pending.clientMessageId}` };
    },
  );
}

async function pass(milliseconds = 0): Promise<void> {
  await vi.advanceTimersByTimeAsync(milliseconds);
  flush();
}

const states = () => store.list(target).map((item) => item.state);

describe("a message that a lost connection cut off", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    received = [];
    answers = [LOST];
    const dispose = createRoot((disposeRoot) => {
      store = createPendingSendStore();
      return disposeRoot;
    });
    store.connected("host-1", 1);
    return () => {
      dispose();
      vi.useRealTimers();
    };
  });

  it("goes out one more time with the same ID when the connection is back", async () => {
    send("book the hotel");
    send("and the train");
    await pass();
    expect(received).toHaveLength(1);
    expect(states()).toEqual(["waiting", "waiting"]);
    store.connected("host-1", 1);
    store.connected("host-2", 5);
    await pass();
    expect(received).toHaveLength(1);
    store.connected("host-1", 2);
    await pass();
    expect(received.map((item) => item.text)).toEqual(["book the hotel", "book the hotel", "and the train"]);
    expect(received[1]?.clientMessageId).toBe(received[0]?.clientMessageId);
    expect(states()).toEqual(["sent", "sent"]);
    store.connected("host-1", 3);
    await pass(120_000);
    expect(received).toHaveLength(3);
  });

  it("goes out at once when the connection came back before the error", async () => {
    let fail: (result: SendMessageResult) => void = () => undefined;
    answers = [];
    store.add(
      target,
      { draft: { text: "hi", attachments: [], replyToMessageId: null }, text: "hi", retrySafe: true },
      (pending) => {
        received.push(pending);
        if (received.length > 1) return Promise.resolve({ messageId: "m" });
        return new Promise((resolve) => {
          fail = resolve;
        });
      },
    );
    await pass();
    store.connected("host-1", 2);
    fail(LOST);
    await pass();
    expect(received).toHaveLength(2);
    expect(states()).toEqual(["sent"]);
  });

  it("waits for the person after a second loss", async () => {
    answers = [LOST, LOST];
    send("book the hotel");
    await pass();
    store.connected("host-1", 2);
    await pass();
    expect(states()).toEqual(["failed"]);
    store.connected("host-1", 3);
    await pass();
    expect(received).toHaveLength(2);
  });

  it("shows as not sent when the connection does not come back in 60 s", async () => {
    send("book the hotel");
    await pass(59_000);
    expect(states()).toEqual(["waiting"]);
    await pass(2_000);
    expect(states()).toEqual(["failed"]);
    store.connected("host-1", 2);
    await pass();
    expect(received).toHaveLength(1);
  });

  it.each([
    ["a computer without the ID check", "hi", { retrySafe: false }],
    ["a channel", "hi", { channel: true }],
    ["the /clear command", "/clear", {}],
    ["the /compact command", "/compact", {}],
  ])("is not sent again by itself to %s", async (_name, text, input) => {
    send(text, input);
    await pass();
    expect(states()).toEqual(["failed"]);
    store.connected("host-1", 2);
    await pass();
    expect(received).toHaveLength(1);
  });

  it("is not sent again by itself after another error", async () => {
    answers = [{ error: "The agent is gone." }];
    send("hi");
    await pass();
    store.connected("host-1", 2);
    await pass();
    expect(states()).toEqual(["failed"]);
    expect(received).toHaveLength(1);
  });
});
