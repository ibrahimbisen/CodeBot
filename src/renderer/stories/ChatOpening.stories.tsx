import type { AgentMessage } from "@codebot/ui/data";
import { createSignal, For, Show } from "solid-js";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { StoryChannelConversation } from "./channel-story-support";
import { StoryConversation } from "./conversation-story-support";
import { requireFixture, STORY_AGENTS } from "./fixtures";

const pictureUrl = new URL("../src/assets/codebot-logo-production.png", import.meta.url).href;

interface StoryChat {
  id: string;
  name: string;
  agentIndex: number;
  rows: number;
  unreadRows: number;
}

const CHATS: StoryChat[] = [
  { id: "long", name: "Long chat", agentIndex: 0, rows: 160, unreadRows: 0 },
  { id: "other", name: "Other chat", agentIndex: 1, rows: 120, unreadRows: 0 },
  { id: "unread", name: "Unread chat", agentIndex: 2, rows: 140, unreadRows: 30 },
  { id: "short", name: "Short unread chat", agentIndex: 3, rows: 30, unreadRows: 12 },
  { id: "small", name: "Small unread chat", agentIndex: 0, rows: 3, unreadRows: 2 },
];

function chatRow(chat: StoryChat, index: number): AgentMessage {
  const id = `${chat.id}-row-${index + 1}`;
  const createdAt = new Date(2026, 8, 1 + Math.floor(index / 40), 9, index % 40).toISOString();
  const base = { id, time: "10:00", createdAt } as const;
  if (index % 4 === 0)
    return { ...base, author: "you", body: `Can you check step ${index + 1} of the plan?`, kind: "text" };
  if (index % 9 === 5)
    return {
      ...base,
      author: "agent",
      senderAgentId: STORY_AGENTS[chat.agentIndex % 3]?.id,
      body: `This is the picture of step ${index + 1}.\n\n![Step ${index + 1}](${pictureUrl}?chat-opening=${id})`,
      kind: "text",
    };
  if (index % 9 === 2)
    return {
      ...base,
      author: "agent",
      body: "",
      kind: "thinking",
      turnId: `${id}-turn`,
      items: [`Read the notes of step ${index + 1}`, "Ran the checks", "Compared the numbers with the plan"],
    };
  if (index % 9 === 3)
    return {
      ...base,
      author: "agent",
      senderAgentId: STORY_AGENTS[chat.agentIndex % 3]?.id,
      body: `Two helpers checked step ${index + 1}.`,
      kind: "text",
      subagents: ["Check the owners", "Check the dates"].map((title, at) => ({
        id: `${id}-helper-${at}`,
        title,
        agentType: "Explore",
        prompt: title,
        status: "completed",
        startedAt: createdAt,
        endedAt: createdAt,
        steps: [{ id: `${id}-helper-${at}-step`, kind: "tool", text: "Read plan.md" }],
        error: null,
      })),
    };
  if (index % 9 === 7)
    return {
      ...base,
      author: "agent",
      senderAgentId: STORY_AGENTS[chat.agentIndex % 3]?.id,
      body: [
        `Step ${index + 1} has these parts:`,
        "",
        "| Part | Owner | State |",
        "| --- | --- | --- |",
        "| Notes | Avery | Done |",
        "| Numbers | Sam | Open |",
        "",
        "```ts",
        "const total = parts.reduce((sum, part) => sum + part.cost, 0);",
        "console.log(total);",
        "```",
      ].join("\n"),
      kind: "text",
    };
  return {
    ...base,
    author: "agent",
    senderAgentId: STORY_AGENTS[chat.agentIndex % 3]?.id,
    body: `I checked step ${index + 1}. ${"The owner, the date and the open risk are in the plan now. ".repeat(1 + (index % 5))}`,
    kind: "text",
  };
}

const chatRows = (chat: StoryChat, rows = chat.rows) =>
  Array.from({ length: rows }, (_, index) => chatRow(chat, index));

interface ChatOpeningProps {
  group?: boolean;
  slow?: boolean;
}

interface LoadedChat {
  messages: AgentMessage[];
  unreadCount: number;
  firstUnreadMessageId: string | null;
}

