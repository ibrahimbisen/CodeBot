import { readFileSync } from "node:fs";
import { join } from "node:path";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import type { TeamProtocolV2Json } from "@codebot/contracts/team-protocol";
import { ReceivedConversations } from "@codebot/contracts/team-protocol/conversation-changes-v1";
import { expect, it } from "vitest";

function message(id: string): TeamProtocolV2Json {
  return { id, text: `Answer ${id}` };
}

function conversation(revision: number, messages: TeamProtocolV2Json[]): TeamProtocolV2Json {
  return { type: "conversation", snapshot: { botId: "a1", threadId: "t1", revision, messages } };
}

function changes(
  base: string | null,
  state: string,
  event: TeamProtocolV2Json,
  messages: TeamProtocolV2Json[],
  forget?: string[],
): TeamProtocolV2Json {
  return { type: "conversation-changes", base, state, event, messages, ...(forget ? { forget } : {}) };
}

it("puts the whole chat together from the changes", () => {
  const received = new ReceivedConversations();
  const first = [message("1"), message("2"), message("3")];
  expect(received.read(changes(null, "s1", conversation(1, []), first))).toEqual({
    status: "event",
    payload: conversation(1, first),
  });
  expect(received.read(changes("s1", "s2", conversation(2, []), [[1, 2], message("4")]))).toEqual({
    status: "event",
    payload: conversation(2, [message("2"), message("3"), message("4")]),
  });
  expect(received.read(changes("s2", "s3", conversation(3, []), [[0, 3]]))).toEqual({
    status: "event",
    payload: conversation(3, [message("2"), message("3"), message("4")]),
  });
});

it("puts the agent list together from the changes", () => {
  const received = new ReceivedConversations();
  const list = (agents: TeamProtocolV2Json[]): TeamProtocolV2Json => ({ type: "bots-changed", bots: agents });
  received.read(changes(null, "s1", list([]), [message("1"), message("2")]));
  expect(received.read(changes("s1", "s2", list([]), [[0, 1], message("new")]))).toEqual({
    status: "event",
    payload: list([message("1"), message("new")]),
  });
});

it("a change of a list that a screen made does not reach the next state", () => {
  const received = new ReceivedConversations();
  const first = received.read(changes(null, "s1", conversation(1, []), [message("1")]));
  if (first.status !== "event" || !isDynamicRecord(first.payload) || !isDynamicRecord(first.payload.snapshot))
    throw new Error("The first state was not read.");
  const { messages } = first.payload.snapshot;
  if (!Array.isArray(messages)) throw new Error("The messages are missing.");
  messages.push(message("local"));
  expect(received.read(changes("s1", "s2", conversation(2, []), [[0, 1]]))).toEqual({
    status: "event",
    payload: conversation(2, [message("1")]),
  });
});

it("says when a state is missing, so that the client loads the chat again", () => {
  const received = new ReceivedConversations();
  received.read(changes(null, "s1", conversation(1, []), [message("1")]));
  expect(received.read(changes("s2", "s3", conversation(3, []), [[0, 1]]))).toEqual({ status: "lost" });
  expect(received.read(changes("s1", "s4", conversation(4, []), [[0, 2]]))).toEqual({ status: "lost" });
  received.read(changes(null, "s5", conversation(5, []), [message("1")]));
  received.clear();
  expect(received.read(changes("s5", "s6", conversation(6, []), [[0, 1]]))).toEqual({ status: "lost" });
});

it("forgets the states that the host forgot and leaves other events alone", () => {
  const received = new ReceivedConversations();
  received.read(changes(null, "s1", conversation(1, []), [message("1")]));
  received.read(changes(null, "s2", conversation(1, []), [message("1")], ["s1"]));
  expect(received.read(changes("s1", "s3", conversation(2, []), [[0, 1]]))).toEqual({ status: "lost" });
  expect(received.read({ type: "turn-completed", agentId: "a1" })).toEqual({ status: "other" });
});

it("reads the changes that the host sends", () => {
  const received = new ReceivedConversations();
  const example = JSON.parse(
    readFileSync(join(process.cwd(), "crates/team/tests/fixtures/conversation-changes.json"), "utf8"),
  );
  if (!Array.isArray(example)) throw new Error("The example is not a list.");
  expect(example.length).toBeGreaterThan(5);
  for (const step of example) {
    expect(received.read(step.changes)).toEqual({ status: "event", payload: step.event });
  }
});
