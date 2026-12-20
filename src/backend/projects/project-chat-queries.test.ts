import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { CodeBotDatabase } from "../codebot-database";
import { runCauseEffect } from "../effect-boundary";
import { ProjectChatQueries, searchReadable } from "./project-chat-queries";

const cleanups: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0)) await cleanup();
});

async function queriesWithChats(count: number) {
  const folder = await mkdtemp(join(tmpdir(), "project-chat-queries-"));
  const database = new CodeBotDatabase(folder);
  await runCauseEffect(database.initialize());
  cleanups.push(async () => {
    database.close();
    await rm(folder, { recursive: true, force: true });
  });
  database.connection.exec("PRAGMA foreign_keys = OFF");
  const insert = database.connection.prepare(
    `INSERT INTO projection_agent_threads
       (thread_id, agent_id, legacy_task_id, origin, title, title_source, created_at, updated_at, last_event_sequence)
     VALUES (?, 'a1', ?, 'user', ?, 'auto', ?, ?, 0)`,
  );
  for (let n = 0; n < count; n++) {
    const stamp = new Date(2026, 0, 1, 0, 0, n).toISOString();
    insert.run(`thread-${n}`, `task-${n}`, `Plan ${n}`, stamp, stamp);
  }
  return new ProjectChatQueries({ database });
}

describe("ProjectChatQueries readable chats", () => {
  it("pages only chats that the filter accepts and ends with no cursor on the last page", async () => {
    const queries = await queriesWithChats(450);
    const readable = (row: { taskId: string }) => Number(row.taskId.slice(5)) % 100 === 0;
    const seen: string[] = [];
    let cursor: string | undefined;
    let pages = 0;
    for (;;) {
      const page = queries.pageReadable(["a1"], "include", cursor, 2, readable);
      pages += 1;
      seen.push(...page.rows.map((row) => row.taskId));
      if (page.nextCursor === null) break;
      cursor = page.nextCursor;
    }
    expect(seen.sort()).toEqual(["task-0", "task-100", "task-200", "task-300", "task-400"]);
    expect(pages).toBe(3);
  });

  it("answers nothing, and no cursor, when no chat is readable", async () => {
    const queries = await queriesWithChats(30);
    expect(queries.pageReadable(["a1"], "include", undefined, 5, () => false)).toEqual({ rows: [], nextCursor: null });
  });

  it("lists every chat of the agents", async () => {
    const queries = await queriesWithChats(450);
    expect(queries.allRows(["a1"])).toHaveLength(450);
  });

  it("searches only readable chats", async () => {
    const queries = await queriesWithChats(450);
    const readable = (row: { taskId: string }) => row.taskId === "task-7" || row.taskId === "task-300";
    const first = searchReadable(queries, ["a1"], "plan", undefined, 1, readable);
    expect(first.matches.map((match) => match.row.taskId)).toHaveLength(1);
    const second = searchReadable(queries, ["a1"], "plan", first.nextCursor ?? undefined, 1, readable);
    expect([...first.matches, ...second.matches].map((match) => match.row.taskId).sort()).toEqual([
      "task-300",
      "task-7",
    ]);
    expect(second.nextCursor).toBeNull();
  });
});
