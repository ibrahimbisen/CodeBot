import type { AgentTask, ConversationMessage, ConversationSnapshot, QueueDelivery } from "@codebot/contracts/ipc";
import type { MockCodeBotOptions } from "../src/preview/mock-codebot";

export const AGENT_ID = "chief";
export const TABS_KEY = "codebot:thread-tabs:v1";

function message(id: string, author: "user" | "assistant", text: string, createdAt: string): ConversationMessage {
  return { id, author, source: author, text, createdAt, status: "completed" };
}

function thread(id: string, title: string, updatedAt: string, fields: Partial<AgentTask> = {}): AgentTask {
  return {
    id,
    agentId: AGENT_ID,
    threadId: `thread-${id}`,
    origin: "user",
    title,
    state: "idle",
    outcome: "completed",
    hold: null,
    activeTurnId: null,
    progress: null,
    error: null,
    queuedMessages: [],
    createdAt: updatedAt,
    updatedAt,
    closedAt: null,
    ...fields,
  };
}

const PRICING = thread("pricing", "Pricing page copy", "2026-08-19T09:58:00.000Z");

const PRICING_SHORT = thread("pricing-short", "Pricing page copy #2", "2026-08-19T10:04:00.000Z", {
  branch: {
    sourceTaskId: PRICING.id,
    sourceTitle: PRICING.title,
    sourceMessageId: "pricing-2",
    throughMessageId: "pricing-short-2",
  },
});

const PRICING_ORPHAN = thread("pricing-orphan", "Pricing FAQ", "2026-08-19T08:20:00.000Z", {
  branch: {
    sourceTaskId: "deleted-thread",
    sourceTitle: null,
    sourceMessageId: "deleted-2",
    throughMessageId: "pricing-orphan-2",
  },
});

const THREADS: AgentTask[] = [
  PRICING_SHORT,
  PRICING,
  thread("pricing-long", "Pricing page copy #3", "2026-08-19T10:01:00.000Z", {
    branch: {
      sourceTaskId: PRICING.id,
      sourceTitle: PRICING.title,
      sourceMessageId: "pricing-2",
      throughMessageId: "pricing-long-2",
    },
  }),
  thread("pricing-short-alt", "Pricing page copy #4", "2026-08-19T10:06:00.000Z", {
    branch: {
      sourceTaskId: PRICING_SHORT.id,
      sourceTitle: PRICING_SHORT.title,
      sourceMessageId: "pricing-short-2",
      throughMessageId: "pricing-short-alt-2",
    },
  }),
  thread("competitors", "Competitor scan", "2026-08-19T09:50:00.000Z", {
    state: "running",
    outcome: null,
    activeTurnId: "turn-competitors",
    progress: "Reading three pricing pages",
  }),
  thread("release", "Release notes draft", "2026-08-19T09:40:00.000Z", {
    outcome: "failed",
    error: "The provider stopped the turn: usage limit reached.",
  }),
  thread("links", "Check broken links", "2026-08-19T09:30:00.000Z", {
    origin: "agent",
    state: "queued",
    outcome: null,
    hold: "task-limit",
    queuedMessages: [
      { deliveryId: "links-1", text: "Check every link on the docs site.", createdAt: "2026-08-19T09:30:00.000Z" },
    ],
  }),
  PRICING_ORPHAN,
  thread("onboarding", "Old onboarding copy", "2026-08-18T16:00:00.000Z", {
    state: "closed",
    closedAt: "2026-08-18T17:00:00.000Z",
  }),
];

function snapshot(task: AgentTask, messages: ConversationMessage[]): ConversationSnapshot {
  return { agentId: AGENT_ID, threadId: task.threadId, activeTurnId: task.activeTurnId, revision: 1, messages };
}

export const THREAD_OPTIONS: MockCodeBotOptions = {
  tasks: { [AGENT_ID]: THREADS },
  runtimeSnapshot: {
    threadContextStates: [
      {
        agentId: AGENT_ID,
        threadId: PRICING.threadId,
        usage: { usedTokens: 148_000, windowTokens: 258_000, autoCompactAt: 0.8, nativeManaged: false },
        compaction: null,
      },
    ],
    agents: [],
    activeTurns: [],
    work: [],
    latestMessages: [],
    attentionComplete: true,
    pendingPrompts: [],
    pendingApprovals: [],
    pendingBrowserTakeovers: [],
    failedTurns: [],
  },
  taskConversations: {
    pricing: snapshot(PRICING, [
      message(
        "pricing-1",
        "user",
        "Write two headline options for the pricing page. Keep them under eight words.",
        "2026-08-19T09:55:00.000Z",
      ),
      message(
        "pricing-2",
        "assistant",
        "Two headline options are in `pricing.md`:\n\n1. **Your team of agents, on your computer.**\n2. **Hire agents. Keep your data.**",
        "2026-08-19T09:58:00.000Z",
      ),
    ]),
    "pricing-short": snapshot(PRICING_SHORT, [
      message(
        "pricing-short-1",
        "user",
        "Write two headline options for the pricing page. Keep them under eight words.",
        "2026-08-19T09:55:00.000Z",
      ),
      message(
        "pricing-short-2",
        "assistant",
        "Two headline options are in `pricing.md`:\n\n1. **Your team of agents, on your computer.**\n2. **Hire agents. Keep your data.**",
        "2026-08-19T09:58:00.000Z",
      ),
      message("pricing-short-3", "user", "Make the second one shorter.", "2026-08-19T10:03:00.000Z"),
      message("pricing-short-4", "assistant", "**Agents that keep your data.**", "2026-08-19T10:04:00.000Z"),
    ]),
    "pricing-orphan": snapshot(PRICING_ORPHAN, [
      message("pricing-orphan-1", "user", "List the questions people ask about pricing.", "2026-08-19T08:10:00.000Z"),
      message(
        "pricing-orphan-2",
        "assistant",
        "The top three: can I pay yearly, what counts as a member, and can I move my license.",
        "2026-08-19T08:12:00.000Z",
      ),
      message("pricing-orphan-3", "user", "Answer each in one sentence.", "2026-08-19T08:18:00.000Z"),
      message(
        "pricing-orphan-4",
        "assistant",
        "Yes, with the yearly switch. A member is a person who signs in. Yes, from Settings.",
        "2026-08-19T08:20:00.000Z",
      ),
    ]),
  },
};

