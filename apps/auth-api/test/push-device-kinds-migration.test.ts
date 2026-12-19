import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { migratedDatabase } from "./sqlite-d1";

function apply(database: ReturnType<typeof migratedDatabase>, name: string): void {
  database.exec(readFileSync(new URL(`../migrations-codebot/${name}`, import.meta.url), "utf8"));
}

it("keeps the saved phones, which get no server invitations, and an older service can still save a phone", () => {
  const database = migratedDatabase();
  apply(database, "0001_identity_login.sql");
  apply(database, "0003_chat_invitations.sql");
  const save = (session: string) =>
    database.exec(`
      INSERT INTO auth_sessions(id, user_id, token_hash, expires_at, created_at, last_used_at)
        VALUES ('${session}', 'user', '${session}', 99, 1, 1);
      INSERT INTO account_push_devices(session_id, user_id, token, environment, updated_at)
        VALUES ('${session}', 'user', 'token-${session}', 'production', 1);
    `);
  database.exec(`INSERT INTO users(id, identity_key, email, name, avatar_url, created_at, updated_at)
    VALUES ('user', 'a#1', 'user@example.test', NULL, NULL, 1, 1)`);
  save("before");
  apply(database, "0007_push_device_server_invitations.sql");
  save("after");
  expect(
    database.prepare("SELECT session_id, token, server_invitations FROM account_push_devices ORDER BY token").all(),
  ).toEqual([
    { session_id: "after", token: "token-after", server_invitations: 0 },
    { session_id: "before", token: "token-before", server_invitations: 0 },
  ]);
  expect(() => database.exec("UPDATE account_push_devices SET server_invitations = 2")).toThrow();
  database.close();
});
