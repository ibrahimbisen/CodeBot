import { CHAT_MUTE_CHOICES, untilTomorrow } from "@codebot/ui/features/sidebar/ChatMuteItems";
import { computeSidebarAgentStates, sidebarUnreadBadge } from "@codebot/ui/features/sidebar/sidebar-agent-states";
import { describe, expect, test } from "vitest";

describe("the mute of a chat in the sidebar", () => {
  const input = {
    agentIds: ["quiet", "loud", "asking"],
    activeTurns: {},
    queues: {},
    unreadReplies: { quiet: 3, loud: 2, asking: 4 },
    recentReplies: {},
    pendingPrompts: { asking: { type: "prompt", turnId: "t1", questions: [{ question: "Which one?" }] } as const },
    pendingApprovals: {},
    failedTurns: {},
  };

  test("the unread count of a muted chat is gray, and a question of it still shows", () => {
    const states = computeSidebarAgentStates({ ...input, mutedAgentIds: new Set(["quiet", "asking"]) });
    expect(states.quiet).toEqual({ kind: "unread", count: 3, muted: true });
    expect(states.loud).toEqual({ kind: "unread", count: 2 });
    expect(states.asking?.kind).toBe("waiting");
  });

  test("a chat that is not muted keeps its normal unread count", () => {
    expect(computeSidebarAgentStates(input).quiet).toEqual({ kind: "unread", count: 3 });
  });

  test("the unread count of a muted channel is gray, its question is not", () => {
    expect(sidebarUnreadBadge(5, undefined, true)).toEqual({ kind: "unread", count: 5, muted: true });
    expect(sidebarUnreadBadge(5)).toEqual({ kind: "unread", count: 5 });
    expect(sidebarUnreadBadge(0, undefined, true)).toBeUndefined();
    const wait = { kind: "waiting", reason: "question", detail: "Which one?" } as const;
    expect(sidebarUnreadBadge(5, wait, true)).toBe(wait);
  });

  test("the 3 choices end in 1 hour, tomorrow at 8:00, or never", () => {
    const now = new Date(2026, 11, 19, 14, 30).getTime();
    const ends = CHAT_MUTE_CHOICES.map((choice) => choice.until?.(now));
    expect(ends[0]).toBe(now + 3_600_000);
    expect(new Date(ends[1] ?? 0)).toEqual(new Date(2026, 11, 20, 8, 0));
    expect(ends[2]).toBeUndefined();
  });

  test("before 8:00 'until tomorrow' ends this morning, and at 7:59:30 it ends the next day", () => {
    expect(new Date(untilTomorrow(new Date(2026, 11, 19, 2, 0)))).toEqual(new Date(2026, 11, 19, 8, 0));
    expect(new Date(untilTomorrow(new Date(2026, 11, 19, 7, 59, 30)))).toEqual(new Date(2026, 11, 20, 8, 0));
  });
});
