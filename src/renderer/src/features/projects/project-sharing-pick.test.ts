import type { ProjectShareChat } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import {
  ARCHIVED_GROUP_KEY,
  buildPickRows,
  chatsOfSelection,
  emptySelection,
  isPicked,
  pickedCount,
  selectionOf,
  toggleChats,
} from "./project-sharing-pick";

function chat(agentId: string, taskId: string | null, title: string, archived = false): ProjectShareChat {
  return {
    agentId,
    taskId,
    title,
    updatedAt: null,
    archived,
    origin: taskId === null ? "main" : "user",
    startedBy: [],
  };
}

const CHATS = [
  chat("a1", null, ""),
  chat("a1", "t1", "Fix login bug"),
  chat("a1", "t2", "Tax notes"),
  chat("a2", null, ""),
  chat("a2", "t3", "Deploy plan"),
  chat("a2", "t4", "Old idea", true),
];
const NAMES = new Map([
  ["a1", "Atlas"],
  ["a2", "Scout"],
]);
const context = {
  agentNames: NAMES,
  folded: new Set([ARCHIVED_GROUP_KEY]),
  query: "",
  startedOf: (row: ProjectShareChat) => row.startedBy,
};

describe("project sharing chat rows", () => {
  it("groups by agent and keeps archived chats in a folded group", () => {
    const rows = buildPickRows(CHATS, emptySelection(), context);
    expect(rows.map((row) => row.kind)).toEqual(["agent", "chat", "chat", "chat", "agent", "chat", "chat", "archived"]);
  });

  it("opens the archived group", () => {
    const rows = buildPickRows(CHATS, emptySelection(), { ...context, folded: new Set() });
    expect(rows.at(-1)).toMatchObject({ kind: "chat" });
  });

  it("folds an agent", () => {
    const rows = buildPickRows(CHATS, emptySelection(), { ...context, folded: new Set(["a1", ARCHIVED_GROUP_KEY]) });
    expect(rows.filter((row) => row.kind === "chat")).toHaveLength(2);
  });

  it("filters by title and does not touch the picks", () => {
    const selection = toggleChats(emptySelection(), [chatAt(1)], true);
    const rows = buildPickRows(CHATS, selection, { ...context, query: "deploy" });
    expect(rows.filter((row) => row.kind === "chat")).toHaveLength(1);
    expect(isPicked(selection, chatAt(1))).toBe(true);
  });

  it("leaves out chats that people without a row started", () => {
    const started = [{ ...chat("a1", "t9", "Cy chat"), startedBy: ["cy"] }];
    const rows = buildPickRows([...CHATS, ...started], emptySelection(), {
      ...context,
      excludeStartedBy: new Set(["cy"]),
    });
    expect(rows.some((row) => row.kind === "chat" && row.chat.taskId === "t9")).toBe(false);
  });
});

function chatAt(index: number): ProjectShareChat {
  const chat = CHATS[index];
  if (!chat) throw new Error("No chat");
  return chat;
}

describe("project sharing selection", () => {
  it("turns ticks into main and task ids", () => {
    const picked = toggleChats(emptySelection(), [chatAt(0), chatAt(1)], true);
    expect(chatsOfSelection(picked)).toEqual({ all: false, main: ["a1"], tasks: ["t1"] });
    expect(pickedCount(picked)).toBe(2);
    expect(pickedCount(selectionOf({ all: false, main: ["a1"], tasks: ["t1", "t2"] }))).toBe(3);
  });

  it("clears ticks", () => {
    const picked = toggleChats(emptySelection(), CHATS, true);
    expect(pickedCount(toggleChats(picked, CHATS, false))).toBe(0);
  });

  it("stops at the room that is left", () => {
    expect(pickedCount(toggleChats(emptySelection(), CHATS, true, 3))).toBe(3);
  });
});
