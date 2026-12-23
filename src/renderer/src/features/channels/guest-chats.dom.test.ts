import type {
  ChannelPage,
  ChannelSummary,
  ChatGuestView,
  CodeBotDesktopApi,
  ScopedAgentEvent,
  ServerSummary,
} from "@codebot/contracts/ipc";
import { createRoot, createSignal, flush } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import { EMPTY_TEAM_PRESENCE } from "../../app-defaults";
import { createMockCodeBot } from "../../preview/mock-codebot";
import { composerDraftKey } from "../conversation/conversation-keys";
import type { ConversationRuntime } from "../conversation/conversation-runtime";
import type { ChannelsPort } from "./channels-port";
import type { GroupChatApi } from "./group-chat-port";
import { guestChatCalls } from "./guest-chat-calls";
import { createGuestChatScope } from "./guest-chats-context";

const HOST = "host-a";

const server: ServerSummary = {
  id: HOST,
  name: "Chat: Trip",
  logoUrl: null,
  notificationsMuted: false,
  notificationsMutedUntil: null,
  notificationLevel: "all",
  kind: "remote",
  state: "online",
  apiUrl: "https://host-a.example.com",
  remoteDesktopAvailable: false,
  platform: "darwin",
  role: "member",
  active: false,
  connectionSequence: 1,
  compatibility: {
    localAppVersion: "1.0.0",
    hostAppVersion: "1.0.0",
    localProtocol: { minimum: 1, maximum: 1 },
    hostProtocol: { minimum: 1, maximum: 1 },
    negotiatedProtocol: 1,
    capabilities: ["channel-chats-v1", "group-chat-v1", "chat-guest-view-v1"],
  },
};

const view: ChatGuestView = {
  channelId: "c1",
  memberId: "me",
  chatName: "Trip",
  hostName: "Ada",
  mayAskAgents: true,
  agents: [{ id: "host-agent", name: "Max" }],
};

const GUEST_CALLS = [
  "agent.listChannels",
  "agent.readChannel",
  "agent.channelCommand",
  "agent.deleteChannelMessage",
  "agent.channelTyping",
  "agent.channelVisitingAgents",
  "agent.chatGuestView",
  "agent.chooseAttachments",
  "agent.importAttachmentData",
  "agent.discardDraftAttachment",
  "agent.downloadAttachments",
  "agent.openAttachment",
  "agent.stopAttachmentDownload",
  "servers.listPeople",
];

const LOCAL_ONLY = [
  "agent.listAgents",
  "agent.onAttachmentImport",
  "agent.onAttachmentDownload",
  "agent.retryAttachmentImport",
  "agent.discardAttachmentImport",
];

function summary(change: Partial<ChannelSummary> = {}): ChannelSummary {
  return {
    id: "c1",
    name: "Trip",
    title: "",
    instructions: "",
    members: [],
    leadAgentId: null,
    archived: false,
    revision: 1,
    createdAt: "2026-01-01T00:00:00.000Z",
    unreadCount: 0,
    activeTasks: 0,
    lastMessage: null,
    people: [
      { memberId: "me", since: "start" },
      { memberId: "ada", since: "start" },
      { memberId: "bob", since: "start" },
    ],
    ...change,
  };
}

type Answers = Readonly<Record<string, () => object | undefined>>;

interface RecordedCall {
  name: string;
  args: readonly unknown[];
}

function recordingApi(answers: Answers = {}) {
  const calls: RecordedCall[] = [];
  const listeners = new Set<(event: ScopedAgentEvent) => void>();
  const recorded = <T extends object>(group: string, target: T): T =>
    new Proxy(target, {
      get: (_target, key) => {
        const name = `${group}.${String(key)}`;
        if (name === "agent.onScopedEvent")
          return (listener: (event: ScopedAgentEvent) => void) => {
            listeners.add(listener);
            return () => listeners.delete(listener);
          };
        return (...args: unknown[]) => {
          calls.push({ name, args });
          return name.includes(".on") ? () => undefined : Promise.resolve().then(() => answers[name]?.());
        };
      },
    });
  const { api: mock } = createMockCodeBot({});
  const api: CodeBotDesktopApi = {
    ...mock,
    agent: recorded("agent", mock.agent),
    servers: recorded("servers", mock.servers),
  };
  const emit = (event: ScopedAgentEvent) =>
    flush(() => {
      for (const listener of listeners) listener(event);
    });
  return { api, calls, emit };
}

