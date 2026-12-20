import type { ChannelMessage, ChannelPage, ChannelSummary } from "@codebot/contracts/ipc";
import { createRoot, flush } from "solid-js";
import { describe, expect, it } from "vitest";
import { createChannelsController } from "./channels-controller";
import type { ChannelsPort } from "./channels-port";

const PAGE = 3;

function message(sequence: number): ChannelMessage {
  return {
    id: `m${sequence}`,
    channelId: "chat-1",
    sequence,
    author: { kind: "member", id: "ada", name: "Ada" },
    taskId: null,
    superseded: false,
    // biome-ignore lint/nursery/noUnsafeTypeAssertion: a stub, the controller does not read the message body.
    message: { id: `m${sequence}`, role: "user", parts: [] } as unknown as ChannelMessage["message"],
  };
}

async function settle() {
  for (let index = 0; index < 5; index += 1) {
    flush();
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
}

function harness() {
  let stored = [1, 2, 3, 4, 5, 6, 7, 8, 9].map(message);
  let revision = 3;
  const channel = (): ChannelSummary => ({
    id: "chat-1",
    name: "Trip",
    title: "",
    instructions: "",
    members: [],
    leadAgentId: null,
    archived: false,
    revision,
    createdAt: "2026-01-01T00:00:00.000Z",
    unreadCount: 0,
    activeTasks: 0,
    lastMessage: null,
    people: [{ memberId: "me", since: "start" as const }],
    talk: "people" as const,
  });
  const port = {
    groupChat: undefined,
    agent: {
      listChannels: async () => [channel()],
      readChannel: async ({ beforeSequence }: { channelId: string; beforeSequence?: number }): Promise<ChannelPage> => {
        const older = stored.filter((entry) => beforeSequence === undefined || entry.sequence < beforeSequence);
        const messages = older.slice(-PAGE);
        const first = messages[0]?.sequence ?? 0;
        return {
          channel: channel(),
          messages,
          tasks: [],
          olderCursor: older.length > messages.length ? first : null,
          throughSequence: stored.at(-1)?.sequence ?? 0,
        };
      },
      channelCommand: async () => ({}),
    },
    // biome-ignore lint/nursery/noUnsafeTypeAssertion: a stub, only the members this test reads exist.
  } as unknown as ChannelsPort;
  let controller!: ReturnType<typeof createChannelsController>;
  const dispose = createRoot((disposeRoot) => {
    controller = createChannelsController({
      port: () => port,
      agents: () => [],
      scopeKey: () => "account",
      readSelection: () => null,
      writeSelection: () => {},
      supported: () => true,
      deletionSupported: () => true,
      messageDeletionSupported: () => true,
      deletesAnyMessage: () => true,
      taskCancelSupported: () => true,
      isolationSupported: () => true,
      browserSupported: () => true,
      pictureSupported: () => true,
      contextActionsSupported: () => true,
      foldersMode: () => null,
      groupChatSupported: () => true,
      selfMemberId: () => "me",
      canManagePeople: () => true,
      guestsReady: () => true,
      beforeOpen: () => {},
      canMarkRead: () => false,
    });
    return disposeRoot;
  });
  return {
    controller,
    dispose,
    remove: (sequence: number) => {
      stored = stored.filter((entry) => entry.sequence !== sequence);
      revision += 1;
    },
  };
}

describe("a message that another person deletes", () => {
  it("leaves the screen also when it is older than the newest page", async () => {
    const { controller, dispose, remove } = harness();
    await settle();
    await controller.open("chat-1");
    await settle();
    await controller.loadOlder();
    await controller.loadOlder();
    await settle();
    expect(controller.state.page?.messages.map((entry) => entry.id)).toEqual([
      "m1",
      "m2",
      "m3",
      "m4",
      "m5",
      "m6",
      "m7",
      "m8",
      "m9",
    ]);
    remove(2);
    await controller.refresh();
    await settle();
    expect(controller.state.page?.messages.map((entry) => entry.id)).toEqual([
      "m1",
      "m3",
      "m4",
      "m5",
      "m6",
      "m7",
      "m8",
      "m9",
    ]);
    dispose();
  });
});
