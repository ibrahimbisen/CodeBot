import type { AgentMessage } from "@codebot/ui/data";
import { ChatBackdrop } from "@codebot/ui/features/conversation/ChatBackdrop";
import {
  type CrossServerLook,
  CrossServerPreview,
  type CrossServerSettings,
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
import { STORY_AGENTS } from "./fixtures";
import { createMockCodeBot } from "./mock-codebot";

// Design preview: how messages between agents on different servers can look. Example names and texts only.

type Look = CrossServerLook | "today";

const SERVERS: Record<string, ReturnType<CrossServerSettings["server"]>> = {
  "h-studio": { name: "Studio PC", logoUrl: null, appearance: { shape: "hexagone", color: "#0f9d8a" }, online: true },
  "h-office": { name: "Office Mac", logoUrl: null, appearance: { shape: "triangle", color: "#e0721f" }, online: true },
  "h-long": {
    name: "Render workstation in the upstairs editing room (second floor)",
    logoUrl: null,
    appearance: { shape: "losange", color: "#d6336c" },
    online: false,
  },
};

function server(name: string) {
  return SERVERS[name]?.name ?? "Old laptop";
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
  options: { name?: string; replyTo?: string } = {},
): AgentMessage {
  const at = minute(time);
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
      targetDeliveries: [{ agentId: target, status: "completed" }],
      status: "completed",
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

const CHAT_WINDOW: NonNullable<Parameters<typeof PlatformProvider>[0]["chatWindow"]> = {
  serverId: "local",
  agentId: "chief",
};

function Chat(props: { look: Look; messages: AgentMessage[] }) {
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
          <ConversationView {...CONVERSATION_STORY_ARGS} agents={agents} messages={props.messages} />
        </PlatformProvider>
      </ConversationControllerProvider>
    </StoryAppProviders>
  );
}

function Preview(props: { look: Look; messages: AgentMessage[] }) {
  // The same see-through window as the app has with a picture behind the chat.
  setWindowGlass("backdrop", true);
  onCleanup(() => setWindowGlass("backdrop", false));
  const settings: CrossServerSettings | null =
    props.look === "today" ? null : { look: props.look, server: (id) => SERVERS[id] };
  return (
    <div
      class="app-window conversation-story-frame"
      style={{ display: "block", height: "100vh", position: "relative", isolation: "isolate" }}
    >
      <ChatBackdrop scene="snowfall" />
      <CrossServerPreview settings={settings}>
        <Chat look={props.look} messages={props.messages} />
      </CrossServerPreview>
    </div>
  );
}

const meta = {
  title: "Conversation/Cross server messages (design)",
  parameters: { layout: "fullscreen" },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

const story = (look: Look, messages = EXAMPLE): Story => ({
  render: () => <Preview look={look} messages={messages} />,
});

export const Today = story("today");
export const LineLabel = story("line");
export const SideBubble = story("bubble");
export const RouteCard = story("route");
export const TodayStates = story("today", STATES);
export const LineLabelStates = story("line", STATES);
export const SideBubbleStates = story("bubble", STATES);
export const RouteCardStates = story("route", STATES);
