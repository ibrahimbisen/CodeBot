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
  apply(database, "0001_identity_login.sql");
  apply(database, "0002_account_passwords.sql");
  database.exec(`
    INSERT INTO users(id, identity_key, email, name, avatar_url, created_at, updated_at)
    VALUES ('from', 'a#1', 'from@example.test', 'From', NULL, 1, 1), ('to', 'a#2', 'to@example.test', NULL, NULL, 1, 1);
    INSERT INTO remote_hosts(host_id, owner_user_id, name, created_at, updated_at) VALUES ('host', 'from', 'Host', 1, 1);
    INSERT INTO remote_invites(
      invite_id, host_id, token_hash, email, role, created_by_user_id, expires_at, created_at, max_uses, use_count
    ) VALUES ('old', 'host', 'hash', 'to@example.test', 'member', 'from', 99, 1, 1, 0);
  `);
  return database;
}

function schema(database: DatabaseSync): Map<unknown, unknown> {
  const rows = database.prepare("SELECT name, sql FROM sqlite_master").all();
  return new Map(rows.map((row) => [row.name, row.sql]));
}

describe("chat invitations migration", () => {
  it("only adds tables and indexes, and keeps the data", () => {
    const database = oldDatabase();
    const before = schema(database);
    const invites = database.prepare("SELECT * FROM remote_invites").all();
    apply(database, "0003_chat_invitations.sql");
    const after = schema(database);
    for (const [name, sql] of before) expect(after.get(name)).toBe(sql);
    const added = [...after.keys()].filter((name) => !before.has(name) && !String(name).startsWith("sqlite_autoindex"));
    expect(added.sort()).toEqual([
      "account_confirmed_emails",
      "account_push_devices",
      "chat_invitations",
      "chat_invitations_from",
      "chat_invitations_host",
      "chat_invitations_to",
      "chat_invite_blocks",
    ]);
    expect(database.prepare("SELECT * FROM remote_invites").all()).toEqual(invites);
    expect(database.prepare("SELECT COUNT(*) AS n FROM users").get()).toEqual({ n: 2 });
  });

  it("keeps an invitation after its address is deleted, and deletes everything of a deleted account", () => {
    const database = oldDatabase();
    apply(database, "0003_chat_invitations.sql");
    database.exec(`
      INSERT INTO chat_invitations(
        invite_id, host_id, chat_key, chat_name, from_user_id, to_user_id, to_email, by_email, created_at, expires_at
      ) VALUES ('old', 'host', 'key', 'Chat', 'from', 'to', 'to@example.test', 0, 1, 99);
      INSERT INTO chat_invite_blocks VALUES ('to', 'from', 1);
      INSERT INTO account_confirmed_emails VALUES ('to', 'to@example.test', 1);
      DELETE FROM remote_hosts;
    `);
    expect(database.prepare("SELECT COUNT(*) AS n FROM chat_invitations").get()).toEqual({ n: 1 });
    database.exec("DELETE FROM users WHERE id = 'to'");
    for (const table of ["chat_invitations", "chat_invite_blocks", "account_confirmed_emails"]) {
      expect(database.prepare(`SELECT COUNT(*) AS n FROM ${table}`).get()).toEqual({ n: 0 });
    }
  });
});