function ChatOpening(props: ChatOpeningProps) {
  const [openId, setOpenId] = createSignal<string | null>(null);
  const [paneOpen, setPaneOpen] = createSignal(true);
  const [loadedChats, setLoadedChats] = createSignal<Record<string, LoadedChat>>({});
  const chat = () => CHATS.find((candidate) => candidate.id === openId());
  const loaded = () => loadedChats()[openId() ?? ""];
  const waiting = () => openId() !== null && !loaded();

  const deliver = (id: string, extraRows = 0) => {
    const source = requireFixture(
      CHATS.find((candidate) => candidate.id === id),
      "Story chat",
    );
    const messages = chatRows(source, source.rows + extraRows);
    const before = loadedChats()[id];
    setLoadedChats((current) => ({
      ...current,
      [id]: {
        messages,
        unreadCount: before ? before.unreadCount : source.unreadRows,
        firstUnreadMessageId: before
          ? before.firstUnreadMessageId
          : source.unreadRows > 0
            ? `${id}-row-${source.rows - source.unreadRows + 1}`
            : null,
      },
    }));
  };
  const open = (id: string) => {
    setOpenId(id);
    if (!props.slow && !loadedChats()[id]) setTimeout(() => deliver(id), 0);
  };
  const deliverNext = (inBackground: boolean) => {
    const source = chat();
    const current = loaded();
    if (!source || !current) return;
    const messages = chatRows(source, current.messages.length + 1);
    const unread = inBackground
      ? {
          unreadCount: current.unreadCount + 1,
          firstUnreadMessageId: current.firstUnreadMessageId ?? messages.at(-1)?.id ?? null,
        }
      : { unreadCount: 0, firstUnreadMessageId: null };
    setLoadedChats((all) => ({ ...all, [source.id]: { messages, ...unread } }));
  };
  const markRead = async () => {
    const id = openId();
    const current = id ? loadedChats()[id] : undefined;
    if (!id || !current) return;
    setLoadedChats((all) => ({ ...all, [id]: { ...current, unreadCount: 0, firstUnreadMessageId: null } }));
  };

  return (
    <div style={{ display: "flex", "flex-direction": "column", height: "100vh" }}>
      <div style={{ display: "flex", "flex-wrap": "wrap", gap: "8px", padding: "4px" }}>
        <For each={CHATS}>
          {(candidate) => (
            <button type="button" onClick={() => open(candidate.id)}>
              Open {candidate.name}
            </button>
          )}
        </For>
        <button type="button" disabled={!waiting()} onClick={() => deliver(openId() ?? "")}>
          Deliver the messages
        </button>
        <button type="button" disabled={!loaded()} onClick={() => deliver(openId() ?? "", 2)}>
          Deliver the live page
        </button>
        <button type="button" disabled={!loaded()} onClick={() => void markRead()}>
          Read the chat
        </button>
        <button type="button" disabled={!loaded()} onClick={() => deliverNext(false)}>
          Deliver a message
        </button>
        <button type="button" disabled={!loaded()} onClick={() => deliverNext(true)}>
          Deliver a message in the background
        </button>
        <button type="button" onClick={() => setPaneOpen((shown) => !shown)}>
          {paneOpen() ? "Go to another page" : "Come back to the chat"}
        </button>
        <button type="button" onClick={() => setLoadedChats({})}>
          Forget the chats
        </button>
        <output>{openId() ? `${openId()}:${loaded() ? "loaded" : "waiting"}` : "none"}</output>
      </div>
      <div style={{ flex: "1", "min-height": "0" }}>
        <Show
          when={props.group || !paneOpen()}
          fallback={
            <StoryConversation
              agent={STORY_AGENTS[chat()?.agentIndex ?? 0]}
              messages={loaded()?.messages ?? []}
              loaded={Boolean(loaded())}
              unreadCount={loaded()?.unreadCount ?? 0}
              firstUnreadMessageId={loaded()?.firstUnreadMessageId ?? null}
              onMarkRead={markRead}
            />
          }
        >
          <Show when={paneOpen() && openId()} keyed>
            {(id) => (
              <StoryChannelConversation
                name={CHATS.find((candidate) => candidate.id === id)?.name ?? ""}
                messages={loaded()?.messages ?? []}
                loaded={Boolean(loaded())}
                unreadCount={loaded()?.unreadCount ?? 0}
                firstUnreadMessageId={loaded()?.firstUnreadMessageId ?? null}
              />
            )}
          </Show>
        </Show>
      </div>
    </div>
  );
}

const meta = {
  title: "Conversation/Chat opening",
  component: ChatOpening,
  parameters: { layout: "fullscreen" },
} satisfies Meta<typeof ChatOpening>;

export default meta;
type Story = StoryObj<typeof meta>;

export const AgentChats: Story = {};
export const AgentChatsOnSlowHost: Story = { args: { slow: true } };
export const GroupChats: Story = { args: { group: true } };
export const GroupChatsOnSlowHost: Story = { args: { group: true, slow: true } };
