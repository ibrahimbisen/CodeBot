import type { ChannelMessage, ChannelPage } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import { searchChannelMessages } from "./channel-search";

const channel: ChannelPage["channel"] = {
  id: "c1",
  name: "Trip",
  title: "",
  instructions: "",
  members: [],
  leadAgentId: null,
  archived: false,
  revision: 1,
  createdAt: "2026-01-01T00:00:00.000Z",
};

function entry(sequence: number, text: string): ChannelMessage {
  return {
    id: `m${sequence}`,
    channelId: "c1",
    sequence,
    taskId: null,
    author: { kind: "member", id: "ada", name: "Ada" },
    superseded: false,
    message: { id: `m${sequence}`, author: "user", text, createdAt: "2026-01-01T00:00:00.000Z", status: "completed" },
  };
}

function host(all: ChannelMessage[], since: number, size: number) {
  const asked: (number | undefined)[] = [];
  const read = async (before: number | undefined): Promise<ChannelPage> => {
    asked.push(before);
    const readable = all.filter((item) => item.sequence >= since && (before === undefined || item.sequence < before));
    const messages = readable.slice(-size);
    const first = messages[0]?.sequence;
    return {
      channel,
      messages,
      tasks: [],
      olderCursor: first !== undefined && readable.length > messages.length ? first : null,
      throughSequence: all.length,
    };
  };
  return { read, asked };
}

const all = [
  entry(1, "the password is pineapple"),
  entry(2, "hello Ann"),
  entry(3, "pineapple on pizza"),
  entry(4, "see you"),
  entry(5, "Pineapple again"),
];

describe("searchChannelMessages", () => {
  it("finds a message on an older page, newest first", async () => {
    const { read, asked } = host(all, 0, 2);
    expect(await searchChannelMessages(read, "pineapple")).toEqual({ messageIds: ["m5", "m3", "m1"], total: 3 });
    expect(asked).toEqual([undefined, 4, 2]);
  });

  it("finds nothing from before the point where the host lets the reader start", async () => {
    const { read } = host(all, 3, 2);
    expect(await searchChannelMessages(read, "pineapple")).toEqual({ messageIds: ["m5", "m3"], total: 2 });
    expect(await searchChannelMessages(read, "password")).toEqual({ messageIds: [], total: 0 });
  });

  it("needs each word of the search, and asks nothing for an empty search", async () => {
    const { read, asked } = host(all, 0, 10);
    expect((await searchChannelMessages(read, "pizza PINEAPPLE")).messageIds).toEqual(["m3"]);
    asked.length = 0;
    expect(await searchChannelMessages(read, "  ")).toEqual({ messageIds: [], total: 0 });
    expect(asked).toEqual([]);
  });
});
