import type { AgentMessage } from "@codebot/ui/data";
import { AgentDockChat } from "@codebot/ui/features/agent-dock/AgentDockChat";
import { ChatBackdrop } from "@codebot/ui/features/conversation/ChatBackdrop";
import {
  CrossServerProvider,
  type CrossServerServer,
  crossServerDirectory,
} from "@codebot/ui/features/conversation/cross-server";
import { onCleanup } from "solid-js";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { createConversationController } from "../src/features/conversation/Conversation";
import { ConversationView } from "../src/features/conversation/ConversationView";
import { ConversationControllerProvider } from "../src/features/conversation/conversation-controller-context";
import { withPeerAgents } from "../src/features/conversation/peer-agents";
import { PlatformProvider } from "../src/platform";
import { setWindowGlass } from "../src/window-glass";
import { CONVERSATION_STORY_ARGS, StoryAppProviders } from "./conversation-story-support";
import { requireFixture, STORY_AGENTS } from "./fixtures";
import { createMockCodeBot } from "./mock-codebot";

// Messages between agents on different servers. Example names and texts only.

const SERVERS: (CrossServerServer & { id: string })[] = [
  {
    id: "h-studio",
    name: "Studio PC",
    logoUrl: null,
    appearance: { shape: "hexagone", color: "#0f9d8a" },
    state: "online",
  },
  {
    id: "h-office",
    name: "Office Mac",
    logoUrl: null,
    appearance: { shape: "triangle", color: "#e0721f" },
    state: "online",
  },
  {
    id: "h-long",
    name: "Render workstation in the upstairs editing room (second floor)",
    logoUrl: null,
    appearance: { shape: "losange", color: "#d6336c" },
    state: "offline",
  },
];

function server(name: string) {
  return SERVERS.find((listed) => listed.id === name)?.name ?? "Old laptop";
}

// Today's date, so that the chat shows clock times only.
function minute(time: string) {
  const [hours = 0, minutes = 0] = time.split(":").map(Number);
  const date = new Date();
  date.setHours(hours, minutes, 0, 0);
  return { time, createdAt: date.toISOString() };
}

function exchange(
  id: string,
  direction: "incoming" | "outgoing",
  other: string,
  time: string,
  body: string,
  options: { name?: string; replyTo?: string; status?: "queued" | "completed" | "failed" } = {},
): AgentMessage {
  const at = minute(time);
  const status = options.status ?? "completed";
  const source = direction === "outgoing" ? "chief" : other;
  const target = direction === "outgoing" ? other : "chief";
  const serverId = other.split("@")[1];
  const peers = serverId ? [{ id: other, name: options.name ?? other, server: server(serverId) }] : undefined;
  return {
    id,
    author: "agent",
    body,
    ...at,
    kind: "exchange",
    exchange: {
      direction,
      messageId: id,
      senderAgentId: source,
      recipientAgentIds: [target],
      replyToMessageId: options.replyTo ?? null,
      deliveries: [],
      ...(peers ? { peers } : {}),
    },
    actionMarker: {
      kind: "agent-message",
      direction,
      sourceAgentId: source,
      targetDeliveries: [{ agentId: target, status }],
      status,
      timestamp: at.createdAt,
      messageId: id,
      replyToMessageId: options.replyTo ?? null,
      expectsReply: true,
      ...(peers ? { peers } : {}),
    },
  };
}

const says = (id: string, time: string, body: string): AgentMessage => ({
  id,
  author: "agent",
  body,
  ...minute(time),
  kind: "text",
});

const EXAMPLE: AgentMessage[] = [
  {
    id: "you",
    author: "you",
    body: "Is the spring video finished? Ask around and tell me.",
    ...minute("09:00"),
    kind: "text",
  },
  says("a1", "09:00", "I'll ask Research here first, then Nova on the Studio PC."),
  exchange("same", "incoming", "research", "09:01", "The script and captions were approved yesterday."),
  says("a2", "09:01", "The script is approved. Now the render."),
  exchange(
    "sent",
    "outgoing",
    "nova@h-studio",
    "09:02",
    "Is the final render of the spring video done? If it is, how long is it?",
    {
      name: "Nova",
    },
  ),
  says("a3", "09:02", "Asked Nova. I'll tell you when the answer is here."),
  exchange(
    "reply",
    "incoming",
    "nova@h-studio",
    "09:04",
    "Yes, the render is done: 2 min 40 s, 4K. It is in the shared folder.",
    { name: "Nova", replyTo: "sent" },
  ),
  says("a4", "09:04", "The video is finished: 2:40 in 4K, in the shared folder."),
  exchange("other", "incoming", "mika@h-office", "09:20", "Heads up: the shared drive is 92 % full.", { name: "Mika" }),
];

