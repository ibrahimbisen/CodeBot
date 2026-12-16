import type { DatabaseSync, SQLInputValue } from "node:sqlite";
import { Effect } from "effect";
import { zipSync } from "fflate";
import { describe, expect, it } from "vitest";
import { runApiEffect } from "../src/server/effect-runtime";
import { SkillMarketplace } from "../src/server/skill-marketplace";
import type { AuthUser } from "../src/server/types";
import { migratedDatabase } from "./sqlite-d1";

const encoder = new TextEncoder();
const user = (id: string): AuthUser => ({
  id,
  email: `${id}@example.com`,
  name: id,
  avatarUrl: null,
  analyticsEnabled: null,
  chatColor: null,
});

function archive(name: string, body = "Do the work."): Uint8Array {
  return zipSync({
    "SKILL.md": encoder.encode(`---\nname: ${name}\ndescription: A test skill.\n---\n\n${body}\n`),
  });
}

function failureText(result: { _tag: string; failure?: unknown }): string {
  return result._tag === "Failure" ? String(result.failure) : "";
}

function firstId(database: DatabaseSync, query: string): string {
  const id = database.prepare(query).get()?.id;
  if (typeof id !== "string") throw new Error("No row");
  return id;
}

function count(database: DatabaseSync, query: string): number {
  const n = database.prepare(query).get()?.n;
  return typeof n === "number" ? n : -1;
}

function setup() {
  const database = migratedDatabase();
  for (const id of ["u1", "u2"])
    database
      .prepare("INSERT INTO users(id, identity_key, email, name, created_at, updated_at) VALUES (?, ?, ?, ?, 1, 1)")
      .run(id, id, `${id}@example.com`, id);
  const store = new Map<string, Uint8Array>();
  const bucket = {
    async put(key: string, value: Uint8Array) {
      store.set(key, value);
    },
    async delete(key: string) {
      store.delete(key);
    },
    async get(key: string) {
      return store.get(key) ?? null;
    },
    // biome-ignore lint/nursery/noUnsafeTypeAssertion: a partial bucket fake for the test
  } as unknown as R2Bucket;
  const market = new SkillMarketplace({ DB: d1(database), SKILLS: bucket }, { autoApprove: true });
  const submit = (owner: string, name: string, skillId?: string, body?: string) =>
    runApiEffect(
      market
        .submit({
          user: user(owner),
          archive: archive(name, body),
          category: "other",
          icon: null,
          ...(skillId ? { skillId } : {}),
        })
        .pipe(Effect.result),
    );
  const verified = (name: string) => {
    database.exec(
      `INSERT INTO marketplace_skills(id, slug, owner_user_id, approved_version_id, verified, created_at, updated_at) VALUES ('v1', '${name.toLowerCase().replaceAll(" ", "-")}', 'u2', 'v1-1', 1, 1, 1)`,
    );
    database.exec(
      `INSERT INTO marketplace_skill_versions(id, skill_id, version, name, description, category, status, bundle_key, bundle_sha256, files_json, created_at) VALUES ('v1-1', 'v1', 1, '${name}', 'x', 'other', 'approved', 'k', 'h', '[]', 1)`,
    );
  };
  return { database, market, store, submit, verified };
}

