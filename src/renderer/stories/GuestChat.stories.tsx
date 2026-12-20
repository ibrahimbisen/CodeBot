import type { ChannelMessage, ChatGuestView, ServerSummary } from "@codebot/contracts/ipc";
import type { VisitingAgents } from "@codebot/contracts/visiting-agents";
import { sourceText } from "@codebot/i18n/source";
import { JoinServerDialog } from "@codebot/ui/features/servers/JoinServerDialog";
import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { App } from "../src/App";
import { rememberGuestHostName } from "../src/features/channels/guest-chat-state";
import { CodeBotPlayground } from "../src/preview/CodeBotPlayground";
import type { MockChannelSeed } from "../src/preview/mock-channels";
import { createMockCodeBot, type MockCodeBotOptions } from "../src/preview/mock-codebot";
import { STORY_SERVERS } from "./fixtures";
import { ASKED_CHAT_ID, askedChatSeed } from "./group-chat-fixtures";

const meta = {
  title: "Channels/Guest chat",
  component: App,
  parameters: { layout: "fullscreen" },
} satisfies Meta<typeof App>;

export default meta;
type Story = StoryObj<typeof meta>;

const [localServer] = STORY_SERVERS;
if (!localServer) throw new Error("Story server fixtures need a local server.");

const CHAT_ID = "guest-weekend";
const GUEST_SERVER_ID = "guest-chat";

const PICTURE =
  "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 320 200'%3E%3Crect width='320' height='200' fill='%238fb9c9'/%3E%3Cpath d='M0 200V140l70-55 50 42 60-70 80 70v73z' fill='%23355c4b'/%3E%3Ccircle cx='250' cy='45' r='24' fill='%23fbe3a1'/%3E%3C/svg%3E";

const SELF = { kind: "member", id: "member-self", name: "Norbert" } as const;
const ADA = { kind: "member", id: "member-alice", name: "Alice Chen" } as const;
const MAYA = { kind: "member", id: "member-maya", name: "Maya Singh" } as const;
const NOVA = { kind: "agent", id: "visiting:nova", name: "Nova, Maya Singh’s agent" } as const;
const RESEARCH = { kind: "agent", id: "research", name: "Research" } as const;

type Line = [
  author: typeof SELF | typeof ADA | typeof MAYA | typeof RESEARCH | typeof NOVA,
  text: string,
  minutesAgo: number,
];

function messagesOf(lines: Line[], withPicture: boolean): ChannelMessage[] {
  const now = Date.now();
  return lines.map(([author, text, minutesAgo], index) => {
    const id = `${CHAT_ID}-${index + 1}`;
    const picture = withPicture && index === 3;
    return {
      id,
      channelId: CHAT_ID,
      sequence: index + 1,
      author,
      taskId: null,
      superseded: false,
      message: {
        id,
        author: author.kind === "member" ? "user" : "assistant",
        ...(author.kind === "agent" ? { itemType: "final_answer" } : {}),
        text,
        createdAt: new Date(now - minutesAgo * 60_000).toISOString(),
        status: "completed",
        ...(picture
          ? {
              attachments: [
                {
                  id: "guest-picture",
                  name: "view-from-the-top.svg",
                  size: 2_400,
                  kind: "image" as const,
                  mimeType: "image/svg+xml",
                  previewKind: "image" as const,
                  previewUrl: PICTURE,
                },
              ],
            }
          : {}),
      },
    };
  });
}

const VISITING: VisitingAgents = {
  mayBring: true,
  canTrust: false,
  trusted: [],
  agents: [
    {
      agentId: "visiting:nova",
      name: "Nova",
      ownerMemberId: "member-maya",
      ownerName: "Maya Singh",
      state: "offline",
      waiting: 1,
    },
    {
      agentId: "visiting:milo",
      name: "Milo",
      ownerMemberId: "member-self",
      ownerName: "Norbert",
      state: "ready",
      waiting: 0,
      mine: { localAgentId: "chief", brief: "", dailyLimit: 40, usedToday: 12, paused: false },
    },
  ],
};

