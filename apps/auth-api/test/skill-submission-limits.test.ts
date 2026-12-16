import { DatabaseSync, type SQLInputValue } from "node:sqlite";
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

function setup() {
  const database = migratedDatabase();
  for (const id of ["u1", "u2"])
    database.prepare("INSERT INTO users(id, identity_key, email, name, created_at, updated_at) VALUES (?, ?, ?, ?, 1, 1)").run(id, id, `${id}@example.com`, id);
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
  } as unknown as R2Bucket;
  const market = new SkillMarketplace({ DB: d1(database), SKILLS: bucket }, { autoApprove: true });
  const submit = (owner: string, name: string, skillId?: string, body?: string) =>
    runApiEffect(
      market.submit({ user: user(owner), archive: archive(name, body), category: "other", icon: null, ...(skillId ? { skillId } : {}) }).pipe(Effect.result),
    );
  return { database, market, store, submit };
}

describe("skill publishing limits", () => {
  it("refuses a rename on update and the name of a Verified skill", async () => {
    const { database, submit } = setup();
    database.exec("INSERT INTO marketplace_skills(id, slug, owner_user_id, approved_version_id, verified, created_at, updated_at) VALUES ('v1', 'meeting-actions', 'u2', 'v1-1', 1, 1, 1)");
    database.exec("INSERT INTO marketplace_skill_versions(id, skill_id, version, name, description, category, status, bundle_key, bundle_sha256, files_json, created_at) VALUES ('v1-1', 'v1', 1, 'Meeting Actions', 'x', 'other', 'approved', 'k', 'h', '[]', 1)");
    const taken = await submit("u1", "meeting_actions!");
    expect(String((taken as { failure?: unknown }).failure)).toMatch(/already exists|too close/u);
    const lookalike = await submit("u1", "MeetingActions");
    expect(String((lookalike as { failure?: unknown }).failure)).toContain("too close");
    const first = await submit("u1", "My Tool");
    expect(first._tag).toBe("Success");
    const id = database.prepare("SELECT id FROM marketplace_skills WHERE owner_user_id = 'u1'").get()?.id as string;
    const renamed = await submit("u1", "Other Name", id);
    expect(String((renamed as { failure?: unknown }).failure)).toContain("keeps its name");
    const reserved = await submit("u1", "Meeting Actions", id);
    expect(String((reserved as { failure?: unknown }).failure)).toMatch(/keeps its name|too close/u);
  });

  it("allows many updates and keeps at most 5 versions", async () => {
    const { database, submit } = setup();
    await submit("u1", "Tool");
    const id = database.prepare("SELECT id FROM marketplace_skills").get()?.id as string;
    for (let index = 0; index < 8; index += 1) expect((await submit("u1", "Tool", id, `v${index}`))._tag).toBe("Success");
    expect(database.prepare("SELECT count(*) AS n FROM marketplace_skill_versions").get()?.n).toBe(5);
    expect(database.prepare("SELECT count(*) AS n FROM marketplace_skill_submissions").get()?.n).toBe(9);
  });

  it("keeps the daily and skill limits after an unpublish, and deletes the card", async () => {
    const { database, market, store, submit } = setup();
    for (let index = 0; index < 5; index += 1) {
      expect((await submit("u1", `Skill ${String.fromCharCode(97 + index)}`))._tag).toBe("Success");
    }
    const row = database.prepare("SELECT id FROM marketplace_skills WHERE slug = 'skill-a'").get() as { id: string };
    database.prepare("UPDATE marketplace_skill_versions SET card_key = 'card-key' WHERE skill_id = ?").run(row.id);
    store.set("card-key", new Uint8Array([1]));
    await runApiEffect(market.remove("u1", row.id));
    expect(store.has("card-key")).toBe(false);
    const again = await submit("u1", "Skill f");
    expect(String((again as { failure?: unknown }).failure)).toContain("up to 5 skills");
    expect(database.prepare("SELECT count(*) AS n FROM marketplace_skill_submissions").get()?.n).toBe(5);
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

