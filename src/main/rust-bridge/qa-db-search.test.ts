// @vitest-environment node
// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: replies are plain JSON.
// biome-ignore-all lint/plugin: results cross the bridge as generic JSON.
// QA-BD: the project chat title search with the switch on (CODEBOT_RUST_DB_PROJECTS) and off, for a user whose system
// locale is Turkish. TS lowercases both the typed query and the stored title with `toLocaleLowerCase()` (the
// `codebot_lowercase` SQL function of database-core.ts), so both follow the same locale rules. The Rust connection
// registers `codebot_lowercase` with `str::to_lowercase` (crates/db/src/store.rs), which has no locale, while the query
// is still lowercased by TS. The "QA bug #n" tests were tracked bugs, fixed by REV-BD
// (69bec9a41:docs/rust-migration/status/qa-browser-db.md).
//
// The vitest worker runs with LANG=C.UTF-8, and V8 reads the default locale once at start. A Turkish default locale is
// stood in for by passing "tr-TR" to `toLocaleLowerCase` calls that name no locale; the first test checks with a real
// Node process started under LANG=tr_TR.UTF-8 that it lowercases the same strings the same way (the strings hold
// characters outside Latin-1, which V8 always maps with the default locale).
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Effect } from "effect";
import { afterAll, afterEach, describe, expect, it } from "vitest";
import { CodeBotDatabase } from "../../backend/codebot-database";
import { setProjectsRust } from "../../backend/database/projects-route";
import { ProjectChatQueries } from "../../backend/projects/project-chat-queries";
import { createSyncRustDb, resolveMainDbBinary, type SyncRustDb } from "./db-sync";

const binary = resolveMainDbBinary();
const TITLE = "IŞIK Planı";
const AT = "2026-10-01T08:00:00.000Z";
const SEED = `
  INSERT INTO projection_threads VALUES ('t1', 'agent-1', '${TITLE}', NULL, '${AT}', '${AT}', 1);
  INSERT INTO projection_agent_threads (thread_id, agent_id, legacy_task_id, origin, title, title_source, outcome, error, created_at, updated_at, archived_at, last_event_sequence)
    VALUES ('t1', 'agent-1', NULL, 'user', '${TITLE}', 'auto', NULL, NULL, '${AT}', '${AT}', NULL, 1);
`;

/** Runs `run` as on a machine whose default locale is Turkish (see the file comment). */
function inTurkish<T>(run: () => T): T {
  const original = String.prototype.toLocaleLowerCase;
  String.prototype.toLocaleLowerCase = function (this: string, locales?: Intl.LocalesArgument) {
    return original.call(this, locales ?? "tr-TR");
  };
  try {
    return run();
  } finally {
    String.prototype.toLocaleLowerCase = original;
  }
}

describe.skipIf(!existsSync(binary))("QA: project chat title search and the system locale", () => {
  const dirs: string[] = [];
  const helpers: SyncRustDb[] = [];

  afterEach(() => setProjectsRust(null));
  afterAll(() => {
    for (const helper of helpers) helper.close();
    for (const dir of dirs) rmSync(dir, { recursive: true, force: true });
  });

  async function queries(rustOn: boolean): Promise<ProjectChatQueries> {
    const dir = mkdtempSync(join(tmpdir(), "qa-db-search-"));
    dirs.push(dir);
    if (rustOn) {
      const helper = createSyncRustDb({ binary, env: { CODEBOT_USER_DATA: dir, CODEBOT_RUST_DB_PROJECTS: "1" } });
      helpers.push(helper);
      helper.call("db:init", { userData: dir, appVersion: "test" });
      setProjectsRust({ call: (method, params) => helper.call(method, params) });
    }
    const database = new CodeBotDatabase(dir);
    await Effect.runPromise(database.initialize());
    database.connection.exec(SEED);
    return new ProjectChatQueries({ database });
  }

  /** Thread ids of the title matches for `query`, TS path and Rust path. */
  async function titleMatches(query: string, turkish: boolean): Promise<{ ts: string[]; rust: string[] }> {
    const run = (store: ProjectChatQueries) => {
      const search = () => store.search(["agent-1"], query, undefined, 10);
      const page = turkish ? inTurkish(search) : search();
      return page.matches.filter((match) => match.kind === "title").map((match) => match.row.threadId);
    };
    // The TS copy must not reach the helper of an earlier call.
    setProjectsRust(null);
    const ts = run(await queries(false));
    const rust = run(await queries(true));
    setProjectsRust(null);
    return { ts, rust };
  }

  it("a Node process with a Turkish default locale lowercases the title as the stand-in does", () => {
    const real = spawnSync(
      process.execPath,
      ["-e", `process.stdout.write(${JSON.stringify(TITLE)}.toLocaleLowerCase())`],
      {
        env: { ...process.env, LANG: "tr_TR.UTF-8", LC_ALL: "tr_TR.UTF-8" },
        encoding: "utf8",
      },
    );
    expect(real.stdout).toBe("ışık planı");
    expect(inTurkish(() => TITLE.toLocaleLowerCase())).toBe("ışık planı");
  });

  it("both paths agree with the default (C/English) locale", async () => {
    expect(await titleMatches("işik", false)).toEqual({ ts: ["t1"], rust: ["t1"] });
    expect(await titleMatches("ışık", false)).toEqual({ ts: [], rust: [] });
  });

  it("QA bug #11 (fixed): with a Turkish locale, the Rust path finds the same chats by title as TS", async () => {
    const { ts, rust } = await titleMatches("ışık", true);
    expect(rust).toEqual(ts);
  });
});
