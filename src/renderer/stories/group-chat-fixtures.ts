import {
  type ChannelAgentState,
  type ChannelMessage,
  type ChannelTask,
  channelRoutingConversationEventItemType,
} from "@codebot/contracts/ipc";
import type { MockChannelSeed } from "../src/preview/mock-channels";

const SELF = { kind: "member", id: "member-self", name: "Norbert" } as const;
const ALICE = { kind: "member", id: "member-alice", name: "Alice Chen" } as const;
const MAYA = { kind: "member", id: "member-maya", name: "Maya Singh" } as const;
const RESEARCH = { kind: "agent", id: "research", name: "Research" } as const;
const SALES = { kind: "agent", id: "sales", name: "Sales Outbound" } as const;

type Author = typeof SELF | typeof ALICE | typeof MAYA | typeof RESEARCH | typeof SALES;
type Line = [author: Author, text: string, minutesAgo: number];

function messagesOf(channelId: string, lines: Line[]): ChannelMessage[] {
  const now = Date.now();
  return lines.map(([author, text, minutesAgo], index) => {
    const id = `${channelId}-${index + 1}`;
    return {
      id,
      channelId,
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
      },
    };
  });
}

export const GROUP_CHAT_ID = "group-weekend";
export const EMPTY_GROUP_CHAT_ID = "group-empty";

export function groupChatSeeds(): MockChannelSeed[] {
  const at = new Date(Date.now() - 3 * 24 * 3_600_000).toISOString();
  return [
    {
      channel: {
        id: GROUP_CHAT_ID,
        name: "Weekend trip",
        title: "",
        instructions: "",
        members: [{ agentId: "research" }],
        leadAgentId: "research",
        archived: false,
        revision: 1,
        createdAt: at,
        talk: "people",
        agentsAnswer: "auto",
        people: [
          { memberId: "member-self", since: "start" },
          { memberId: "member-alice", since: "start" },
          { memberId: "member-maya", since: 4 },
        ],
      },
      unreadCount: 2,
      messages: messagesOf(GROUP_CHAT_ID, [
        [ALICE, "Did you see the forecast for Saturday?", 46],
        [ALICE, "It looks sunny until the evening.", 45],
        [SELF, "Nice. Then we can take the early train.", 41],
        [SELF, "I will book the seats tonight.", 40],
        [MAYA, "I am in. Can someone check the ticket prices?", 22],
        [SELF, "@Research can you compare the ticket prices for Saturday?", 20],
        [RESEARCH, "The 07:40 train is the cheapest: 18 euro each, 24 euro with a seat.", 18],
        [ALICE, "Perfect, thank you. I will take the seat option.", 6],
        [MAYA, "Same for me.", 3],
      ]),
    },
    {
      channel: {
        id: EMPTY_GROUP_CHAT_ID,
        name: "Alice Chen",
        title: "",
        instructions: "",
        members: [],
        leadAgentId: null,
        archived: false,
        revision: 1,
        createdAt: at,
        talk: "people",
        agentsAnswer: "auto",
        people: [
          { memberId: "member-self", since: "start" },
          { memberId: "member-alice", since: "start" },
        ],
      },
      messages: [],
    },
    {
      channel: {
        id: "channel-room",
        name: "Project room",
        title: "Quarterly launch",
        instructions: "Plan the launch post.",
        members: [{ agentId: "chief" }, { agentId: "research" }, { agentId: "sales" }],
        leadAgentId: "chief",
        archived: false,
        revision: 1,
        createdAt: at,
      },
      messages: messagesOf("channel-room", [
        [SELF, "Good. Start with the numbers.", 90],
        [SALES, "Last quarter closed 12% over plan.", 88],
      ]),
    },
  ];
}

export const ASKED_CHAT_ID = "group-asked";

function assigned(messages: ChannelMessage[], after: string, agents: readonly { id: string; name: string }[]) {
  const index = messages.findIndex((entry) => entry.message.text === after);
  const request = messages[index];
  if (!request) return messages;
  const lines = agents.map(({ id: agentId, name }): ChannelMessage => {
    const id = `${request.id}-${agentId}`;
    return {
      ...request,
      id,
      author: RESEARCH,
      message: {
        id,
        author: "system",
        itemType: channelRoutingConversationEventItemType("assigned", agentId),
        text: `Assigned to ${name}.`,
        createdAt: request.message.createdAt,
        status: "completed",
      },
    };
  });
  return [...messages.slice(0, index + 1), ...lines, ...messages.slice(index + 1)].map((entry, position) => ({
    ...entry,
    sequence: position + 1,
  }));
}

export function askedChatSeed(reader: "host" | "guest"): MockChannelSeed {
  const other = reader === "host" ? ALICE : SELF;
  const host = reader === "host" ? SELF : ALICE;
  const ask = "Introduce yourselves, please";
  const at = new Date(Date.now() - 3 * 3_600_000).toISOString();
  const messages = assigned(
    messagesOf(ASKED_CHAT_ID, [
      [other, "hello", 34],
      [other, "Can you see this?", 34],
      [other, "I am in the chat now", 33],
      [host, "Yes, I see it", 32],
      [host, "Welcome!", 32],
      [other, "So these are your agents? That is great. I have a few questions for them about the tender.", 31],
      [other, "hi", 30],
      [other, ask, 12],
      [RESEARCH, "I am Research. I find and check facts for the team.", 11],
    ]),
    ask,
    [RESEARCH, SALES, { id: "chief", name: "Chief of Staff" }],
  );
  const request = messages.find((entry) => entry.message.text === ask)?.id ?? "";
  const task = (id: string, ownerAgentId: string, state: ChannelTask["state"], error: string | null): ChannelTask => ({
    id,
    channelId: ASKED_CHAT_ID,
    parentTaskId: null,
    rootTaskId: id,
    ownerAgentId,
    requestMessageId: request,
    instruction: ask,
    attachmentDraftIds: [],
    expectedResult: "",
    sourceMessageIds: [request],
    dependencies: [],
    resources: [],
    state,
    revision: 0,
    assignmentCount: 0,
    error,
  });
  const reason = "The agent ended without an answer. Try again.";
  const agentStates: ChannelAgentState[] = [
    { taskId: "asked-2", agentId: "sales", name: SALES.name, state: "failed", reason, retry: true },
    { taskId: "asked-3", agentId: "chief", name: "Chief of Staff", state: "working" },
  ];
  return {
    channel: {
      id: ASKED_CHAT_ID,
      name: "Tender group",
      title: "",
      instructions: "",
      members: [{ agentId: "research" }, { agentId: "sales" }, { agentId: "chief" }],
      leadAgentId: "research",
      archived: false,
      revision: 1,
      createdAt: at,
      talk: "people",
      agentsAnswer: "auto",
      people: [
        { memberId: "member-self", since: "start" },
        { memberId: "member-alice", since: "start" },
      ],
    },
    messages,
    ...(reader === "host"
      ? {
          tasks: [
            task("asked-1", "research", "completed", null),
            task("asked-2", "sales", "failed", reason),
            task("asked-3", "chief", "running", null),
          ],
        }
      : { agentStates }),
  };
}
