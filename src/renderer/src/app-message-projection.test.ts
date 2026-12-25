import { type ConversationMessage, UNREADABLE_MESSAGE_ITEM_TYPE } from "@codebot/contracts/ipc";
import { expect, test } from "vitest";
import { toAgentMessage } from "./app-message-projection";

test("a message that cannot be read shows as a line, not as a text of the agent", () => {
  const line: ConversationMessage = {
    id: "m1",
    author: "system",
    source: "system",
    text: "",
    status: "completed",
    createdAt: "2026-12-25T00:00:00.000Z",
    itemType: UNREADABLE_MESSAGE_ITEM_TYPE,
  };
  expect(toAgentMessage(line)).toMatchObject({
    id: "m1",
    kind: "action-marker",
    actionMarker: {
      kind: "unavailable",
      label: "CodeBot cannot read this message. It is still saved.",
      timestamp: line.createdAt,
    },
  });
  expect(toAgentMessage({ ...line, author: "assistant", text: "hi" })).toMatchObject({ kind: "text", body: "hi" });
});
