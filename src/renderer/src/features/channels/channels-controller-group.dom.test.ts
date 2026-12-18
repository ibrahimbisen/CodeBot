import type { ChannelPage, ChannelSummary } from "@codebot/contracts/ipc";
import { createRoot, flush } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { createChannelsController } from "./channels-controller";
import type { ChannelsPort } from "./channels-port";
import type { GroupChatApi, GroupChatEvent } from "./group-chat-port";

function summary(id: string, people: boolean): ChannelSummary {
  return {
    id,
    name: "Trip",
    title: "",
    instructions: "",
    members: [],
    leadAgentId: null,
    archived: false,
    revision: 3,
    createdAt: "2026-01-01T00:00:00.000Z",
    unreadCount: 0,
    activeTasks: 0,
    lastMessage: null,
    ...(people ? { people: [{ memberId: "me", since: "start" as const }], talk: "people" as const } : {}),
  };
}

function page(channel: ChannelSummary): ChannelPage {
  return { channel, messages: [], tasks: [], olderCursor: null, throughSequence: 0 };
}

async function settle() {
  for (let index = 0; index < 5; index += 1) {
    flush();
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
}

function harness() {
  let listed: ChannelSummary[] = [summary("chat-1", true)];
  const listeners = new Set<(event: GroupChatEvent) => void>();
  const setPeople = vi.fn(async ({ channelId, revision }: { channelId: string; revision: number }) => ({
    channelId,
    revision: revision + 1,
  }));
  const setTyping = vi.fn(async () => undefined);
  const groupChat: GroupChatApi = {
    listPeople: async () => [{ memberId: "alice", name: "Alice" }],
    setPeople,
    setTyping,
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
  const port = {
    groupChat,
    agent: {
      listChannels: async () => listed,
      readChannel: async ({ channelId }: { channelId: string }) => {
        const found = listed.find((channel) => channel.id === channelId);
        if (!found) throw new Error("gone");
        return page(found);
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
      beforeOpen: () => {},
      canMarkRead: () => false,
    });
    return disposeRoot;
  });
  return {
    controller,
    dispose,
    setPeople,
    setTyping,
    emit: (event: GroupChatEvent) => {
      for (const listener of listeners) listener(event);
    },
    remove: () => {
      listed = [];
    },
  };
}

describe("group chat in the channels controller", () => {
  it("loads the server people once the capability is on", async () => {
    const { controller, dispose } = harness();
    await settle();
    expect(controller.people()).toEqual([{ memberId: "alice", name: "Alice" }]);
    expect(controller.groupChatSupported()).toBe(true);
    dispose();
  });

  it("keeps the chat open as removed when the host drops it from the list", async () => {
    const { controller, dispose, remove } = harness();
    await settle();
    await controller.open("chat-1");
    await settle();
    expect(controller.state.page?.channel.id).toBe("chat-1");
    remove();
    await controller.refresh();
    await settle();
    expect(controller.state.removed).toEqual({ id: "chat-1", name: "Trip" });
    expect(controller.state.page).toBeNull();
    controller.close();
    flush();
    expect(controller.state.removed).toBeNull();
    dispose();
  });

  it("shows typing of others, not of the reader, and ends it", async () => {
    const { controller, dispose, emit } = harness();
    await settle();
    emit({ type: "typing", channelId: "chat-1", memberId: "alice", typing: true });
    emit({ type: "typing", channelId: "chat-1", memberId: "me", typing: true });
    flush();
    expect(controller.typingMemberIds("chat-1")).toEqual(["alice"]);
    emit({ type: "typing", channelId: "chat-1", memberId: "alice", typing: false });
    flush();
    expect(controller.typingMemberIds("chat-1")).toEqual([]);
    dispose();
  });

  it("sends the whole people list with the revision of the open chat", async () => {
    const { controller, dispose, setPeople } = harness();
    await settle();
    await controller.open("chat-1");
    await settle();
    const result = await controller.setPeople("chat-1", [{ memberId: "me", since: "start" }, { memberId: "alice" }]);
    expect(result).toEqual({ ok: true });
    expect(setPeople).toHaveBeenCalledWith({
      channelId: "chat-1",
      revision: 3,
      people: [{ memberId: "me", since: "start" }, { memberId: "alice" }],
    });
    dispose();
  });

  it("tells the host when the reader types, once, and when typing stops", async () => {
    const { controller, dispose, setTyping } = harness();
    await settle();
    controller.setTyping("chat-1", true);
    controller.setTyping("chat-1", true);
    controller.setTyping("chat-1", false);
    expect(setTyping.mock.calls).toEqual([
      [{ channelId: "chat-1", typing: true }],
      [{ channelId: "chat-1", typing: false }],
    ]);
    dispose();
  });
});
