import { stat } from "node:fs/promises";
import { join } from "node:path";
import { deleteStoredAvatar } from "../server/avatar-storage";
import { runApiEffect } from "../server/effect-runtime";
import { hostLogoObjectKey } from "../server/host-logo";
import { chatInvitationEventStatement, type SqlCondition } from "../server/remote-control-plane";
import { endAccessStatements } from "./login/end-access";
import { OWN_ACCOUNT_ISSUER } from "./login/identity-store";
import { FileBucket } from "./runtime/file-bucket";
import type { SqliteD1Database } from "./runtime/sqlite-d1";

// The work of `admin.ts`. It runs next to the service: each change is one transaction, and the service sends the
// queued events to Signal within its next retry (30 seconds).

export interface OwnAccount {
  id: string;
  status: "active" | "blocked";
  blockedReason: string | null;
}

export async function findOwnAccount(database: D1Database, email: string): Promise<OwnAccount | null> {
  const row = await database
    .prepare(
      `SELECT users.id, account_identities.status, account_identities.blocked_reason FROM users
       JOIN account_identities ON account_identities.user_id = users.id AND account_identities.issuer = ?
       WHERE users.email = ?`,
    )
    .bind(OWN_ACCOUNT_ISSUER, email)
    .first<{ id: string; status: "active" | "blocked"; blocked_reason: string | null }>();
  return row ? { id: row.id, status: row.status, blockedReason: row.blocked_reason } : null;
}

/** Sets the password and ends all sessions of the account, so that only the new password opens it. */
export async function setAccountPassword(
  database: D1Database,
  userId: string,
  passwordHash: string,
  now: number,
): Promise<{ endedSessions: number }> {
  const [, sessions] = await database.batch([
    database
      .prepare(
        `INSERT INTO account_passwords(user_id, password_hash, created_at, updated_at) VALUES (?, ?, ?, ?)
         ON CONFLICT(user_id) DO UPDATE SET password_hash = excluded.password_hash, updated_at = excluded.updated_at`,
      )
      .bind(userId, passwordHash, now, now),
    ...endAccessStatements(database, { sql: "SELECT ?", binds: [userId] }, now),
    database.prepare("DELETE FROM account_known_addresses WHERE user_id = ?").bind(userId),
  ]);
  return { endedSessions: sessions?.meta.changes ?? 0 };
}

/**
 * Opens own accounts that a new `ACCOUNT_SECRET_KEY` blocked in an older release. It touches no other block, no account
 * of an identity provider and not the key check: the service still starts only with the key of its database, and each
 * person still needs the password.
 */
export async function unblockOwnAccounts(database: D1Database, userId: string | null, now: number): Promise<number> {
  const changed = await database
    .prepare(
      `UPDATE account_identities SET status = 'active', blocked_reason = NULL, updated_at = ?1
        WHERE issuer = ?2 AND status = 'blocked' AND blocked_reason = 'key_replaced' AND (?3 IS NULL OR user_id = ?3)`,
    )
    .bind(now, OWN_ACCOUNT_ISSUER, userId)
    .run();
  return changed.meta.changes;
}

/**
 * Deletes the account with its servers, as when the owner removes each server first: the members lose the connection
 * and their lists change. Then it deletes the photo of the account and the pictures of the servers.
 */
export async function deleteAccount(
  database: SqliteD1Database,
  dataDir: string,
  userId: string,
  now: number,
): Promise<{ filesRemoved: boolean }> {
  const user = await database
    .prepare("SELECT id, avatar_url FROM users WHERE id = ?")
    .bind(userId)
    .first<{ id: string; avatar_url: string | null }>();
  if (!user) return { filesRemoved: true };
  const logos = await database
    .prepare("SELECT host_id, logo_key FROM remote_hosts WHERE owner_user_id = ? AND logo_key IS NOT NULL")
    .bind(userId)
    .all<{ host_id: string; logo_key: string }>();
  const ownHosts = "SELECT host_id FROM remote_hosts WHERE owner_user_id = ?";
  // A computer reads its members again when its number rises, so this includes the servers that the account only joined.
  const changedHosts: SqlCondition = {
    sql: `(owner_user_id = ? OR host_id IN (
      SELECT host_id FROM remote_memberships WHERE user_id = ? AND status = 'active'))`,
    binds: [userId, userId],
  };
  const openInvitations: SqlCondition = {
    sql: `joined_at IS NULL AND declined_at IS NULL AND cancelled_at IS NULL
      AND (from_user_id = ? OR host_id IN (${ownHosts}))`,
    binds: [userId, userId],
  };
  await database.batch([
    ...endAccessStatements(database, { sql: "SELECT ?", binds: [userId] }, now),
    database
      .prepare(
        `INSERT INTO remote_auth_events(event_id, payload, created_at, attempts, next_attempt_at)
         SELECT lower(hex(randomblob(16))),
                json_object('type', 'remote-session-ended', 'hostId', host_id, 'sessionId', session_id),
                ?, 0, ?
           FROM remote_sessions WHERE ended_at IS NULL AND host_id IN (${ownHosts})`,
      )
      .bind(now, now, userId),
    database
      .prepare(
        `INSERT INTO remote_auth_events(event_id, payload, created_at, attempts, next_attempt_at)
         SELECT lower(hex(randomblob(16))), json_object('type', 'account-servers-changed', 'userId', user_id), ?, 0, ?
           FROM (SELECT DISTINCT user_id FROM remote_memberships
                  WHERE status = 'active' AND user_id <> ? AND host_id IN (${ownHosts}))`,
      )
      .bind(now, now, userId, userId),
    chatInvitationEventStatement(database, "to_user_id", now, openInvitations),
    database
      .prepare(`UPDATE chat_invitations SET cancelled_at = ? WHERE ${openInvitations.sql}`)
      .bind(now, ...openInvitations.binds),
    database
      .prepare(
        `UPDATE remote_invites SET revoked_at = ?
          WHERE revoked_at IS NULL AND invite_id IN (SELECT invite_id FROM chat_invitations WHERE to_user_id = ?)`,
      )
      .bind(now, userId),
    database
      .prepare("UPDATE webhook_routes SET revoked_at = ? WHERE account_id = ? AND revoked_at IS NULL")
      .bind(now, userId),
    database
      .prepare(`UPDATE remote_hosts SET auth_epoch = auth_epoch + 1, updated_at = ? WHERE ${changedHosts.sql}`)
      .bind(now, ...changedHosts.binds),
    database
      .prepare(
        `INSERT INTO remote_auth_events(event_id, payload, created_at, attempts, next_attempt_at)
         SELECT lower(hex(randomblob(16))),
                json_object('type', 'remote-auth-changed', 'hostId', host_id, 'authEpoch', auth_epoch), ?, 0, ?
           FROM remote_hosts WHERE ${changedHosts.sql}`,
      )
      .bind(now, now, ...changedHosts.binds),
    database.prepare("DELETE FROM users WHERE id = ?").bind(userId),
  ]);
  // The account is gone now. A picture that stays behind has no address any more, so a failure here is only a note.
  try {
    const folder = join(dataDir, "blobs", "avatars");
    if (!(await stat(folder).catch(() => null))) return { filesRemoved: true };
    const files = new FileBucket(folder);
    await runApiEffect(deleteStoredAvatar(files, { id: user.id, avatarUrl: user.avatar_url }));
    await files.delete(logos.results.map((host) => hostLogoObjectKey(host.host_id, host.logo_key)));
    return { filesRemoved: true };
  } catch {
    return { filesRemoved: false };
  }
}
