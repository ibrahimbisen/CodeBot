import type { ChannelMessage } from "@codebot/contracts/ipc";
import type { MockChannelSeed } from "../src/preview/mock-channels";

const SELF = { kind: "member", id: "member-self", name: "Norbert" } as const;
const ALICE = { kind: "member", id: "member-alice", name: "Alice Chen" } as const;
const MAYA = { kind: "member", id: "member-maya", name: "Maya Singh" } as const;
const RESEARCH = { kind: "agent", id: "research", name: "Research" } as const;
const SALES = { kind: "agent", id: "sales", name: "Sales Outbound" } as const;

type Line = [
  author: typeof SELF | typeof ALICE | typeof MAYA | typeof RESEARCH | typeof SALES,
  text: string,
  minutesAgo: number,
];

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
