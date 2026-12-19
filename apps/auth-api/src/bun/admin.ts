// Administration of own accounts on the server. The service can run while this command runs.
//
//   bun run --cwd apps/auth-api admin set-password --email <address>     (reads the new password from stdin)
//   bun run --cwd apps/auth-api admin delete-account --email <address>
//   bun run --cwd apps/auth-api admin directory-owner --email <address> (prints the account ID for ACCOUNT_DIRECTORY_OWNER_ID)
//
// ACCOUNT_DATA_DIR selects the folder of account.sqlite. The command never prints a password.
import { Database } from "bun:sqlite";
import { join } from "node:path";
import { normalizeEmailAddress } from "@codebot/contracts/validation";
import { OWN_ACCOUNT_ISSUER } from "./login/identity-store";
import { PASSWORD_MIN_LENGTH } from "./login/login-service";

function fail(message: string): never {
  process.stderr.write(`${message}\n`);
  process.exit(1);
}

const [command, flag, value] = process.argv.slice(2);
const COMMANDS = ["set-password", "delete-account", "directory-owner"];
if (!command || !COMMANDS.includes(command) || flag !== "--email" || !value) {
  fail(`Usage: ${COMMANDS.map((name) => `admin ${name} --email <address>`).join(" | ")}`);
}
const email = normalizeEmailAddress(value);
if (!email) fail("The email address is not valid.");
const dataDir = process.env.ACCOUNT_DATA_DIR?.trim();
if (!dataDir) fail("Set ACCOUNT_DATA_DIR.");

const database = new Database(join(dataDir, "account.sqlite"));
database.exec("PRAGMA foreign_keys = ON");
database.exec("PRAGMA busy_timeout = 5000");
const account = database
  .query<{ id: string }, [string, string]>(
    `SELECT users.id FROM users
     JOIN account_identities ON account_identities.user_id = users.id AND account_identities.issuer = ?
     WHERE users.email = ?`,
  )
  .get(OWN_ACCOUNT_ISSUER, email);
if (!account) fail("No own account has this email address.");

if (command === "directory-owner") {
  process.stdout.write(`${account.id}\n`);
} else if (command === "delete-account") {
  database.transaction(() => {
    const now = Date.now();
    database
      .query("UPDATE auth_sessions SET revoked_at = ? WHERE user_id = ? AND revoked_at IS NULL")
      .run(now, account.id);
    database
      .query(
        `UPDATE remote_invites SET revoked_at = ?
          WHERE revoked_at IS NULL AND invite_id IN (SELECT invite_id FROM chat_invitations WHERE to_user_id = ?)`,
      )
      .run(now, account.id);
    database.query("DELETE FROM users WHERE id = ?").run(account.id);
  })();
  process.stdout.write("The account was deleted.\n");
} else {
  const password = (await new Response(Bun.stdin.stream()).text()).replace(/\r?\n$/u, "");
  if (password.length < PASSWORD_MIN_LENGTH) fail(`The password must have at least ${PASSWORD_MIN_LENGTH} characters.`);
  const hash = await Bun.password.hash(password, { algorithm: "argon2id" });
  database
    .query(
      `INSERT INTO account_passwords(user_id, password_hash, created_at, updated_at) VALUES (?, ?, ?, ?)
       ON CONFLICT(user_id) DO UPDATE SET password_hash = excluded.password_hash, updated_at = excluded.updated_at`,
    )
    .run(account.id, hash, Date.now(), Date.now());
  process.stdout.write("The password was changed.\n");
}
database.close();