const VISITING_LINES: Line[] = [
  [SELF, "@Nova what time can Maya be at the station?", 2],
  [NOVA, "Maya is free on Saturday from 07:00. I do not know more. Please ask Maya.", 1],
  [SELF, "@Nova and on Sunday?", 0],
];

function seed(withAgent: boolean, visiting?: VisitingAgents): MockChannelSeed[] {
  const at = new Date(Date.now() - 3 * 24 * 3_600_000).toISOString();
  const lines: Line[] = [
    [ADA, "Welcome to the trip chat. Did you see the forecast for Saturday?", 46],
    [SELF, "Nice. Then we can take the early train.", 41],
    [MAYA, "I am in. I will bring snacks for the way up.", 22],
    [ADA, "Here is the view from the top, taken last spring.", 18],
    ...(withAgent ? ([[RESEARCH, "The 07:40 train is the cheapest: 18 euro each.", 12]] satisfies Line[]) : []),
    [MAYA, "Wow, that looks great.", 3],
    ...(visiting ? VISITING_LINES : []),
  ];
  return [
    {
      channel: {
        id: CHAT_ID,
        name: "Weekend trip",
        title: "",
        instructions: "",
        members: withAgent ? [{ agentId: "research" }] : [],
        leadAgentId: withAgent ? "research" : null,
        archived: false,
        revision: 1,
        createdAt: at,
        talk: "people",
        agentsAnswer: "auto",
        people: [
          { memberId: "member-self", since: "start" },
          { memberId: "member-alice", since: "start" },
          { memberId: "member-maya", since: 3 },
          { memberId: "member-yusuf", since: 3 },
          { memberId: "member-kaan", since: 3 },
        ],
      },
      messages: messagesOf(lines, true),
      ...(visiting ? { visiting } : {}),
    },
  ];
}

const GUEST_CAPABILITIES = [
  "channel-chats-v1",
  "channel-picture-v1",
  "group-chat-v1",
  "member-leave-v1",
  "agent-notification-levels-v1",
  "attachment-preview-v1",
  "any-file-attachments",
  "media-attachments",
  "chat-guest-view-v1",
  "visiting-agents-v1",
];

function guestServer(change: Partial<ServerSummary> = {}): ServerSummary {
  return {
    id: GUEST_SERVER_ID,
    name: "Chat: Weekend trip",
    logoUrl: null,
    notificationsMuted: false,
    notificationsMutedUntil: null,
    notificationLevel: "all",
    kind: "remote",
    state: "online",
    apiUrl: "https://ada-mac.example.com",
    remoteDesktopAvailable: false,
    platform: "darwin",
    role: "member",
    active: true,
    compatibility: {
      localAppVersion: "1.0.0",
      hostAppVersion: "1.0.0",
      localProtocol: { minimum: 1, maximum: 1 },
      hostProtocol: { minimum: 1, maximum: 1 },
      negotiatedProtocol: 1,
      capabilities: GUEST_CAPABILITIES,
    },
    ...change,
  };
}

function viewOf(change: Partial<ChatGuestView> = {}): ChatGuestView {
  return {
    channelId: CHAT_ID,
    memberId: "member-self",
    chatName: "Weekend trip",
    hostName: "Alice Chen",
    mayAskAgents: false,
    agents: [],
    ...change,
  };
}

