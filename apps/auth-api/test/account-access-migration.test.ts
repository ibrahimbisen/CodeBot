import { readFileSync } from "node:fs";
import type { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it } from "vitest";
import { migratedDatabase } from "./sqlite-d1";

const databases: DatabaseSync[] = [];

afterEach(() => {
  for (const database of databases.splice(0)) database.close();
});

function apply(database: DatabaseSync, name: string): void {
  database.exec(readFileSync(new URL(`../migrations-codebot/${name}`, import.meta.url), "utf8"));
}

function oldDatabase(): DatabaseSync {
  const database = migratedDatabase();
  databases.push(database);
  for (const name of ["0001_identity_login.sql", "0002_account_passwords.sql", "0003_chat_invitations.sql"]) {
    apply(database, name);
  }
  database.exec(`
    INSERT INTO users(id, identity_key, email, name, avatar_url, created_at, updated_at)
    VALUES ('a', 'a#1', 'a@example.test', 'A', NULL, 1, 1), ('b', 'a#2', 'b@example.test', 'B', NULL, 1, 1);
  `);
  return database;
}

describe("account access migration", () => {
  it("only adds the table, so every old account is waiting", () => {
    const database = oldDatabase();
    const before = new Map(
      database
        .prepare("SELECT name, sql FROM sqlite_master")
        .all()
        .map((r) => [r.name, r.sql]),
    );
    apply(database, "0004_account_access.sql");
    const after = new Map(
      database
        .prepare("SELECT name, sql FROM sqlite_master")
        .all()
        .map((r) => [r.name, r.sql]),
    );
    for (const [name, sql] of before) expect(after.get(name)).toBe(sql);
    const added = [...after.keys()].filter((name) => !before.has(name) && !String(name).startsWith("sqlite_autoindex"));
    expect(added).toEqual(["account_access"]);
    expect(database.prepare("SELECT COUNT(*) AS n FROM account_access").get()).toEqual({ n: 0 });
    expect(database.prepare("SELECT COUNT(*) AS n FROM users").get()).toEqual({ n: 2 });
  });

  it("starts with the switch for new accounts off, and keeps one row", () => {
    const database = oldDatabase();
    apply(database, "0004_account_access.sql");
    database.exec("INSERT INTO account_access VALUES ('a', 'allowed', 1)");
    apply(database, "0005_allow_new_accounts.sql");
    expect(database.prepare("SELECT COUNT(*) AS n FROM account_directory_settings").get()).toEqual({ n: 0 });
    expect(database.prepare("SELECT COUNT(*) AS n FROM account_access").get()).toEqual({ n: 1 });
    expect(() => database.exec("INSERT INTO account_directory_settings VALUES (2, 1, 1)")).toThrow();
    expect(() => database.exec("INSERT INTO account_directory_settings VALUES (1, 2, 1)")).toThrow();
  });

  it("accepts only allowed and refused, and goes away with the account", () => {
    const database = oldDatabase();
    apply(database, "0004_account_access.sql");
    database.exec("INSERT INTO account_access VALUES ('a', 'allowed', 1), ('b', 'refused', 1)");
    expect(() => database.exec("UPDATE account_access SET state = 'waiting' WHERE user_id = 'a'")).toThrow();
    database.exec("DELETE FROM users WHERE id = 'a'");
    expect(database.prepare("SELECT user_id FROM account_access").all()).toEqual([{ user_id: "b" }]);
  });
});
