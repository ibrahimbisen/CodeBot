import { describe, expect, test } from "vitest";
import { callsForUser, dockSeatState } from "./AgentDockHost";

describe("the agent dock and a muted chat", () => {
  test("the unread count of a muted chat neither counts nor calls the user", () => {
    expect(dockSeatState({ kind: "unread", count: 3 })).toEqual({ kind: "unread", count: 3 });
    expect(dockSeatState({ kind: "unread", count: 3, muted: true })).toBeNull();
    expect(callsForUser({ kind: "unread", count: 3 })).toBe(true);
    expect(callsForUser({ kind: "unread", count: 3, muted: true })).toBe(false);
  });

  test("a question of a muted chat still calls the user", () => {
    const question = { kind: "waiting", reason: "question", detail: "Which one?" } as const;
    expect(callsForUser(question)).toBe(true);
    expect(dockSeatState(question)?.kind).toBe("waiting");
  });
});
