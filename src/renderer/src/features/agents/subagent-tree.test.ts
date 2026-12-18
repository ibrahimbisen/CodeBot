import { type ConversationSubagent, clampConversationSubagents, isConversationSubagents } from "@codebot/contracts/ipc";
import {
  branchRuns,
  buildSubagentTree,
  descendantsOf,
  subagentModelName,
} from "@codebot/ui/features/agents/subagent-tree";
import { describe, expect, it } from "vitest";

function card(id: string, parentId?: string, status: ConversationSubagent["status"] = "running"): ConversationSubagent {
  return {
    id,
    title: id,
    agentType: null,
    prompt: null,
    status,
    startedAt: "2026-12-18T10:00:00.000Z",
    endedAt: null,
    steps: [],
    error: null,
    ...(parentId ? { parentId } : {}),
  };
}

describe("buildSubagentTree", () => {
  it("nests helpers to any depth and keeps the order", () => {
    const tree = buildSubagentTree([card("a"), card("b", "a"), card("c", "b"), card("d"), card("e", "a")]);
    expect(tree.map((node) => node.subagent.id)).toEqual(["a", "d"]);
    expect(tree[0]?.children.map((node) => node.subagent.id)).toEqual(["b", "e"]);
    expect(tree[0]?.children[0]?.children[0]?.level).toBe(3);
    expect((tree[0] ? descendantsOf(tree[0]) : []).map((subagent) => subagent.id)).toEqual(["b", "c", "e"]);
  });

  it("shows a card flat when its parent is missing or the parents form a loop", () => {
    expect(
      buildSubagentTree([card("a", "gone"), card("b", "c"), card("c", "b")]).map((node) => node.subagent.id),
    ).toEqual(["a", "b", "c"]);
  });

  it("opens a branch that works and folds a finished one", () => {
    const [done, working] = buildSubagentTree([
      card("a", undefined, "completed"),
      card("b", "a", "failed"),
      card("c", undefined, "completed"),
      card("d", "c", "running"),
    ]);
    expect([done, working].map((node) => (node ? branchRuns(node) : null))).toEqual([false, true]);
  });
});

describe("subagentModelName", () => {
  it("writes the name of a Claude model and leaves another name as it is", () => {
    expect(subagentModelName("claude-haiku-5-5")).toBe("Haiku 5.5");
    expect(subagentModelName("claude-opus-5-5-20261201")).toBe("Opus 5.5");
    expect(subagentModelName("claude-sonnet-5")).toBe("Sonnet 5");
    expect(subagentModelName("gpt-5.1")).toBe("gpt-5.1");
    expect(subagentModelName(undefined)).toBeNull();
  });
});

describe("the subagent contract", () => {
  it("keeps parentId and model, drops a card as its own parent, and accepts a card without them", () => {
    const list = [card("a"), { ...card("b", "a"), model: "claude-haiku-5-5" }, card("c", "c")];
    expect(isConversationSubagents(list)).toBe(true);
    const clamped = clampConversationSubagents(list);
    expect(clamped?.[0]).not.toHaveProperty("parentId");
    expect(clamped?.[1]).toMatchObject({ parentId: "a", model: "claude-haiku-5-5" });
    expect(clamped?.[2]).not.toHaveProperty("parentId");
  });
});