async function pass(ms: number) {
  flush();
  await vi.advanceTimersByTimeAsync(ms);
  flush();
  await vi.advanceTimersByTimeAsync(0);
  flush();
}

async function settle() {
  for (let index = 0; index < 8; index += 1) {
    flush();
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
}

type AnyCall = (input: { type: "send"; channelId: string }) => Promise<void>;

function isCall(value: unknown): value is AnyCall {
  return typeof value === "function";
}

async function everyCall(group: ChannelsPort["agent"] | GroupChatApi | ConversationRuntime["agent"]) {
  for (const value of Object.values<unknown>({ ...group })) {
    if (isCall(value)) await Promise.resolve(value({ type: "send", channelId: "c1" })).catch(() => undefined);
  }
}

function scopeHarness() {
  let channels = [summary()];
  let viewAnswer: () => ChatGuestView | Promise<ChatGuestView> = () => view;
  let listAnswer: () => ChannelSummary[] = () => channels;
  let peopleFail = false;
  const reconnect = vi.fn(async () => undefined);
  const page = (): ChannelPage => ({
    channel: channels[0] ?? summary(),
    messages: [],
    tasks: [],
    olderCursor: null,
    throughSequence: 4,
  });
  const recorded = recordingApi({
    "agent.listChannels": () => listAnswer(),
    "agent.readChannel": page,
    "agent.channelCommand": () => channels[0],
    "agent.chatGuestView": () => viewAnswer(),
    "servers.listPeople": () => {
      if (peopleFail) throw new Error("offline");
      return [
        { memberId: "me", name: "Norbert" },
        { memberId: "ada", name: "Ada", avatarUrl: "https://pictures.example.com/ada.png" },
        { memberId: "bob", name: "Bob" },
      ];
    },
  });
  const [open, setOpen] = createSignal(false);
  const [current, setCurrent] = createSignal(server);
  const harness = createRoot((dispose) => ({
    dispose,
    scope: createGuestChatScope({
      server: current,
      calls: guestChatCalls(recorded.api, HOST),
      account: () => "account",
      isOpen: open,
      readable: () => true,
      reconnect,
      onChannelsChanged: (listener) =>
        recorded.api.agent.onScopedEvent(({ serverId, event }) => {
          if (serverId !== HOST) return;
          if (event.type === "channels-changed" || event.type === "channel-people-changed")
            listener(event.channelId, event.type);
        }),
      presence: { read: async () => EMPTY_TEAM_PRESENCE, subscribe: () => () => undefined },
    }),
  }));
  return {
    ...recorded,
    ...harness,
    setOpen: (value: boolean) => flush(() => setOpen(value)),
    setServer: (change: Partial<ServerSummary>) => flush(() => setCurrent({ ...server, ...change })),
    setChannels: (next: ChannelSummary[]) => {
      channels = next;
    },
    reconnect,
    failPeople: (fail: boolean) => {
      peopleFail = fail;
    },
    refuse: (message: string) => {
      const fail = () => {
        throw new Error(message);
      };
      viewAnswer = fail;
      listAnswer = fail;
    },
    neverAnswer: () => {
      viewAnswer = () => new Promise<ChatGuestView>(() => undefined);
    },
    answerWith: (next: ChatGuestView) => {
      viewAnswer = () => next;
    },
    answer: () => {
      viewAnswer = () => view;
      listAnswer = () => channels;
    },
  };
}

const changed = (serverId: string): ScopedAgentEvent => ({
  serverId,
  event: { type: "channels-changed", channelId: "c1", revision: 2 },
});

afterEach(() => {
  vi.useRealTimers();
  window.localStorage.clear();
});

describe("calls for a chat on the computer of another person", () => {
  it("sends only the calls that a guest may use, and only to that host", async () => {
    const { api, calls } = recordingApi();
    const guest = guestChatCalls(api, HOST);
    await guest.readView();
    await everyCall(guest.port.agent);
    if (guest.port.groupChat) await everyCall(guest.port.groupChat);
    await everyCall(guest.conversation.agent);
    for (const call of calls) {
      if (LOCAL_ONLY.includes(call.name)) continue;
      expect(GUEST_CALLS).toContain(call.name);
      expect(call.args.at(-1), call.name).toBe(HOST);
    }
    expect(new Set(calls.map((call) => call.name).filter((name) => !LOCAL_ONLY.includes(name)))).toEqual(
      new Set(GUEST_CALLS),
    );
  });

  it("sends a stop of an agent to the host, which lets it pass only for the own question", async () => {
    const { api, calls } = recordingApi();
    const { port } = guestChatCalls(api, HOST);
    const stop = { type: "stop", channelId: "c1", operationId: "two", taskId: "t", recipientAgentId: null } as const;
    await port.agent.channelCommand(stop);
    expect(calls).toEqual([{ name: "agent.channelCommand", args: [stop, HOST] }]);
  });

  it("refuses every command except send, read, try again and stop", async () => {
    const { api, calls } = recordingApi();
    const { port } = guestChatCalls(api, HOST);
    await expect(port.agent.channelCommand({ type: "archive", channelId: "c1", operationId: "one" })).rejects.toThrow();
    await expect(
      port.agent.channelCommand({
        type: "cancel",
        channelId: "c1",
        operationId: "two",
        taskId: "t",
        recipientAgentId: null,
      }),
    ).rejects.toThrow();
    await expect(port.agent.respondToApproval({ requestId: "approval", decision: "accept" })).rejects.toThrow();
    expect(calls).toEqual([]);
  });

  it("cleans up a file of the own computer on the own computer", async () => {
    const { api, calls } = recordingApi();
    const { conversation } = guestChatCalls(api, HOST);
    await conversation.agent.discardDraftAttachment("own-file", "local");
    await conversation.agent.discardDraftAttachment("guest-file");
    expect(calls.map((call) => call.args)).toEqual([
      ["own-file", "local"],
      ["guest-file", HOST],
    ]);
  });

  it("keeps a draft of the same chat id apart for each host", () => {
    expect(composerDraftKey({ agentId: "c1", serverId: HOST })).not.toBe(
      composerDraftKey({ agentId: "c1", serverId: "local" }),
    );
  });
});

describe("a guest chat scope", () => {
  it("reads the view again when the agents of the chat change, so the @ list is current", async () => {
    const chat = scopeHarness();
    await settle();
    const reads = () => chat.calls.filter((call) => call.name === "agent.chatGuestView").length;
    const before = reads();
    chat.setChannels([summary({ members: [{ agentId: "host-agent" }], revision: 2 })]);
    chat.emit(changed(HOST));
    await settle();
    expect(reads()).toBe(before + 1);
    chat.emit(changed(HOST));
    await settle();
    expect(reads()).toBe(before + 1);
    chat.dispose();
  });

  it("keeps the look of an agent when a later view does not have it, and takes a new look", async () => {
    const chat = scopeHarness();
    const look = (avatarHue: 30 | 150) => ({ id: "host-agent", avatarSeed: "max", avatarHue });
    const people = {
      serverId: HOST,
      event: { type: "channel-people-changed", channelId: "c1" },
    } satisfies ScopedAgentEvent;
    chat.answerWith({ ...view, looks: [look(30)] });
    chat.emit(people);
    await settle();
    expect(chat.scope.looks().get("host-agent")?.avatarHue).toBe(30);
    chat.answerWith({ ...view, mayAskAgents: false, agents: [] });
    chat.emit(people);
    await settle();
    expect(chat.scope.view()?.mayAskAgents).toBe(false);
    expect(chat.scope.looks().get("host-agent")?.avatarHue).toBe(30);
    chat.answerWith({ ...view, looks: [look(150)] });
    chat.emit(people);
    await settle();
    expect(chat.scope.looks().get("host-agent")?.avatarHue).toBe(150);
    chat.dispose();
  });

  it("shows the last message and the unread count while the chat is closed", async () => {
    const chat = scopeHarness();
    await settle();
    expect(chat.scope.sidebarChannel()).toMatchObject({ id: `guest:${HOST}`, name: "Trip", unreadCount: 0 });
    expect(chat.calls.some((call) => call.name === "agent.readChannel")).toBe(false);
    chat.setChannels([
      summary({
        unreadCount: 2,
        lastMessage: {
          authorName: "Ada",
          author: { kind: "member", id: "ada" },
          text: "Hi",
          at: "2026-02-01T00:00:00.000Z",
        },
      }),
    ]);
    const before = chat.calls.length;
    chat.emit(changed("local"));
    chat.emit(changed("host-b"));
    await settle();
    expect(chat.calls.length).toBe(before);
    chat.emit(changed(HOST));
    await settle();
    expect(chat.scope.sidebarChannel()).toMatchObject({ unreadCount: 2, lastMessage: { text: "Hi" } });
    chat.dispose();
  });

  it("shows the photo of the host and not the own face", async () => {
    const chat = scopeHarness();
    await settle();
    expect(chat.scope.host()).toMatchObject({ memberId: "ada", avatarUrl: "https://pictures.example.com/ada.png" });
    expect(chat.scope.sidebarChat().people.map((person) => person.memberId)).toEqual(["bob"]);
    chat.dispose();
  });

  it("reads and marks the chat only while it is open, and sends to its host only", async () => {
    const chat = scopeHarness();
    await settle();
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    chat.setOpen(true);
    await settle();
    expect(chat.scope.controller.state.selectedId).toBe("c1");
    expect(chat.scope.controller.state.page?.channel.id).toBe("c1");
    chat.scope.controller.setTyping("c1", true);
    await chat.scope.controller.send({
      type: "send",
      operationId: "send",
      channelId: "c1",
      text: "Hello",
      recipientAgentId: null,
      replyToMessageId: null,
      attachmentDraftIds: [],
    });
    chat.setOpen(false);
    await settle();
    expect(chat.scope.controller.state.selectedId).toBeNull();
    const commands = chat.calls.filter((call) => call.name === "agent.channelCommand");
    expect(commands.map((call) => call.args[0])).toMatchObject([{ type: "read" }, { type: "send" }]);
    for (const call of chat.calls) {
      if (LOCAL_ONLY.includes(call.name)) continue;
      expect(GUEST_CALLS).toContain(call.name);
      expect(call.args.at(-1), call.name).toBe(HOST);
    }
    chat.dispose();
  });

  it("asks for the people again after the list did not load, so that it knows the host", async () => {
    const chat = scopeHarness();
    chat.failPeople(true);
    await settle();
    await chat.scope.controller.loadPeople();
    await settle();
    expect(chat.scope.controller.state.peopleState).toBe("failed");
    expect(chat.scope.host().memberId).not.toBe("ada");
    chat.failPeople(false);
    chat.setChannels([summary({ revision: 2 })]);
    chat.emit(changed(HOST));
    await settle();
    await settle();
    expect(chat.scope.host().memberId).toBe("ada");
    chat.dispose();
  });

  it("reads again after a new connection, with no timer", async () => {
    const chat = scopeHarness();
    await settle();
    const lists = () => chat.calls.filter((call) => call.name === "agent.listChannels").length;
    const first = lists();
    window.dispatchEvent(new Event("focus"));
    await settle();
    expect(lists()).toBe(first);
    chat.setServer({ state: "offline" });
    await settle();
    expect(chat.scope.phase()).toBe("offline");
    expect(chat.scope.ready()).toBe(false);
    chat.setServer({ connectionSequence: 2 });
    await settle();
    expect(lists()).toBe(first + 1);
    expect(chat.scope.phase()).toBe("ready");
    chat.dispose();
  });

  it("is gone when the host removes the person or deletes the chat", async () => {
    const deleted = scopeHarness();
    await settle();
    deleted.setChannels([]);
    deleted.emit(changed(HOST));
    await settle();
    expect(deleted.scope.phase()).toBe("removed");
    expect(deleted.scope.sidebarChannel().unreadCount).toBe(0);
    deleted.dispose();
    const removed = scopeHarness();
    await settle();
    removed.setServer({
      state: "error",
      issue: { code: "authentication_required", message: "Sign in again.", retryable: false },
    });
    await settle();
    expect(removed.scope.phase()).toBe("removed");
    removed.dispose();
  });
});

describe("a guest chat that does not open", () => {
  it("says that the host has not let the person in, and opens when it does", async () => {
    vi.useFakeTimers();
    const chat = scopeHarness();
    chat.refuse("Channel not found.");
    chat.setOpen(true);
    await pass(0);
    expect(chat.scope.phase()).toBe("waiting");
    expect(chat.scope.sidebarChat().offline).toBe(false);
    chat.answer();
    await pass(5_000);
    expect(chat.scope.phase()).toBe("ready");
    await pass(0);
    expect(chat.scope.controller.state.listed).toBe(true);
    expect(chat.scope.controller.state.page?.channel.id).toBe("c1");
    chat.dispose();
  });

  it("opens at once when the host reports a change of the people", async () => {
    vi.useFakeTimers();
    const chat = scopeHarness();
    chat.refuse("Channel not found.");
    await pass(0);
    chat.answer();
    chat.emit(changed(HOST));
    await pass(0);
    expect(chat.scope.phase()).toBe("ready");
    chat.dispose();
  });

  it("says so when the host refuses with another error", async () => {
    vi.useFakeTimers();
    const chat = scopeHarness();
    chat.refuse("boom");
    await pass(0);
    expect(chat.scope.phase()).toBe("failed");
    chat.answer();
    await chat.scope.retry();
    await pass(0);
    expect(chat.scope.phase()).toBe("ready");
    chat.dispose();
  });

  it("says after 10 seconds that a host does not answer, and asks again", async () => {
    vi.useFakeTimers();
    const chat = scopeHarness();
    chat.neverAnswer();
    await pass(9_000);
    expect(chat.scope.phase()).toBe("connecting");
    await pass(1_500);
    expect(chat.scope.phase()).toBe("silent");
    expect(chat.scope.sidebarChat().offline).toBe(true);
    chat.answer();
    await pass(10_000);
    expect(chat.scope.phase()).toBe("ready");
    expect(chat.scope.sidebarChat().offline).toBe(false);
    chat.dispose();
  });

  it("shows a host that stays away as offline, also between two attempts", async () => {
    vi.useFakeTimers();
    const chat = scopeHarness();
    chat.setServer({ state: "connecting" });
    await pass(9_000);
    expect(chat.scope.phase()).toBe("connecting");
    await pass(1_500);
    expect(chat.scope.phase()).toBe("offline");
    chat.setServer({ state: "offline" });
    chat.setServer({ state: "connecting" });
    await pass(0);
    expect(chat.scope.phase()).toBe("offline");
    expect(chat.scope.sidebarChat().offline).toBe(true);
    await chat.scope.retry();
    expect(chat.reconnect).toHaveBeenCalledOnce();
    chat.setServer({ connectionSequence: 2 });
    await pass(0);
    expect(chat.scope.phase()).toBe("ready");
    chat.dispose();
  });

  it("asks again every 30 seconds for a host that is away, only while the chat is open", async () => {
    vi.useFakeTimers();
    const chat = scopeHarness();
    chat.setServer({ state: "offline" });
    await pass(60_000);
    expect(chat.reconnect).not.toHaveBeenCalled();
    chat.setOpen(true);
    await pass(61_000);
    expect(chat.reconnect).toHaveBeenCalledTimes(2);
    chat.setServer({ connectionSequence: 2 });
    await pass(61_000);
    expect(chat.scope.phase()).toBe("ready");
    expect(chat.reconnect).toHaveBeenCalledTimes(2);
    chat.dispose();
  });
});