describe("skill publishing limits", () => {
  it("refuses a rename on update and the name of a Verified skill", async () => {
    const { database, submit, verified } = setup();
    verified("Meeting Actions");
    expect(failureText(await submit("u1", "meeting_actions!"))).toMatch(/already exists|too close|English/u);
    expect(failureText(await submit("u1", "MeetingActions"))).toContain("too close");
    const first = await submit("u1", "My Tool");
    expect(first._tag).toBe("Success");
    const id = firstId(database, "SELECT id FROM marketplace_skills WHERE owner_user_id = 'u1'");
    expect(failureText(await submit("u1", "Other Name", id))).toContain("keeps its name");
    expect(failureText(await submit("u1", "Meeting Actions", id))).toMatch(/keeps its name|too close/u);
  });

  it("refuses look-alike names of a Verified skill", async () => {
    const { submit, verified } = setup();
    verified("Meeting Actions");
    expect(failureText(await submit("u1", "Meeting Acti\u043Ens"))).toContain("English letters");
    expect(failureText(await submit("u1", "Meeting Actions Pro"))).toContain("too close");
    expect(failureText(await submit("u1", "Meeting Actons"))).toContain("too close");
    expect(failureText(await submit("u1", "Meetng Actons"))).toContain("too close");
    expect((await submit("u1", "Daily Planner"))._tag).toBe("Success");
  });

  it("lets a skill published with an accented name publish updates, but not a new or changed such name", async () => {
    const { database, submit } = setup();
    // A skill published before the ASCII rule.
    database.exec(
      "INSERT INTO marketplace_skills(id, slug, owner_user_id, approved_version_id, verified, created_at, updated_at) VALUES ('old1', 'cafe-notes', 'u1', 'old1-1', 0, 1, 1)",
    );
    database.exec(
      "INSERT INTO marketplace_skill_versions(id, skill_id, version, name, description, category, status, bundle_key, bundle_sha256, files_json, created_at) VALUES ('old1-1', 'old1', 1, 'Caf\u00e9 Notes', 'x', 'other', 'approved', 'k', 'h', '[]', 1)",
    );
    expect((await submit("u1", "Caf\u00e9 Notes", "old1", "v2"))._tag).toBe("Success");
    expect((await submit("u1", "Caf\u00e9 Notes", "old1", "v3"))._tag).toBe("Success");
    // A different accent is a name change: it must be plain ASCII.
    expect(failureText(await submit("u1", "Caf\u00e8 Notes", "old1", "v4"))).toContain("English letters");
    // A new skill must be plain ASCII.
    expect(failureText(await submit("u1", "Caf\u00e9 Other"))).toContain("English letters");
  });

  it("keeps a version that an agent listing uses", async () => {
    const { database, submit } = setup();
    await submit("u1", "Tool");
    const id = firstId(database, "SELECT id FROM marketplace_skills");
    const pinned = firstId(database, "SELECT id FROM marketplace_skill_versions WHERE version = 1");
    database
      .prepare("INSERT INTO marketplace_agents(id, owner_user_id, created_at, updated_at) VALUES ('a1', 'u1', 1, 1)")
      .run();
    database
      .prepare(
        "INSERT INTO marketplace_agent_versions(id, agent_id, version, name, title, description, avatar_seed, skills_json, routines_json, status, created_at) VALUES ('av1', 'a1', 1, 'A', 'T', 'D', 's', ?, '[]', 'approved', 1)",
      )
      .run(JSON.stringify([{ versionId: pinned }]));
    for (let index = 0; index < 8; index += 1)
      expect((await submit("u1", "Tool", id, `v${index}`))._tag).toBe("Success");
    expect(count(database, `SELECT count(*) AS n FROM marketplace_skill_versions WHERE id = '${pinned}'`)).toBe(1);
  });

  it("allows many updates and keeps at most 5 versions", async () => {
    const { database, submit } = setup();
    await submit("u1", "Tool");
    const id = firstId(database, "SELECT id FROM marketplace_skills");
    for (let index = 0; index < 8; index += 1)
      expect((await submit("u1", "Tool", id, `v${index}`))._tag).toBe("Success");
    expect(count(database, "SELECT count(*) AS n FROM marketplace_skill_versions")).toBe(5);
    expect(count(database, "SELECT count(*) AS n FROM marketplace_skill_submissions")).toBe(9);
  });

  it("keeps the daily and skill limits after an unpublish, and deletes the card", async () => {
    const { database, market, store, submit } = setup();
    for (let index = 0; index < 5; index += 1) {
      expect((await submit("u1", `Skill ${String.fromCharCode(97 + index)}`))._tag).toBe("Success");
    }
    const row = firstId(database, "SELECT id FROM marketplace_skills WHERE slug = 'skill-a'");
    database.prepare("UPDATE marketplace_skill_versions SET card_key = 'card-key' WHERE skill_id = ?").run(row);
    store.set("card-key", new Uint8Array([1]));
    await runApiEffect(market.remove("u1", row));
    expect(store.has("card-key")).toBe(false);
    expect(failureText(await submit("u1", "Skill f"))).toContain("up to 5 skills");
    expect(count(database, "SELECT count(*) AS n FROM marketplace_skill_submissions")).toBe(5);
  });
});

function d1(database: DatabaseSync): D1Database {
  return {
    prepare(query) {
      return statement(database, query);
    },
    batch() {
      throw new Error("Unused batch");
    },
    exec() {
      throw new Error("Unused exec");
    },
    withSession() {
      throw new Error("Unused session");
    },
    dump() {
      throw new Error("Unused dump");
    },
  };
}

function statement(database: DatabaseSync, query: string, values: SQLInputValue[] = []): D1PreparedStatement {
  return {
    bind(...input) {
      return statement(
        database,
        query,
        input.map((value) => {
          if (value === null || typeof value === "string" || typeof value === "number") return value;
          throw new Error("Invalid binding");
        }),
      );
    },
    async first<T>(column?: string): Promise<T | null> {
      const row = database.prepare(query).get(...values);
      return row ? JSON.parse(JSON.stringify(column ? row[column] : row)) : null;
    },
    async all<T>(): Promise<D1Result<T>> {
      return result(JSON.parse(JSON.stringify(database.prepare(query).all(...values))), 0);
    },
    async run<T>(): Promise<D1Result<T>> {
      return result([], Number(database.prepare(query).run(...values).changes));
    },
    raw() {
      throw new Error("Unused raw");
    },
  };
}

function result<T>(results: T[], changes: number): D1Result<T> {
  return {
    success: true,
    results,
    meta: {
      changes,
      duration: 0,
      last_row_id: 0,
      changed_db: changes > 0,
      size_after: 0,
      rows_read: 0,
      rows_written: changes,
    },
  };
}