function twoHosts(
  options: MockCodeBotOptions = {},
  hosted: MockCodeBotOptions,
  view: Partial<ChatGuestView> | "removed",
) {
  const own = createMockCodeBot(options);
  const host = createMockCodeBot({ ...options, ...hosted });
  const ownApi = own.api;
  const { agent, servers } = ownApi;
  const guest = (serverId: string | undefined) => serverId === GUEST_SERVER_ID;
  const people = [
    { memberId: "member-self", name: "Norbert" },
    { memberId: "member-alice", name: "Alice Chen" },
    { memberId: "member-maya", name: "Maya Singh" },
    { memberId: "member-yusuf", name: "Yusuf" },
    { memberId: "member-kaan", name: "Kaan" },
  ];
  own.api = {
    ...ownApi,
    agent: {
      ...agent,
      listChannels: (serverId) => (guest(serverId) ? host.api.agent.listChannels() : agent.listChannels(serverId)),
      readChannel: (input, serverId) =>
        guest(serverId) ? host.api.agent.readChannel(input) : agent.readChannel(input, serverId),
      channelCommand: (command, serverId) =>
        guest(serverId) ? host.api.agent.channelCommand(command) : agent.channelCommand(command, serverId),
      channelTyping: (input, serverId) => (guest(serverId) ? Promise.resolve() : agent.channelTyping(input, serverId)),
      channelVisitingAgents: (input, serverId) =>
        guest(serverId) ? host.api.agent.channelVisitingAgents(input) : agent.channelVisitingAgents(input, serverId),
      chatGuestView: async () => {
        if (view === "removed") throw new Error(sourceText("error.chat.guestNotFound"));
        return viewOf(view);
      },
      onScopedEvent: (listener) => {
        const stopOwn = agent.onScopedEvent(listener);
        const stopHost = host.api.agent.onScopedEvent(({ event }) => listener({ serverId: GUEST_SERVER_ID, event }));
        return () => {
          stopOwn();
          stopHost();
        };
      },
    },
    servers: {
      ...servers,
      listPeople: (serverId) => (guest(serverId) ? Promise.resolve(people) : servers.listPeople(serverId)),
    },
  };
  return own;
}

function GuestChatPlayground(props: {
  server?: Partial<ServerSummary>;
  view?: Partial<ChatGuestView> | "removed";
  withAgent?: boolean;
  channels?: MockChannelSeed[];
  visiting?: VisitingAgents;
  options?: MockCodeBotOptions;
}) {
  return (
    <CodeBotPlayground
      options={{
        servers: [{ ...localServer, active: false }, guestServer(props.server)],
        ...props.options,
      }}
      dependencies={{
        createMock: (options) =>
          twoHosts(
            options,
            { channels: props.channels ?? seed(props.withAgent === true, props.visiting), agents: [] },
            props.view ?? {},
          ),
        renderApp: () => <App />,
      }}
    />
  );
}

export const Chat: Story = {
  render: () => <GuestChatPlayground />,
};

export const ChatWithAgents: Story = {
  render: () => (
    <GuestChatPlayground withAgent view={{ mayAskAgents: true, agents: [{ id: "research", name: "Research" }] }} />
  ),
};

export const AgentsAsked: Story = {
  render: () => (
    <GuestChatPlayground
      channels={[askedChatSeed("guest")]}
      view={{
        channelId: ASKED_CHAT_ID,
        chatName: "Tender group",
        mayAskAgents: true,
        agents: [
          { id: "research", name: "Research" },
          { id: "sales", name: "Sales Outbound" },
          { id: "chief", name: "Chief of Staff" },
        ],
      }}
    />
  ),
};

export const ChatWithVisitingAgents: Story = {
  render: () => <GuestChatPlayground visiting={VISITING} />,
};

export const HostOffline: Story = {
  render: () => {
    rememberGuestHostName(GUEST_SERVER_ID, "Alice Chen");
    return <GuestChatPlayground server={{ state: "offline" }} />;
  },
};

export const Removed: Story = {
  render: () => <GuestChatPlayground view="removed" />,
};

export const AppTooOld: Story = {
  render: () => (
    <GuestChatPlayground
      server={{
        state: "incompatible",
        issue: { code: "client_update_required", message: sourceText("error.chat.guestAppUpdate"), retryable: false },
      }}
    />
  ),
};

export const JoinDialog: Story = {
  render: () => (
    <JoinServerDialog
      inviteUrl="https://codebot.example/join?api=https%3A%2F%2Fada-mac.example.com%2F&invite=story"
      accountEmail="person@example.com"
      onClose={fn()}
      onPreview={async () => ({
        serverId: "00000000-0000-4000-8000-000000000000",
        serverName: "Chat: Weekend trip",
        apiHostname: "ada-mac.example.com",
        role: "member",
        expiresAt: "2027-08-21T10:00:00.000Z",
        emailBound: false,
        permanent: false,
      })}
      onJoin={async () => undefined}
    />
  ),
};
