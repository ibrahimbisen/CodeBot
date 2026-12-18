// @vitest-environment node
// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: replies are plain JSON; test snapshots are partial.
// biome-ignore-all lint/plugin: results cross the bridge as generic JSON.
// QA (worker QA-BD): the synchronous bridge to `codebot-main-db` (`db-sync.ts` + `crates/db/src/bin/main_db.rs`) under
// inputs and failures that the TypeScript-only path handles. Each "QA bug #n" test was a tracked bug (see
// 69bec9a41:docs/rust-migration/status/qa-browser-db.md), fixed by REV-BD: it asserts the TS behaviour. Skipped when the helper is
// not built.
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import type { ConversationMessage, ConversationSnapshot } from "@codebot/contracts/ipc";
import { Effect } from "effect";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import { DeltaBuffer } from "../../backend/agent/delta-buffer";
import { BrowserProfileStore } from "../../backend/browser-profiles/browser-profile-store";
import { CodeBotDatabase } from "../../backend/codebot-database";
import { setBrowserRust } from "../../backend/database/browser-route";
import { setThreadsRust } from "../../backend/database/threads-route";
import { createSyncRustDb, resolveMainDbBinary, type SyncRustDb } from "./db-sync";

vi.mock("node:crypto", async (importOriginal) => {
  const original = await importOriginal<typeof import("node:crypto")>();
  let counter = 0;
  return { ...original, randomUUID: () => `uuid-${String(++counter).padStart(6, "0")}` };
});

const binary = resolveMainDbBinary();
const AT = "2026-10-01T09:00:00.000Z";