const LONG_TEXT = Array.from(
  { length: 14 },
  (_, index) => `${index + 1}. Checked scene ${index + 1}: picture, sound level and captions are fine.`,
).join("\n");

const STATES: AgentMessage[] = [
  exchange("long", "incoming", "a@h-long", "10:00", LONG_TEXT, {
    name: "Video production and colour grading assistant",
  }),
  says("s1", "10:01", "The upstairs computer is offline now."),
  exchange("offline", "outgoing", "a@h-long", "10:02", "Please send the last export again.", {
    name: "Video production and colour grading assistant",
  }),
  says("s2", "10:03", "An older message came from a computer that was removed since."),
  exchange("removed", "incoming", "sol@h-gone", "10:04", "Backup finished.", { name: "Sol" }),
];

const DELIVERIES: AgentMessage[] = [
  exchange("waits", "outgoing", "nova@h-studio", "11:00", "Render the trailer when you can.", {
    name: "Nova",
    status: "queued",
  }),
  says("d1", "11:01", "Nova's computer has not taken it yet."),
  exchange("failed", "outgoing", "mika@h-office", "11:02", "Copy the export to the shared drive.", {
    name: "Mika",
    status: "failed",
  }),
  says("d2", "11:03", "The second one did not arrive."),
  exchange("waitsoff", "outgoing", "a@h-long", "11:04", "Send the last export again.", {
    name: "Video production and colour grading assistant",
    status: "queued",
  }),
];

const CHAT_WINDOW: NonNullable<Parameters<typeof PlatformProvider>[0]["chatWindow"]> = {
  serverId: "local",
  agentId: "chief",
};

function Chat(props: { messages: AgentMessage[] }) {
  const previousApi = window.codebot;
  const mock = createMockCodeBot();
  window.codebot = mock.api;
  onCleanup(() => {
    mock.dispose();
    window.codebot = previousApi;
  });
  const controller = createConversationController({ onTypingChange: () => undefined });
  const agents = withPeerAgents(STORY_AGENTS, props.messages, STORY_AGENTS[0]);
  return (
    <StoryAppProviders>
      <ConversationControllerProvider controller={controller}>
        {/* A chat window needs no projects or terminals around the chat. */}
        <PlatformProvider chatWindow={CHAT_WINDOW}>
          {/* Inside the app providers, so that the example servers win over the ones of the mock. */}
          <CrossServerProvider directory={crossServerDirectory(SERVERS, true)}>
            <ConversationView {...CONVERSATION_STORY_ARGS} agents={agents} messages={props.messages} />
          </CrossServerProvider>
        </PlatformProvider>
      </ConversationControllerProvider>
    </StoryAppProviders>
  );
}

function Preview(props: { messages: AgentMessage[] }) {
  // The same see-through window as the app has with a picture behind the chat.
  setWindowGlass("backdrop", true);
  onCleanup(() => setWindowGlass("backdrop", false));
  return (
    <div
      class="app-window conversation-story-frame"
      style={{ display: "block", height: "100vh", position: "relative", isolation: "isolate" }}
    >
      <ChatBackdrop scene="snowfall" />
      <Chat messages={props.messages} />
    </div>
  );
}

const DOCK_AGENT = requireFixture(
  STORY_AGENTS.find((agent) => agent.id === "chief"),
  "chief",
);

function DockPreview() {
  return (
    <CrossServerProvider directory={crossServerDirectory(SERVERS, true)}>
      <div class="app-window" style={{ width: "360px", height: "560px", display: "flex", "flex-direction": "column" }}>
        <AgentDockChat
          seat={{ kind: "agent", agent: DOCK_AGENT, mood: "idle", state: undefined, temporary: false }}
          chat={{ messages: [...EXAMPLE.slice(3, 7), ...DELIVERIES.slice(0, 3)], working: false, wait: null }}
          draft=""
          pending={[]}
          agents={STORY_AGENTS}
          onDraftChange={() => undefined}
          onSend={() => undefined}
          error={null}
          sending={false}
          focusRequest={0}
          onClose={() => undefined}
          onRemove={() => undefined}
          onAdd={() => undefined}
          onOpenInMain={() => undefined}
          onOpenTakeover={() => undefined}
        />
      </div>
    </CrossServerProvider>
  );
}

const meta = {
  title: "Conversation/Cross server messages",
  parameters: { layout: "fullscreen" },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

const story = (messages: AgentMessage[]): Story => ({ render: () => <Preview messages={messages} /> });

export const Example = story(EXAMPLE);
export const States = story(STATES);
export const Deliveries = story(DELIVERIES);
export const FloatingChat: Story = { render: () => <DockPreview /> };
