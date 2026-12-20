import type { ChannelMessage, ChannelPage } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import { firstSendSequence, sentChannelMessageId } from "./channel-conversation-rows";

function own(sequence: number, text: string): ChannelMessage {
  return {
    id: `m${sequence}`,
    channelId: "trip",
    sequence,
    author: { kind: "member", id: "ann", name: "Ann" },
    taskId: null,
    superseded: false,
    // biome-ignore lint/nursery/noUnsafeTypeAssertion: a stub, only the text of the message is read.
    message: { id: `m${sequence}`, text } as unknown as ChannelMessage["message"],
  };
}

function page(messages: ChannelMessage[]): ChannelPage {
  return {
    // biome-ignore lint/nursery/noUnsafeTypeAssertion: a stub, the channel is not read.
    channel: { id: "trip" } as unknown as ChannelPage["channel"],
    messages,
    tasks: [],
    olderCursor: null,
    throughSequence: messages.at(-1)?.sequence ?? 0,
  };
}

describe("a send that the host took but did not confirm", () => {
  it("is found by the next try of the same message, so that it is not shown as not sent", () => {
    const known = new Map<string, number>();
    const isAnn = (id: string) => id === "ann";
    const first = firstSendSequence(known, "send-1", 4);
    const arrived = page([own(4, "before"), own(5, "hello")]);
    const again = firstSendSequence(known, "send-1", arrived.throughSequence);
    expect(first).toBe(4);
    expect(again).toBe(4);
    expect(sentChannelMessageId(arrived, again, "hello", isAnn)).toBe("m5");
    expect(sentChannelMessageId(arrived, arrived.throughSequence, "hello", isAnn)).toBeNull();
    expect(firstSendSequence(known, undefined, 9)).toBe(9);
  });
});