const COMPETITORS = requireThread("competitors");

function requireThread(id: string): AgentTask {
  const task = THREADS.find((candidate) => candidate.id === id);
  if (!task) throw new Error(`No thread fixture: ${id}`);
  return task;
}

function queued(id: string, position: number, text: string): QueueDelivery {
  return {
    id,
    messageId: `message-${id}`,
    recipientAgentId: AGENT_ID,
    sender: { kind: "user" },
    text,
    attachments: [],
    replyToMessageId: null,
    status: "queued",
    position,
    turnId: null,
    error: null,
    createdAt: "2026-08-19T10:01:00.000Z",
    expectsReply: false,
  };
}

export const THREAD_QUEUE_OPTIONS: MockCodeBotOptions = {
  ...THREAD_OPTIONS,
  tasks: {
    [AGENT_ID]: THREADS.map((task) =>
      task.id === COMPETITORS.id
        ? {
            ...task,
            queue: [
              queued("competitors-queue-1", 1, "Also add the two newest competitors."),
              queued("competitors-queue-2", 2, "Keep the summary under one page."),
            ],
          }
        : task,
    ),
  },
  taskConversations: {
    ...THREAD_OPTIONS.taskConversations,
    competitors: snapshot(COMPETITORS, [
      message(
        "competitors-queue-message-1",
        "user",
        "Compare the pricing pages of our three closest competitors.",
        "2026-08-19T09:50:00.000Z",
      ),
      message(
        "competitors-queue-message-2",
        "assistant",
        "I have the first two pages. The third one loads its prices late, so I read it again.",
        "2026-08-19T09:56:00.000Z",
      ),
    ]),
  },
};

const COMPETITORS_DONE = thread("competitors", "Competitor scan", "2026-08-19T10:07:00.000Z");

export const UNREAD_OPTIONS: MockCodeBotOptions = {
  ...THREAD_OPTIONS,
  tasks: { [AGENT_ID]: THREADS.map((task) => (task.id === COMPETITORS_DONE.id ? COMPETITORS_DONE : task)) },
  taskConversations: {
    ...THREAD_OPTIONS.taskConversations,
    competitors: snapshot(COMPETITORS_DONE, [
      message(
        "competitors-1",
        "user",
        "Compare the pricing pages of our three closest competitors.",
        "2026-08-19T09:50:00.000Z",
      ),
      message(
        "competitors-2",
        "assistant",
        "All three charge per seat. Only one has a free plan, and none keeps data on the computer. The table is in `competitors.md`.",
        "2026-08-19T10:07:00.000Z",
      ),
    ]),
  },
  taskUnread: { pricing: 1, competitors: 1, "pricing-orphan": 2 },
};

const LONG_THREAD = thread("long", "Long plan review", "2026-08-19T10:10:00.000Z");

function longMessages(prefix: string, count: number): ConversationMessage[] {
  return Array.from({ length: count }, (_, index) => {
    const createdAt = new Date(Date.UTC(2026, 7, 10 + Math.floor(index / 30), 9, index % 30)).toISOString();
    const base = message(
      `${prefix}-${index + 1}`,
      index % 4 === 0 ? "user" : "assistant",
      index % 4 === 0
        ? `Can you check step ${index + 1} of the plan?`
        : `I checked step ${index + 1}. ${"The owner, the date and the open risk are in the plan now. ".repeat(1 + (index % 5))}`,
      createdAt,
    );
    if (index % 9 !== 3) return base;
    return {
      ...base,
      subagents: ["Check the owners", "Check the dates"].map((title, at) => ({
        id: `${prefix}-${index + 1}-helper-${at}`,
        title,
        agentType: "Explore",
        prompt: title,
        status: "completed",
        startedAt: createdAt,
        endedAt: createdAt,
        steps: [{ id: `${prefix}-${index + 1}-helper-${at}-step`, kind: "tool", text: "Read plan.md" }],
        error: null,
      })),
    };
  });
}

const LONG_CHAT_ROWS = 140;

export const LONG_CHAT_OPTIONS: MockCodeBotOptions = {
  ...THREAD_OPTIONS,
  tasks: { [AGENT_ID]: [LONG_THREAD, ...THREADS] },
  snapshots: {
    [AGENT_ID]: {
      agentId: AGENT_ID,
      threadId: "thread-chief",
      activeTurnId: null,
      revision: 1,
      messages: longMessages("long-chat", LONG_CHAT_ROWS),
    },
  },
  taskConversations: {
    ...THREAD_OPTIONS.taskConversations,
    long: snapshot(LONG_THREAD, longMessages("long-thread", 90)),
  },
};

export const LONG_UNREAD_CHAT_OPTIONS: MockCodeBotOptions = {
  ...LONG_CHAT_OPTIONS,
  conversationReads: {
    [AGENT_ID]: {
      unreadCount: 30,
      firstUnreadMessageId: `long-chat-${LONG_CHAT_ROWS - 29}`,
      throughMessageId: `long-chat-${LONG_CHAT_ROWS - 30}`,
    },
  },
};
