import type {
  ChannelGuests,
  ChannelGuestsInput,
  ChannelInvite,
  ChannelPage,
  ChannelSummary,
} from "@codebot/contracts/ipc";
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

function harness(options: { admin?: boolean; guestsReady?: boolean } = {}) {
  let open: ChannelInvite[] = [];
  let listed: ChannelSummary[] = [summary("chat-1", true)];
  const listeners = new Set<(event: GroupChatEvent) => void>();
  const setPeople = vi.fn(async ({ channelId, revision }: { channelId: string; revision: number }) => ({
    channelId,
    revision: revision + 1,
  }));
  const setTyping = vi.fn(async () => undefined);
  const invites = vi.fn(async (input: ChannelGuestsInput): Promise<ChannelGuests> => {
    if (input.action === "invite" && input.email === "bad@example.test") throw new Error("No.");
    if (input.action === "invite")
      open = [
        {
          inviteId: `for-${input.email}`,
          email: input.email,
          expiresAt: "2999-01-01T00:00:00.000Z",
          expired: false,
          showEarlier: input.showEarlier,
          inviteUrl: "https://account.example.test/join",
        },
      ];
    else if (input.action === "cancel") open = [];
    else if (input.action === "list") open = open.map(({ inviteUrl: _link, ...invite }) => invite);
    return { invites: open, guests: [], mayAskAgents: false, canManage: true, canSetAgents: false };
  });
  const groupChat: GroupChatApi = {
    listPeople: async () => [{ memberId: "alice", name: "Alice" }],
    setPeople,
    setTyping,
    guests: invites,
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
      canManagePeople: () => options.admin !== false,
      guestsReady: () => options.guestsReady !== false,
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
    invites,
    emit: (event: GroupChatEvent) => {
      for (const listener of listeners) listener(event);
    },
    remove: () => {
      listed = [];
    },
  };
}

describe("group chat in the channels controller", () => {
  it("keeps the link of a new invitation and reads the list again when the people change", async () => {
    const { controller, dispose, invites, emit } = harness();
    await settle();
    await controller.invites.addToNewChat("chat-1", [
      { userId: null, email: "zoe@example.test" },
      { userId: null, email: "bad@example.test" },
    ]);
    await settle();
    expect(controller.invites.shared()).toMatchObject({ channelId: "chat-1", failed: [{ email: "bad@example.test" }] });
    expect(controller.invites.list("chat-1").map((invite) => invite.email)).toEqual(["zoe@example.test"]);
    expect(controller.invites.link("for-zoe@example.test")).toBe("https://account.example.test/join");
    emit({ type: "people-changed", channelId: "chat-1" });
    await settle();
    expect(invites).toHaveBeenLastCalledWith({ channelId: "chat-1", action: "list" });
    expect(controller.invites.link("for-zoe@example.test")).toBe("https://account.example.test/join");
    await controller.invites.cancel("chat-1", "for-zoe@example.test");
    await settle();
    expect(controller.invites.list("chat-1")).toEqual([]);
    dispose();
  });

  it("asks for no invitation list for a plain member", async () => {
    const { controller, dispose, invites } = harness({ admin: false });
    await settle();
    expect(controller.invites.supported()).toBe(false);
    expect((await controller.invites.load("chat-1")).ok).toBe(false);
    expect(invites).not.toHaveBeenCalled();
    dispose();
  });

  it("shows the invite control but sends nothing to a host that is too old", async () => {
    const { controller, dispose, invites } = harness({ guestsReady: false });
    await settle();
    expect(controller.invites.supported()).toBe(true);
    const failed = await controller.invites.add("chat-1", [{ userId: null, email: "zoe@example.test" }], false);
    expect(failed[0]?.message).toContain("Update CodeBot");
    expect(invites).not.toHaveBeenCalled();
    dispose();
  });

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
