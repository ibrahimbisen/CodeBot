import { readdirSync, readFileSync } from "node:fs";
import type { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it } from "vitest";
import { migratedDatabase } from "./sqlite-d1";

const FOLDER = new URL("../migrations-codebot/", import.meta.url);
const MIGRATION = "0009_known_sign_in_addresses.sql";
const databases: DatabaseSync[] = [];

afterEach(() => {
  for (const database of databases.splice(0)) database.close();
});

function apply(database: DatabaseSync, name: string): void {
  database.exec(readFileSync(new URL(name, FOLDER), "utf8"));
}

/** A database of a release before the migration. A server can also have it without 0008. */
function oldDatabase(without: readonly string[] = []): DatabaseSync {
  const database = migratedDatabase();
  databases.push(database);
  database.exec("PRAGMA foreign_keys = ON");
  for (const name of readdirSync(FOLDER).sort()) {
    if (name.endsWith(".sql") && name < MIGRATION && !without.includes(name)) apply(database, name);
  }
  database.exec(`
    INSERT INTO users(id, identity_key, email, name, avatar_url, created_at, updated_at)
    VALUES ('one', 'a#1', 'one@example.test', 'One', NULL, 1, 1), ('two', 'a#2', 'two@example.test', NULL, NULL, 1, 1);
    INSERT INTO account_passwords(user_id, password_hash, created_at, updated_at) VALUES ('one', 'hash', 1, 1);
  `);
  return database;
}

describe("known sign-in addresses migration", () => {
  it("adds an empty table and keeps the accounts and passwords", () => {
    const database = oldDatabase();
    const read = () => [
      database.prepare("SELECT * FROM users ORDER BY id").all(),
      database.prepare("SELECT * FROM account_passwords").all(),
    ];
    const before = read();
    apply(database, MIGRATION);
    expect(read()).toEqual(before);
    expect(database.prepare("SELECT COUNT(*) AS n FROM account_known_addresses").get()).toEqual({ n: 0 });
  });

  it("works before 0008 too", () => {
    const later = "0008_membership_rejoined_at.sql";
    const database = oldDatabase([later]);
    apply(database, MIGRATION);
    expect(() => apply(database, later)).not.toThrow();
  });

  it("removes the addresses of a deleted account only", () => {
    const database = oldDatabase();
    apply(database, MIGRATION);
    database.exec(`
      INSERT INTO account_known_addresses(user_id, address_hash, used_at) VALUES ('one', 'x', 1), ('two', 'x', 1);
      DELETE FROM users WHERE id = 'one';
    `);
    expect(database.prepare("SELECT user_id FROM account_known_addresses").all()).toEqual([{ user_id: "two" }]);
  });
});
