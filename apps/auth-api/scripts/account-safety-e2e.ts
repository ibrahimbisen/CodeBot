// Safety rules of the account service: what ends with a new password or a deleted account, a new secret key, the
// sign-in limits, the clean-up of expired data, the ready check, and a backup that can be restored.
// It starts the real service in this process, on a free local port, with its data in temporary folders.
import type { Database } from "bun:sqlite";
import { cp, mkdir, mkdtemp, readdir, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import type { DynamicRecord } from "@codebot/contracts/runtime-values";
import { Effect } from "effect";
import { api, Checks, errorCode, freePort, objectField, textField } from "../../../scripts/account-e2e-support";
import { BackupError, backupAccountData } from "../src/bun/backup";
import { type GeneratedKeys, generateAccountKeys } from "../src/bun/keys";
import { FileBucket } from "../src/bun/runtime/file-bucket";
import type { RunningAccountService } from "../src/bun/server";
import { sha256 } from "../src/server/crypto";

const APP = resolve(process.env.CODEBOT_E2E_ACCOUNT_APP || join(import.meta.dirname, ".."));
const { startAccountService }: typeof import("../src/bun/server") = await import(join(APP, "src/bun/server.ts"));
const PASSWORD = "e2e-safety-password-1";
const NEW_PASSWORD = "e2e-safety-password-2";
const HOUR = 60 * 60_000;
const DAY = 24 * HOUR;

const checks = new Checks();
const running: RunningAccountService[] = [];
const folders: string[] = [];

async function folder(): Promise<string> {
  const path = await mkdtemp(join(tmpdir(), "codebot-account-safety-"));
  folders.push(path);
  return path;
}

async function start(
  dataDir: string,
  keys: GeneratedKeys,
  environment: Record<string, string> = {},
): Promise<RunningAccountService> {
  const port = await freePort();
  const service = await startAccountService(
    {
      ACCOUNT_PUBLIC_URL: `http://127.0.0.1:${port}`,
      ACCOUNT_LISTEN_HOST: "127.0.0.1",
      ACCOUNT_PORT: String(port),
      ACCOUNT_DATA_DIR: dataDir,
      ACCOUNT_TRUST_PROXY: "true",
      ACCOUNT_SECRET_KEY: keys.secretKey,
      REMOTE_TICKET_KEY_ID: keys.keyId,
      REMOTE_TICKET_PRIVATE_JWK: keys.privateJwk,
      REMOTE_TICKET_PUBLIC_JWKS: keys.publicJwks,
      ...environment,
    },
    { logSink: () => undefined },
  );
  running.push(service);
  return service;
}

function sqlite(service: RunningAccountService): Database {
  return service.services.database.sqlite;
}

function count(service: RunningAccountService, sql: string, ...values: (string | number)[]): number {
  return (
    sqlite(service)
      .query<{ n: number }, (string | number)[]>(sql)
      .get(...values)?.n ?? 0
  );
}

async function account(
  service: RunningAccountService,
  action: "sign-in" | "sign-up",
  email: string,
  password: string,
  address: string,
  extra: Record<string, string> = {},
) {
  const answer = await api(service.origin, `/v1/auth/password/${action}`, {
    body: { email, password, ...extra },
    headers: { "X-Forwarded-For": address },
  });
  return {
    status: answer.status,
    code: errorCode(answer),
    token: textField(answer.body, "sessionToken"),
    userId: textField(objectField(answer.body, "user"), "id"),
  };
}

/** The kept TanStack routes such as `/v1/me` belong to the first service of a process, so this reads another route. */
async function signedInStatus(service: RunningAccountService, token: string): Promise<number> {
  return (await api(service.origin, "/v2/people", { token })).status;
}

function admin(dataDir: string, args: string[], input = ""): { code: number; out: string } {
  const child = Bun.spawnSync([process.execPath, "--no-env-file", join(APP, "src/bun/admin.ts"), ...args], {
    env: { PATH: process.env.PATH ?? "", ACCOUNT_DATA_DIR: dataDir },
    stdin: new TextEncoder().encode(input),
  });
  return { code: child.exitCode, out: `${child.stdout.toString()}${child.stderr.toString()}` };
}

function addHost(service: RunningAccountService, hostId: string, ownerId: string, members: string[] = []): void {
  const database = sqlite(service);
  database
    .query("INSERT INTO remote_hosts(host_id, owner_user_id, name, created_at, updated_at) VALUES (?, ?, ?, 1, 1)")
    .run(hostId, ownerId, hostId);
  for (const userId of [ownerId, ...members]) {
    database
      .query(
        `INSERT INTO remote_memberships(membership_id, host_id, user_id, role, status, created_at, updated_at)
         VALUES (?, ?, ?, ?, 'active', 1, 1)`,
      )
      .run(`${hostId}:${userId}`, hostId, userId, userId === ownerId ? "owner" : "member");
  }
}

async function addRemoteSession(
  service: RunningAccountService,
  sessionId: string,
  hostId: string,
  userId: string,
  token: string,
): Promise<void> {
  sqlite(service)
    .query(
      `INSERT INTO remote_sessions(session_id, host_id, user_id, membership_id, started_at, expires_at, auth_session_hash)
       VALUES (?, ?, ?, ?, ?, ?, ?)`,
    )
    .run(
      sessionId,
      hostId,
      userId,
      `${hostId}:${userId}`,
      Date.now(),
      Date.now() + DAY,
      await Effect.runPromise(sha256(token)),
    );
}

function events(service: RunningAccountService): DynamicRecord[] {
  return sqlite(service)
    .query<{ payload: string }, []>("SELECT payload FROM remote_auth_events")
    .all()
    .map((row) => JSON.parse(row.payload));
}

function hasEvent(service: RunningAccountService, expected: Record<string, string | number>): boolean {
  return events(service).some((event) => Object.entries(expected).every(([key, value]) => event[key] === value));
}

const keys = await generateAccountKeys();

await checks.scenario("new password", async () => {
  const dataDir = await folder();
  const service = await start(dataDir, keys);
  const first = await account(service, "sign-up", "reset@example.test", PASSWORD, "10.1.0.1");
  const second = await account(service, "sign-in", "reset@example.test", PASSWORD, "10.1.0.2");
  const other = await account(service, "sign-up", "other@example.test", PASSWORD, "10.1.0.3");
  addHost(service, "host-reset", first.userId);
  await addRemoteSession(service, "session-reset", "host-reset", first.userId, second.token);
  sqlite(service)
    .query(
      `INSERT INTO account_device_logins(device_code_hash, user_code, status, user_id, created_at, expires_at)
       VALUES ('device', 'CODE', 'approved', ?, 1, ?)`,
    )
    .run(first.userId, Date.now() + HOUR);
  sqlite(service)
    .query(
      `INSERT INTO account_login_codes(code_hash, user_id, client_challenge, created_at, expires_at)
       VALUES ('code', ?, 'challenge', 1, ?)`,
    )
    .run(first.userId, Date.now() + HOUR);
  const before = [await signedInStatus(service, first.token), await signedInStatus(service, second.token)];
  const changed = admin(dataDir, ["set-password", "--email", "reset@example.test"], `${NEW_PASSWORD}\n`);
  const after = [await signedInStatus(service, first.token), await signedInStatus(service, second.token)];
  checks.add(
    "new password: each session of the account ends",
    changed.code === 0 && before.every((status) => status === 200) && after.every((status) => status === 401),
    { before, after, out: changed.out },
  );
  checks.add("new password: another account stays signed in", (await signedInStatus(service, other.token)) === 200);
  checks.add(
    "new password: the remote session ends and Signal hears it",
    count(service, "SELECT COUNT(*) AS n FROM remote_sessions WHERE ended_at IS NULL") === 0 &&
      hasEvent(service, { type: "remote-session-ended", hostId: "host-reset", sessionId: "session-reset" }),
  );
  checks.add(
    "new password: a sign-in that is not finished ends",
    count(service, "SELECT COUNT(*) AS n FROM account_device_logins WHERE status = 'denied'") === 1 &&
      count(service, "SELECT COUNT(*) AS n FROM account_login_codes WHERE redeemed_at IS NULL") === 0,
  );
  const old = await account(service, "sign-in", "reset@example.test", PASSWORD, "10.1.0.4");
  const fresh = await account(service, "sign-in", "reset@example.test", NEW_PASSWORD, "10.1.0.4");
  checks.add("new password: only the new one works", old.code === "wrong_password" && fresh.status === 200, {
    old,
    fresh: fresh.status,
  });
  checks.add(
    "new password: the server of the account stays",
    count(service, "SELECT COUNT(*) AS n FROM remote_hosts WHERE host_id = 'host-reset'") === 1,
  );
});

await checks.scenario("new secret key", async () => {
  const dataDir = await folder();
  const service = await start(dataDir, keys);
  const own = await account(service, "sign-up", "key@example.test", PASSWORD, "10.2.0.1");
  const provider = await account(service, "sign-up", "provider@example.test", PASSWORD, "10.2.0.2");
  sqlite(service)
    .query(
      "UPDATE account_identities SET issuer = 'https://cloud.example', refresh_token_ciphertext = 'x' WHERE user_id = ?",
    )
    .run(provider.userId);
  await service.stop();
  const other = await generateAccountKeys();
  const refused = await start(dataDir, other).then(
    () => false,
    () => true,
  );
  checks.add("new key: the service refuses another key without the setting", refused);
  const replaced = await start(dataDir, other, { ACCOUNT_REPLACE_SECRET_KEY: "true" });
  const again = await account(replaced, "sign-in", "key@example.test", PASSWORD, "10.2.0.3");
  checks.add("new key: an own account signs in again with its password", again.status === 200, again);
  checks.add("new key: the old session ended", (await signedInStatus(replaced, own.token)) === 401);
  const state = (userId: string) =>
    sqlite(replaced)
      .query<{ status: string; blocked_reason: string | null }, [string]>(
        "SELECT status, blocked_reason FROM account_identities WHERE user_id = ?",
      )
      .get(userId);
  checks.add(
    "new key: an account of an identity provider waits for its provider",
    state(provider.userId)?.status === "blocked" && state(provider.userId)?.blocked_reason === "key_replaced",
  );

  // The state that an older release left behind.
  const block = (userId: string, reason: string) =>
    sqlite(replaced)
      .query("UPDATE account_identities SET status = 'blocked', blocked_reason = ? WHERE user_id = ?")
      .run(reason, userId);
  block(own.userId, "key_replaced");
  const blocked = await account(replaced, "sign-in", "key@example.test", PASSWORD, "10.2.0.3");
  const opened = admin(dataDir, ["unblock-account", "--email", "key@example.test"]);
  const back = await account(replaced, "sign-in", "key@example.test", PASSWORD, "10.2.0.3");
  checks.add(
    "unblock: the account signs in again with its password",
    blocked.code === "account_disabled" && opened.code === 0 && back.status === 200,
    { blocked: blocked.code, out: opened.out, back: back.status },
  );
  block(own.userId, "another_reason");
  const all = admin(dataDir, ["unblock-account", "--all"]);
  checks.add(
    "unblock: another block and an account of an identity provider stay blocked",
    all.code === 0 && state(own.userId)?.status === "blocked" && state(provider.userId)?.status === "blocked",
    all.out,
  );
  await replaced.stop();
  const stillRefused = await start(dataDir, keys).then(
    () => false,
    () => true,
  );
  checks.add("unblock: the key check stays", stillRefused);
});

await checks.scenario("deleted account", async () => {
  const dataDir = await folder();
  const service = await start(dataDir, keys);
  const owner = await account(service, "sign-up", "owner@example.test", PASSWORD, "10.3.0.1");
  const member = await account(service, "sign-up", "member@example.test", PASSWORD, "10.3.0.2");
  addHost(service, "host-owned", owner.userId, [member.userId]);
  addHost(service, "host-joined", member.userId, [owner.userId]);
  await addRemoteSession(service, "session-member", "host-owned", member.userId, member.token);
  await addRemoteSession(service, "session-owner", "host-joined", owner.userId, owner.token);
  const version = crypto.randomUUID();
  const photos = new FileBucket(join(dataDir, "blobs", "avatars"));
  await photos.put(`users/${owner.userId}/${version}`, "photo");
  await photos.put(`users/${member.userId}/${version}`, "photo");
  sqlite(service)
    .query("UPDATE users SET avatar_url = ? WHERE id = ?")
    .run(`/v1/avatars/${owner.userId}?v=${version}`, owner.userId);
  sqlite(service)
    .query(
      `INSERT INTO chat_invitations(invite_id, host_id, chat_key, chat_name, from_user_id, to_email, by_email, created_at, expires_at)
       VALUES ('open', 'host-owned', 'chat', 'Chat', ?, 'new@example.test', 1, 1, ?)`,
    )
    .run(member.userId, Date.now() + DAY);
  const removed = admin(dataDir, ["delete-account", "--email", "owner@example.test"]);
  checks.add(
    "delete: the account and its server are gone",
    removed.code === 0 &&
      (await signedInStatus(service, owner.token)) === 401 &&
      count(service, "SELECT COUNT(*) AS n FROM remote_hosts WHERE host_id = 'host-owned'") === 0,
    removed.out,
  );
  checks.add(
    "delete: the members of the server lose the connection and their list changes",
    hasEvent(service, { type: "remote-session-ended", hostId: "host-owned", sessionId: "session-member" }) &&
      hasEvent(service, { type: "remote-auth-changed", hostId: "host-owned", authEpoch: 2 }) &&
      hasEvent(service, { type: "account-servers-changed", userId: member.userId }),
    events(service),
  );
  checks.add(
    "delete: a server that the account joined reads its members again",
    hasEvent(service, { type: "remote-session-ended", hostId: "host-joined", sessionId: "session-owner" }) &&
      hasEvent(service, { type: "remote-auth-changed", hostId: "host-joined", authEpoch: 2 }),
  );
  checks.add(
    "delete: an open invitation to the server is cancelled",
    count(service, "SELECT COUNT(*) AS n FROM chat_invitations WHERE cancelled_at IS NOT NULL") === 1,
  );
  checks.add(
    "delete: only the photo of this account is removed",
    (await photos.get(`users/${owner.userId}/${version}`)) === null &&
      (await photos.get(`users/${member.userId}/${version}`)) !== null,
  );
  checks.add("delete: the other account stays signed in", (await signedInStatus(service, member.token)) === 200);
});

await checks.scenario("sign-in limits", async () => {
  const service = await start(await folder(), keys);
  const email = "limit@example.test";
  await account(service, "sign-up", email, PASSWORD, "10.4.0.1");
  const wrong = async (address: string) => {
    const codes = await Promise.all(
      Array.from({ length: 10 }, () => account(service, "sign-in", email, "not-the-password", address)),
    );
    return codes.filter((answer) => answer.code === "wrong_password").length;
  };
  const tried = await wrong("10.4.1.1");
  const stopped = await account(service, "sign-in", email, PASSWORD, "10.4.1.1");
  checks.add("limit: ten tries from one address, then it must wait", tried === 10 && stopped.code === "rate_limited", {
    tried,
    stopped,
  });
  const elsewhere = await account(service, "sign-in", email, PASSWORD, "10.4.0.2");
  checks.add("limit: the person signs in from another address", elsewhere.status === 200, elsewhere);
  const more: number[] = [];
  for (let index = 2; index <= 7; index += 1) more.push(await wrong(`10.4.1.${index}`));
  const total = tried + more.reduce((sum, value) => sum + value, 0);
  const unknownEmail = await account(service, "sign-in", email, PASSWORD, "10.4.2.1");
  checks.add(
    "limit: all new addresses together have a limit too",
    total < 50 + 1 && more.at(-1) === 0 && unknownEmail.code === "rate_limited",
    { total, more, unknownEmail },
  );
  const known = await account(service, "sign-in", email, PASSWORD, "10.4.0.1");
  checks.add("limit: an address that signed in before is not kept out", known.status === 200, known);
  const addresses = sqlite(service)
    .query<{ address_hash: string }, []>("SELECT address_hash FROM account_known_addresses")
    .all();
  checks.add(
    "limit: the database holds no network address",
    addresses.length === 2 && addresses.every((row) => !row.address_hash.includes("10.4")),
  );
});

await checks.scenario("refused device", async () => {
  const service = await start(await folder(), keys);
  const refused = await account(service, "sign-up", "device@example.test", PASSWORD, "10.5.0.1", {
    deviceId: "not-an-id",
    deviceName: "Phone",
    platform: "ios",
  });
  checks.add(
    "refused device: no account stays behind",
    refused.code === "invalid_mobile_device" && count(service, "SELECT COUNT(*) AS n FROM users") === 0,
    refused,
  );
});

await checks.scenario("clean-up", async () => {
  const service = await start(await folder(), keys);
  const owner = await account(service, "sign-up", "clean@example.test", PASSWORD, "10.6.0.1");
  const ended = await account(service, "sign-in", "clean@example.test", PASSWORD, "10.6.0.1");
  addHost(service, "host-clean", owner.userId);
  await addRemoteSession(service, "open", "host-clean", owner.userId, owner.token);
  const database = sqlite(service);
  const now = Date.now();
  database
    .query("UPDATE auth_sessions SET revoked_at = ? WHERE token_hash = ?")
    .run(now, await Effect.runPromise(sha256(ended.token)));
  const invite = database.query(
    `INSERT INTO remote_invites(invite_id, host_id, token_hash, role, created_by_user_id, expires_at, used_at, created_at, max_uses)
     VALUES (?, 'host-clean', ?, 'member', ?, ?, ?, 1, ?)`,
  );
  invite.run("used", "used", owner.userId, now + DAY, now - 2 * DAY, 1);
  invite.run("used-today", "used-today", owner.userId, now + DAY, now - HOUR, 1);
  invite.run("used-chat", "used-chat", owner.userId, now + DAY, now - 2 * DAY, 1);
  invite.run("open", "open", owner.userId, now + DAY, null, 1);
  invite.run("permanent", "permanent", owner.userId, 8_640_000_000_000_000, null, null);
  database
    .query(
      `INSERT INTO chat_invitations(invite_id, host_id, chat_key, chat_name, from_user_id, to_email, by_email, created_at, expires_at)
       VALUES ('used-chat', 'host-clean', 'chat', 'Chat', ?, 'new@example.test', 1, ?, ?)`,
    )
    .run(owner.userId, now - 3 * DAY, now + DAY);
  await service.scheduler.runNow("access-data-prune");
  const invites = database
    .query<{ invite_id: string }, []>("SELECT invite_id FROM remote_invites ORDER BY invite_id")
    .all()
    .map((row) => row.invite_id);
  checks.add(
    "clean-up: only invitations that ended more than a day ago go, and the ones of a chat stay",
    invites.join() === "open,permanent,used-chat,used-today",
    invites,
  );
  checks.add(
    "clean-up: only the session that ended goes",
    count(service, "SELECT COUNT(*) AS n FROM auth_sessions") === 1 &&
      (await signedInStatus(service, owner.token)) === 200,
  );
  checks.add(
    "clean-up: an open remote session stays",
    count(service, "SELECT COUNT(*) AS n FROM remote_sessions WHERE session_id = 'open' AND ended_at IS NULL") === 1,
  );
});

await checks.scenario("ready", async () => {
  const service = await start(await folder(), keys);
  const status = async (path: string) => (await fetch(`${service.origin}${path}`)).status;
  sqlite(service).exec("PRAGMA query_only = ON");
  const cannotWrite = await status("/health/ready");
  const alive = await status("/health/live");
  sqlite(service).exec("PRAGMA query_only = OFF");
  const writes = await status("/health/ready");
  checks.add(
    "ready: a database that cannot be written is not ready, but the process is alive",
    cannotWrite === 503 && alive === 200 && writes === 200,
    { cannotWrite, alive, writes },
  );
});

await checks.scenario("web server package", async () => {
  const lock = await Bun.file(join(import.meta.dirname, "../../../bun.lock")).text();
  const versions = [...lock.matchAll(/"@tanstack\/start-server-core@([^"]+)"/gu)].map((match) => match[1] ?? "");
  checks.add(
    "web server package: the lock file has no version before 1.169.39",
    versions.length > 0 && versions.every((version) => Bun.semver.satisfies(version, ">=1.169.39")),
    versions,
  );
});

await checks.scenario("backup", async () => {
  const dataDir = await folder();
  const service = await start(dataDir, keys);
  const person = await account(service, "sign-up", "backup@example.test", PASSWORD, "10.7.0.1");
  const version = crypto.randomUUID();
  await new FileBucket(join(dataDir, "blobs", "avatars")).put(`users/${person.userId}/${version}`, "photo");
  const target = join(await folder(), "copies");
  const noon = Date.parse("2026-12-30T12:00:00Z");
  await mkdir(target);
  await writeFile(join(target, "notes.txt"), "not a backup");
  const results = [];
  for (const day of [0, 1, 2]) {
    results.push(await backupAccountData({ dataDir, target, keep: 2, now: noon + day * DAY }));
  }
  const names = (await readdir(target)).sort();
  checks.add(
    "backup: only the newest copies stay, and other files are not touched",
    names.join() === "account-20261231T120000Z,account-20270101T120000Z,notes.txt" &&
      results.every((result) => result.accounts === 1),
    names,
  );
  const newest = join(target, "account-20270101T120000Z");
  const mode = (await stat(join(newest, "account.sqlite"))).mode & 0o777;
  checks.add("backup: only the owner of the file can read it", mode === 0o600, mode.toString(8));
  checks.add("backup: the service still runs", (await signedInStatus(service, person.token)) === 200);

  const restoredDir = await folder();
  await cp(newest, restoredDir, { recursive: true });
  const restored = await start(restoredDir, keys);
  const signedIn = await account(restored, "sign-in", "backup@example.test", PASSWORD, "10.7.0.1");
  const photo = await new FileBucket(join(restoredDir, "blobs", "avatars")).get(`users/${person.userId}/${version}`);
  checks.add(
    "backup: a restored copy signs the person in and has the photo",
    signedIn.status === 200 && photo !== null,
  );

  const damagedDir = await folder();
  const file = join(damagedDir, "account.sqlite");
  await cp(join(newest, "account.sqlite"), file);
  const bytes = new Uint8Array(await Bun.file(file).arrayBuffer());
  bytes.fill(0xff, 4096 * 4, 4096 * 40);
  await writeFile(file, bytes);
  const failed = await backupAccountData({ dataDir: damagedDir, target, keep: 1, now: noon + 3 * DAY }).then(
    () => false,
    () => true,
  );
  checks.add(
    "backup: a damaged database makes no copy and removes none",
    failed && (await readdir(target)).sort().join() === names.join(),
    await readdir(target),
  );
  const inside = await backupAccountData({ dataDir, target: join(dataDir, "blobs", "copies"), keep: 1 }).then(
    () => null,
    (error: unknown) => error,
  );
  checks.add("backup: a copy cannot go into the folder that it copies", inside instanceof BackupError);
});

for (const service of running) await service.stop().catch(() => undefined);
for (const path of folders) await rm(path, { recursive: true, force: true });
process.exit((await checks.writeReport("account-safety")) ? 0 : 1);
