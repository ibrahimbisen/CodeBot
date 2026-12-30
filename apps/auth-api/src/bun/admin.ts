// Administration of own accounts on the server. The service can run while this command runs.
//
//   bun run --cwd apps/auth-api admin set-password --email <address>     (reads the new password from stdin)
//   bun run --cwd apps/auth-api admin delete-account --email <address>
//   bun run --cwd apps/auth-api admin unblock-account --email <address>  (or --all; after ACCOUNT_REPLACE_SECRET_KEY)
//   bun run --cwd apps/auth-api admin directory-owner --email <address> (prints the account ID for ACCOUNT_DIRECTORY_OWNER_ID)
//
// ACCOUNT_DATA_DIR selects the folder of account.sqlite. The command never prints a password.
import { existsSync } from "node:fs";
import { join } from "node:path";
import { normalizeEmailAddress } from "@codebot/contracts/validation";
import { deleteAccount, findOwnAccount, setAccountPassword, unblockOwnAccounts } from "./account-admin";
import { PASSWORD_MIN_LENGTH } from "./login/login-service";
import { openSqliteDatabase, sqliteD1 } from "./runtime/sqlite-d1";

function fail(message: string): never {
  process.stderr.write(`${message}\n`);
  process.exit(1);
}

const [command, flag, value] = process.argv.slice(2);
const COMMANDS = ["set-password", "delete-account", "unblock-account", "directory-owner"];
const all = command === "unblock-account" && flag === "--all";
if (!command || !COMMANDS.includes(command) || (!all && (flag !== "--email" || !value))) {
  fail(`Usage: ${COMMANDS.map((name) => `admin ${name} --email <address>`).join(" | ")} | admin unblock-account --all`);
}
const email = all ? null : normalizeEmailAddress(value ?? "");
if (!all && !email) fail("The email address is not valid.");
const dataDir = process.env.ACCOUNT_DATA_DIR?.trim();
if (!dataDir) fail("Set ACCOUNT_DATA_DIR.");
const file = join(dataDir, "account.sqlite");
if (!existsSync(file)) fail("ACCOUNT_DATA_DIR has no account.sqlite.");

const database = sqliteD1(openSqliteDatabase(file));
const account = email ? await findOwnAccount(database, email) : null;
if (email && !account) fail("No own account has this email address.");

if (command === "unblock-account") {
  const opened = await unblockOwnAccounts(database, account?.id ?? null, Date.now());
  process.stdout.write(
    opened > 0
      ? `Accounts that can sign in again with their password: ${opened}.\n`
      : "No account was blocked by a new secret key. Nothing was changed.\n",
  );
} else if (!account) {
  fail("No own account has this email address.");
} else if (command === "directory-owner") {
  process.stdout.write(`${account.id}\n`);
} else if (command === "delete-account") {
  const { filesRemoved } = await deleteAccount(database, dataDir, account.id, Date.now());
  process.stdout.write("The account was deleted.\n");
  if (!filesRemoved) process.stderr.write("Its pictures in blobs/avatars could not be deleted.\n");
} else {
  const password = (await new Response(Bun.stdin.stream()).text()).replace(/\r?\n$/u, "");
  if (password.length < PASSWORD_MIN_LENGTH) fail(`The password must have at least ${PASSWORD_MIN_LENGTH} characters.`);
  const hash = await Bun.password.hash(password, { algorithm: "argon2id" });
  const { endedSessions } = await setAccountPassword(database, account.id, hash, Date.now());
  process.stdout.write(
    `The password was changed. Sessions that ended: ${endedSessions}.\nSign in again on each device of this account. A computer that shares its CodeBot is not reachable until somebody signs in on it.\n`,
  );
  if (account.status === "blocked") {
    process.stdout.write("This account is blocked, so it cannot sign in yet. See `admin unblock-account`.\n");
  }
}
database.close();