describe.skipIf(!existsSync(binary))("QA: main-db sync bridge transport", () => {
  const dirs: string[] = [];
  const helpers: SyncRustDb[] = [];
  const databases: CodeBotDatabase[] = [];

  const newDir = () => {
    const dir = mkdtempSync(join(tmpdir(), "codebot-qa-transport-"));
    dirs.push(dir);
    return dir;
  };

  function startHelper(dir: string, env: Record<string, string>, timeoutMs?: number, program = binary): SyncRustDb {
    const helper = createSyncRustDb({
      binary: program,
      env: { CODEBOT_USER_DATA: dir, ...env },
      ...(timeoutMs === undefined ? {} : { timeoutMs }),
    });
    helpers.push(helper);
    helper.call("db:init", { userData: dir, appVersion: "test" });
    return helper;
  }

  async function openTs(dir: string): Promise<CodeBotDatabase> {
    const database = new CodeBotDatabase(dir);
    await Effect.runPromise(database.initialize());
    databases.push(database);
    return database;
  }

  afterEach(() => {
    setBrowserRust(null);
    setThreadsRust(null);
  });

  afterAll(() => {
    for (const database of databases) {
      try {
        database.close();
      } catch {}
    }
    for (const helper of helpers) helper.close();
    for (const dir of dirs) rmSync(dir, { recursive: true, force: true });
  });

  // A JS string cut in the middle of an emoji (`text.slice(0, n)`) holds a lone surrogate. `node:sqlite` stores it as
  // U+FFFD; `JSON.stringify` sends it as `\ud83d`, which serde_json refuses, and `main_db.rs` skips a line it cannot
  // parse without answering, so the caller blocks in `Atomics.wait` for the whole timeout (60 s by default).
  const LONE = "Cut emoji \uD83D";

  async function loneSurrogateRoundTrip(timeoutMs: number): Promise<{ ts: string[]; rust: string[] }> {
    const ts = await openTs(newDir());
    setBrowserRust(null);
    new BrowserProfileStore(ts).create(LONE, 0);
    const tsNames = new BrowserProfileStore(ts).list().map((profile) => profile.name);

    const dir = newDir();
    const helper = startHelper(dir, { CODEBOT_RUST_DB_BROWSER: "1" }, timeoutMs);
    const rs = await openTs(dir);
    setBrowserRust({ call: (method, params) => helper.call(method, params) });
    const store = new BrowserProfileStore(rs);
    store.create(LONE, 0);
    return { ts: tsNames, rust: store.list().map((profile) => profile.name) };
  }

  it("QA bug #1 (fixed): a lone surrogate in a parameter is stored as U+FFFD, as on the TS path", async () => {
    const { ts, rust } = await loneSurrogateRoundTrip(3_000);
    expect(rust).toEqual(ts);
  });

  // `db-sync.ts` hands the worker's next reply line to whoever waits, without comparing its `id`. A helper that answers a
  // call after `timeoutMs` (a write waiting on a lock, a long query) therefore answers the NEXT call. To fix the order of
  // events, a stand-in helper (a Node script, POSIX only) answers each request after `params.delayMs`: call 1 (3 s) times
  // out at 2 s, call 2 (3 s) starts right after and waits until 4 s, and the late reply of call 1 comes at 3 s.
  // With the real helper the same happens (a write held up by another connection's lock past the timeout); there the two
  // late replies can also arrive together, and the second then overwrites the first in the shared buffer before the
  // caller reads it, so which reply the caller gets depends on timing.
  describe.skipIf(process.platform === "win32")("late replies (stand-in helper)", () => {
    function lateHelper(): SyncRustDb {
      const dir = newDir();
      const script = join(dir, "late-helper.js");
      writeFileSync(
        script,
        `#!${process.execPath}
const { createInterface } = require("node:readline");
createInterface({ input: process.stdin }).on("line", (line) => {
  const request = JSON.parse(line);
  const reply = JSON.stringify({ id: request.id, ok: { echo: request.method } });
  setTimeout(() => process.stdout.write(reply + "\\n"), request.params?.delayMs ?? 0);
});
`,
      );
      chmodSync(script, 0o755);
      const helper = createSyncRustDb({ binary: script, timeoutMs: 2_000 });
      helpers.push(helper);
      return helper;
    }

    function lateReply(): { first: unknown; second: unknown } {
      const helper = lateHelper();
      const attempt = (method: string, delayMs: number): unknown => {
        try {
          return helper.call(method, { delayMs });
        } catch (error) {
          return (error as Error).message;
        }
      };
      // REV-BD: call 2 must answer inside its own 2 s budget (with 3 s for both, a timeout is its correct answer). Since
      // the worker fix, the helper that timed out is stopped and call 2 goes to a new one (its start counts against the
      // budget), so the late reply of call 1 never comes; the ids still keep any late reply from the wrong caller.
      const first = attempt("slow", 3_000);
      const second = attempt("fast", 500);
      return { first, second };
    }

    it("QA bug #2 (fixed): a call made after a timed-out call gets its own reply", () => {
      const { first, second } = lateReply();
      expect(first).toBe("The database helper did not answer slow in 2000 ms.");
      expect(second).toEqual({ echo: "fast" });
    });
  });

  // A reply longer than the 16 MiB shared buffer becomes "The database reply is too large.", even when the Rust write
  // already committed. 200 messages of 90 000 characters (under INPUT_LIMITS.messageText) are about 18 MB.
  function bigSnapshot(): ConversationSnapshot {
    const messages: ConversationMessage[] = [];
    for (let index = 0; index < 200; index++)
      messages.push({
        id: `m${index}`,
        text: `${index} ${"x".repeat(90_000)}`,
        createdAt: AT,
        author: index % 2 ? "agent" : "user",
        status: "completed",
      } as ConversationMessage);
    return { agentId: "ag", threadId: "th1", activeTurnId: null, revision: 0, messages };
  }

  async function withAgent(dir: string): Promise<CodeBotDatabase> {
    const database = await openTs(dir);
    const agent = { id: "ag", name: "Alpha", model: "gpt-5", threadId: "th1", updatedAt: AT, provider: "codex" };
    database.replaceAgents("roster:1", [agent] as never, "agents.synced");
    return database;
  }

  async function bigThread(): Promise<{ tsCount: number; rustWrite: unknown; rustStored: number; rustRead: unknown }> {
    const ts = await withAgent(newDir());
    setThreadsRust(null);
    ts.persistConversation(bigSnapshot(), "conversation.updated");
    const tsCount = ts.readConversation("ag", "th1").messages.length;

    const dir = newDir();
    const helper = startHelper(dir, { CODEBOT_RUST_DB_THREADS: "1" });
    const rs = await withAgent(dir);
    setThreadsRust({ call: (method, params) => helper.call(method, params) });
    let rustWrite: unknown;
    try {
      rustWrite = rs.persistConversation(bigSnapshot(), "conversation.updated").messages.length;
    } catch (error) {
      rustWrite = (error as Error).message;
    }
    const rustStored = Number(
      (rs.connection.prepare("SELECT COUNT(*) AS n FROM projection_thread_messages").get() as { n: number }).n,
    );
    let rustRead: unknown;
    try {
      rustRead = rs.readConversation("ag", "th1").messages.length;
    } catch (error) {
      rustRead = (error as Error).message;
    }
    return { tsCount, rustWrite, rustStored, rustRead };
  }

  it("QA bug #3 (fixed): a thread over 16 MiB is saved and read back like on the TS path", async () => {
    const { tsCount, rustWrite, rustRead } = await bigThread();
    expect([rustWrite, rustRead]).toEqual([tsCount, tsCount]);
  }, 120_000);

  // A helper that dies (crash, OOM kill) is never restarted and the area never falls back to TS: every later call of
  // every routed area fails for the rest of the session.
  function pidWrapper(dir: string): { program: string; pidFile: string } {
    const pidFile = join(dir, "helper.pid");
    const program = join(dir, "helper.sh");
    writeFileSync(program, `#!/bin/sh\necho $$ > "${pidFile}"\nexec "${binary}"\n`);
    chmodSync(program, 0o755);
    return { program, pidFile };
  }

  async function afterCrash(): Promise<{ before: string[]; after: unknown }> {
    const dir = newDir();
    const { program, pidFile } = pidWrapper(dir);
    const helper = startHelper(dir, { CODEBOT_RUST_DB_BROWSER: "1" }, 5_000, program);
    const database = await openTs(dir);
    setBrowserRust({ call: (method, params) => helper.call(method, params) });
    const store = new BrowserProfileStore(database);
    store.create("before", 0);
    const before = store.list().map((profile) => profile.name);
    process.kill(Number(readFileSync(pidFile, "utf8").trim()), "SIGKILL");
    // Let the worker see the exit.
    await new Promise((resolve) => setTimeout(resolve, 300));
    let after: unknown;
    try {
      after = store.list().map((profile) => profile.name);
    } catch (error) {
      after = (error as Error).message;
    }
    return { before, after };
  }

  describe.skipIf(process.platform === "win32")("helper death (POSIX wrapper records the pid)", () => {
    it("QA bug #4 (fixed): after the helper process dies, the routed area still answers (restart or TS fallback)", async () => {
      const { before, after } = await afterCrash();
      expect(after).toEqual(before);
    });
  });

  // `DeltaBuffer` keeps streamed text and retries when the save fails with a SQLite storage code (BUSY, LOCKED, IOERR,
  // FULL), recognised by `code === "ERR_SQLITE_ERROR"` and `errcode`. The same failure on the Rust path arrives as a
  // RustBridgeRpcError (code -32603, no errcode), so the delta is not kept and `buffer()` throws.
  async function busyFlush(rustOn: boolean, lock = true): Promise<{ thrown: string | null; emitted: number }> {
    const dir = newDir();
    const helper = rustOn ? startHelper(dir, { CODEBOT_RUST_DB_THREADS: "1" }) : null;
    const database = await withAgent(dir);
    setThreadsRust(helper ? { call: (method, params) => helper.call(method, params) } : null);
    database.connection.exec("PRAGMA busy_timeout = 200");
    const snapshot: ConversationSnapshot = {
      agentId: "ag",
      threadId: "th1",
      activeTurnId: "turn-1",
      revision: 0,
      messages: [
        { id: "m1", text: "streamed", createdAt: AT, author: "agent", status: "streaming", turnId: "turn-1" },
      ] as ConversationMessage[],
    };
    let emitted = 0;
    const buffer = new DeltaBuffer({
      conversation: { ensureSnapshot: () => snapshot } as never,
      database,
      hooks: { emit: () => emitted++ },
    });
    const blocker = new DatabaseSync(join(dir, "codebot.db"));
    if (lock) blocker.exec("BEGIN IMMEDIATE");
    let thrown: string | null = null;
    const delta = (text: string) => ({
      agentId: "ag",
      externalThreadId: "th1",
      publicThreadId: "th1",
      turnId: "turn-1",
      messageId: "m1",
      text,
      createdAt: AT,
    });
    try {
      // The second delta of the same message passes 8 KB, so `buffer()` saves at once (`#flush(key, true)`).
      buffer.buffer(delta("start "));
      buffer.buffer(delta("y".repeat(9_000)));
    } catch (error) {
      thrown = `${(error as Error).name}: ${(error as Error).message}`;
    } finally {
      if (lock) blocker.exec("ROLLBACK");
      blocker.close();
      buffer.dispose();
    }
    return { thrown, emitted };
  }

  it("QA bug #5 (fixed): a busy database during a streamed save is kept for retry on the Rust path too", async () => {
    const ts = await busyFlush(false);
    const rust = await busyFlush(true);
    expect(rust).toEqual(ts);
  }, 30_000);
});
