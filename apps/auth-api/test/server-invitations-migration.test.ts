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
  for (const name of [
    "0001_identity_login.sql",
    "0002_account_passwords.sql",
    "0003_chat_invitations.sql",
    "0004_account_access.sql",
    "0005_allow_new_accounts.sql",
  ]) {
    apply(database, name);
  }
  database.exec(`
    INSERT INTO users(id, identity_key, email, name, avatar_url, created_at, updated_at)
    VALUES ('from', 'a#1', 'from@example.test', 'From', NULL, 1, 1), ('to', 'a#2', 'to@example.test', NULL, NULL, 1, 1);
    INSERT INTO chat_invitations(invite_id, host_id, chat_key, chat_name, from_user_id, to_user_id, to_email, by_email, created_at, expires_at)
    VALUES ('old', 'host', 'chat', 'Chat', 'from', 'to', 'to@example.test', 0, 1, 99);
  `);
  return database;
}

describe("server invitations migration", () => {
  it("adds one column, and every old invitation stays an invitation to a chat", () => {
    const database = oldDatabase();
    apply(database, "0006_server_invitations.sql");
    expect(database.prepare("SELECT invite_id, kind FROM chat_invitations").all()).toEqual([
      { invite_id: "old", kind: "chat" },
    ]);
    expect(database.prepare("SELECT COUNT(*) AS n FROM users").get()).toEqual({ n: 2 });
  });

  it("knows only two kinds", () => {
    const database = oldDatabase();
    apply(database, "0006_server_invitations.sql");
    const insert = (kind: string) =>
      database.exec(`
        INSERT INTO chat_invitations(invite_id, host_id, chat_key, chat_name, from_user_id, to_email, by_email, created_at, expires_at, kind)
        VALUES ('${kind}', 'host', 'server:host', 'Studio', 'from', 'x@example.test', 0, 1, 99, '${kind}')`);
    expect(() => insert("server")).not.toThrow();
    expect(() => insert("other")).toThrow();
  });
});
