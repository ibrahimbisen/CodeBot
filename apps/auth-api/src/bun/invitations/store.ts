import type {
  ChatInvitationBlock,
  ChatInvitationState,
  IncomingChatInvitation,
  SentChatInvitation,
} from "@codebot/contracts/chat-invitations";
import {
  CHAT_INVITATION_HIDDEN_SQL,
  CHAT_INVITATION_SHOWN_SQL,
  chatInvitationEventStatement,
  INVITE_STILL_GRANTED_SQL,
  type SqlCondition,
} from "../../server/remote-control-plane";
import { CAN_SIGN_IN_SQL, CONFIRMED_SQL } from "../people/directory";

const DAY_MS = 24 * 60 * 60_000;
const INBOX_LIMIT = 200;
const SENT_READ_LIMIT = 1_000;
const SENT_LIMIT = 200;
const BLOCK_LIMIT = 1_000;
const INVITATIONS_PER_DAY = 30;
const OPEN_PER_CHAT = 50;
const EMAIL_CARDS_PER_INVITER_AND_DAY = 10;
const EMAIL_CARDS_PER_DAY = 30;
const EMAIL_CARDS_OPEN = 100;
const KEEP_ENDED_MS = 90 * DAY_MS;
const RATE_WINDOW_KEPT_MS = DAY_MS;

const STILL_OPEN_SQL = `remote_invites.used_at IS NULL AND remote_invites.revoked_at IS NULL
  AND remote_invites.expires_at > ? AND ${INVITE_STILL_GRANTED_SQL}`;

// Anybody can create accounts and type an email, so one person gets only so many cards this way. Over a limit the
// invitation has no account: only its link works, and the answer to the inviter is the same.
const EMAIL_CARD_ALLOWED_SQL = `(
  SELECT COUNT(*) FILTER (WHERE cards.created_at > ? AND cards.from_user_id = ?) < ${EMAIL_CARDS_PER_INVITER_AND_DAY}
     AND COUNT(*) FILTER (WHERE cards.created_at > ?) < ${EMAIL_CARDS_PER_DAY}
     AND COUNT(*) FILTER (WHERE cards.expires_at > ? AND cards.joined_at IS NULL AND cards.declined_at IS NULL
           AND cards.cancelled_at IS NULL
           AND NOT EXISTS(SELECT 1 FROM chat_invite_blocks
                           WHERE chat_invite_blocks.user_id = cards.to_user_id
                             AND chat_invite_blocks.blocked_user_id = cards.from_user_id)) < ${EMAIL_CARDS_OPEN}
    FROM chat_invitations cards
   WHERE cards.to_user_id = ? AND cards.by_email = 1 AND cards.from_user_id IS NOT ?
)`;

export type InvitationKind = "chat" | "server";
export type InvitationRole = "member" | "admin";

export interface NewChatInvitation {
  /** `server`: the invitation is for the whole server, and `role` is the role that the owner chose. */
  kind: InvitationKind;
  role: InvitationRole;
  inviteId: string;
  tokenHash: string;
  hostId: string;
  chatKey: string;
  chatName: string;
  fromUserId: string;
  toUserId: string | null;
  toEmail: string;
  byEmail: boolean;
  createdAt: number;
  expiresAt: number;
}

interface IncomingRow {
  kind: InvitationKind;
  role: InvitationRole;
  invite_id: string;
  host_id: string;
  chat_name: string;
  from_user_id: string;
  from_name: string | null;
  from_avatar_url: string | null;
  created_at: number;
  expires_at: number;
}

interface SentRow {
  kind: InvitationKind;
  role: InvitationRole | null;
  invite_id: string;
  to_email: string;
  to_user_id: string | null;
  to_name: string | null;
  by_email: number;
  email_sent_at: number | null;
  created_at: number;
  expires_at: number;
  delivered_at: number | null;
  seen_at: number | null;
  joined_at: number | null;
  declined_at: number | null;
  link_exists: number;
  link_used_at: number | null;
  link_revoked_at: number | null;
}

export interface DeviceRow {
  session_id: string;
  token: string;
  environment: "production" | "development";
}

function placeholders(values: readonly string[]): string {
  return values.map(() => "?").join(", ");
}

function incomingInvitation(row: IncomingRow): IncomingChatInvitation {
  return {
    ...(row.kind === "server" ? { kind: "server" as const, role: row.role } : {}),
    inviteId: row.invite_id,
    hostId: row.host_id,
    chatName: row.chat_name,
    from: { userId: row.from_user_id, name: row.from_name, avatarUrl: row.from_avatar_url },
    createdAt: row.created_at,
    expiresAt: row.expires_at,
  };
}

function sentState(row: SentRow, hidden: boolean, now: number): [ChatInvitationState, number] | null {
  const joinedAt = row.joined_at ?? row.link_used_at;
  if (joinedAt !== null) return ["joined", joinedAt];
  if (row.declined_at !== null && !hidden) return ["declined", row.declined_at];
  if (row.link_revoked_at !== null && row.link_revoked_at < row.expires_at) return null;
  if (row.expires_at <= now) return ["expired", row.expires_at];
  if (row.link_exists === 0) return null;
  if (hidden) return ["sent", row.created_at];
  if (row.seen_at !== null) return ["seen", row.seen_at];
  if (row.delivered_at !== null) return ["delivered", row.delivered_at];
  return ["sent", row.created_at];
}

function sentInvitation(row: SentRow, seesAll: boolean, now: number): SentChatInvitation | null {
  const hidden = row.by_email === 1 && !seesAll;
  const state = sentState(row, hidden, now);
  if (!state) return null;
  const shown = !hidden || state[0] === "joined";
  return {
    ...(row.kind === "server" ? { kind: "server" as const, role: row.role ?? "member" } : {}),
    inviteId: row.invite_id,
    email: row.to_email,
    userId: shown ? row.to_user_id : null,
    name: shown && row.to_user_id !== null ? row.to_name : null,
    state: state[0],
    stateAt: state[1],
    createdAt: row.created_at,
    expiresAt: row.expires_at,
    delivery: shown && row.to_user_id !== null ? "app" : row.email_sent_at === null ? "link" : "email",
  };
}

export class ChatInvitationStore {
  readonly #database: D1Database;
  readonly #directoryOwnerId: string | null;

  constructor(database: D1Database, directoryOwnerId: string | null) {
    this.#database = database;
    this.#directoryOwnerId = directoryOwnerId;
  }

  async mayInvite(hostId: string, userId: string): Promise<boolean> {
    const row = await this.#database
      .prepare(
        `SELECT 1 AS allowed FROM remote_memberships
          WHERE host_id = ? AND user_id = ? AND status = 'active' AND role IN ('owner', 'admin')`,
      )
      .bind(hostId, userId)
      .first<{ allowed: number }>();
    return row !== null;
  }

  async confirmedAccountByEmail(email: string): Promise<string | null> {
    const row = await this.#database
      .prepare(`SELECT id FROM users WHERE email = ? AND ${CAN_SIGN_IN_SQL} AND ${CONFIRMED_SQL}`)
      .bind(email)
      .first<{ id: string }>();
    return row?.id ?? null;
  }

  async inAddress(hostId: string, email: string): Promise<boolean> {
    const row = await this.#database
      .prepare(
        `SELECT 1 AS found FROM remote_memberships m JOIN users u ON u.id = m.user_id
          WHERE m.host_id = ? AND m.status = 'active' AND u.email = ?`,
      )
      .bind(hostId, email)
      .first<{ found: number }>();
    return row !== null;
  }

  async declines(
    fromUserId: string,
    toUserId: string | null,
    chatKey: string,
  ): Promise<{ count: number; last: number }> {
    const row = await this.#database
      .prepare(
        `SELECT COUNT(*) AS count, COALESCE(MAX(declined_at), 0) AS last FROM chat_invitations
          WHERE from_user_id = ? AND to_user_id = ? AND chat_key = ? AND declined_at IS NOT NULL`,
      )
      .bind(fromUserId, toUserId, chatKey)
      .first<{ count: number; last: number }>();
    return row ?? { count: 0, last: 0 };
  }

  async create(invitation: NewChatInvitation): Promise<boolean> {
    const { inviteId, hostId, chatKey, fromUserId, toEmail, createdAt } = invitation;
    const replaced: SqlCondition = {
      sql: `chat_invitations.chat_key = ? AND (chat_invitations.from_user_id = ? OR chat_invitations.host_id = ?)
        AND chat_invitations.to_email = ? AND chat_invitations.invite_id <> ?
        AND chat_invitations.joined_at IS NULL AND chat_invitations.cancelled_at IS NULL
        AND (chat_invitations.declined_at IS NULL OR ${CHAT_INVITATION_HIDDEN_SQL})
        AND chat_invitations.expires_at > ?`,
      binds: [chatKey, fromUserId, hostId, toEmail, inviteId, this.#directoryOwnerId, createdAt],
    };
    const replacedIds = `(SELECT invite_id FROM chat_invitations WHERE ${replaced.sql})`;
    const made = "EXISTS(SELECT 1 FROM remote_invites WHERE invite_id = ?)";
    const [created] = await this.#database.batch([
      this.#database
        .prepare(
          `INSERT INTO remote_invites(
             invite_id, host_id, token_hash, email, role, created_by_user_id, expires_at, created_at, max_uses, use_count
           )
           SELECT ?, ?, ?, ?, ?, ?, ?, ?, 1, 0
            WHERE EXISTS(SELECT 1 FROM remote_memberships
                          WHERE host_id = ? AND user_id = ? AND status = 'active' AND role IN ('owner', 'admin'))
              AND (SELECT COUNT(*) FROM chat_invitations WHERE from_user_id = ? AND created_at > ?) < ?
              AND (SELECT COUNT(*) FROM remote_invites
                    WHERE host_id = ? AND max_uses IS NOT NULL AND used_at IS NULL AND revoked_at IS NULL
                      AND expires_at > ? AND invite_id NOT IN ${replacedIds}) < ?
              AND (SELECT COUNT(*) FROM chat_invitations open
                     JOIN remote_invites ON remote_invites.invite_id = open.invite_id
                    WHERE open.from_user_id = ? AND open.chat_key = ? AND open.cancelled_at IS NULL
                      AND remote_invites.used_at IS NULL AND remote_invites.revoked_at IS NULL
                      AND remote_invites.expires_at > ? AND open.invite_id NOT IN ${replacedIds}) < ?`,
        )
        .bind(
          inviteId,
          hostId,
          invitation.tokenHash,
          toEmail,
          invitation.role,
          fromUserId,
          invitation.expiresAt,
          createdAt,
          hostId,
          fromUserId,
          fromUserId,
          createdAt - DAY_MS,
          INVITATIONS_PER_DAY,
          hostId,
          createdAt,
          ...replaced.binds,
          OPEN_PER_CHAT,
          fromUserId,
          chatKey,
          createdAt,
          ...replaced.binds,
          OPEN_PER_CHAT,
        ),
      this.#database
        .prepare(
          `INSERT INTO chat_invitations(
             invite_id, host_id, chat_key, chat_name, from_user_id, to_user_id, to_email, by_email, created_at, expires_at, kind
           ) SELECT ?, ?, ?, ?, ?, CASE WHEN ? OR ${EMAIL_CARD_ALLOWED_SQL} THEN ? END, ?, ?, ?, ?, ? WHERE ${made}`,
        )
        .bind(
          inviteId,
          hostId,
          chatKey,
          invitation.chatName,
          fromUserId,
          !invitation.byEmail || fromUserId === this.#directoryOwnerId,
          createdAt - DAY_MS,
          fromUserId,
          createdAt - DAY_MS,
          createdAt,
          invitation.toUserId,
          this.#directoryOwnerId,
          invitation.toUserId,
          toEmail,
          invitation.byEmail,
          createdAt,
          invitation.expiresAt,
          invitation.kind,
          inviteId,
        ),
      this.#database
        .prepare(
          `UPDATE remote_invites SET revoked_at = ?
            WHERE used_at IS NULL AND revoked_at IS NULL AND ${made} AND invite_id IN ${replacedIds}`,
        )
        .bind(createdAt, inviteId, ...replaced.binds),
      this.#database
        .prepare(`UPDATE chat_invitations SET cancelled_at = ? WHERE ${made} AND ${replaced.sql}`)
        .bind(createdAt, inviteId, ...replaced.binds),
      this.#event("to_user_id", createdAt, { sql: "invite_id = ?", binds: [inviteId] }),
      this.#event("from_user_id", createdAt, { sql: "invite_id = ?", binds: [inviteId] }),
    ]);
    return (created?.meta.changes ?? 0) === 1;
  }

  async sent(fromUserId: string, chatKey: string, now: number): Promise<SentChatInvitation[]> {
    return this.#sentList(
      { sql: "c.from_user_id = ? AND c.chat_key = ?", binds: [fromUserId, chatKey] },
      fromUserId,
      now,
    );
  }

  /** The invitations to a whole server, from all owners and admins of it. The caller must be one of them. */
  async sentForServer(hostId: string, viewerId: string, now: number): Promise<SentChatInvitation[]> {
    return this.#sentList({ sql: "c.host_id = ? AND c.kind = 'server'", binds: [hostId] }, viewerId, now);
  }

  async hostName(hostId: string): Promise<string | null> {
    const row = await this.#database
      .prepare("SELECT name FROM remote_hosts WHERE host_id = ?")
      .bind(hostId)
      .first<{ name: string }>();
    return row?.name ?? null;
  }

  async #sentList(condition: SqlCondition, viewerId: string, now: number): Promise<SentChatInvitation[]> {
    const rows = await this.#sentRows(condition, SENT_READ_LIMIT);
    const people = new Set<string>();
    const open: SentChatInvitation[] = [];
    const ended: SentChatInvitation[] = [];
    for (const row of rows) {
      const invitation = sentInvitation(row, viewerId === this.#directoryOwnerId, now);
      if (!invitation || people.has(invitation.email)) continue;
      people.add(invitation.email);
      const isOpen = invitation.state === "sent" || invitation.state === "delivered" || invitation.state === "seen";
      (isOpen ? open : ended).push(invitation);
    }
    return [...open, ...ended].slice(0, SENT_LIMIT);
  }

  async sentOne(fromUserId: string, inviteId: string, now: number): Promise<SentChatInvitation | null> {
    const [row] = await this.#sentRows(
      { sql: "c.from_user_id = ? AND c.invite_id = ?", binds: [fromUserId, inviteId] },
      1,
    );
    return row ? sentInvitation(row, fromUserId === this.#directoryOwnerId, now) : null;
  }

  /** `servers`: false for an app that does not know invitations to a whole server. It sees only chats. */
  async inbox(
    userId: string,
    now: number,
    only: string | null = null,
    servers = false,
  ): Promise<IncomingChatInvitation[]> {
    const { results } = await this.#database
      .prepare(
        `SELECT c.kind, remote_invites.role, c.invite_id, c.host_id, c.chat_name, c.from_user_id, c.created_at, c.expires_at,
                u.name AS from_name, u.avatar_url AS from_avatar_url
           FROM chat_invitations c
           JOIN remote_invites ON remote_invites.invite_id = c.invite_id
           JOIN users u ON u.id = c.from_user_id
          WHERE c.to_user_id = ? AND (? IS NULL OR c.invite_id = ?) AND (c.kind = 'chat' OR ?)
            AND ${STILL_OPEN_SQL} AND ${CHAT_INVITATION_SHOWN_SQL}
          ORDER BY c.created_at DESC, c.rowid DESC LIMIT ?`,
      )
      .bind(userId, only, only, servers ? 1 : 0, now, userId, userId, INBOX_LIMIT)
      .all<IncomingRow>();
    const ids = results.map((row) => row.invite_id);
    if (ids.length > 0) {
      await this.#database
        .prepare(
          `UPDATE chat_invitations SET delivered_at = ?
            WHERE to_user_id = ? AND delivered_at IS NULL AND invite_id IN (${placeholders(ids)})`,
        )
        .bind(now, userId, ...ids)
        .run();
    }
    return results.map(incomingInvitation);
  }

  async seen(userId: string, inviteIds: readonly string[], now: number): Promise<boolean> {
    const condition: SqlCondition = {
      sql: `chat_invitations.seen_at IS NULL AND chat_invitations.to_user_id = ?
        AND chat_invitations.invite_id IN (${placeholders(inviteIds)})
        AND EXISTS(SELECT 1 FROM remote_invites
                    WHERE remote_invites.invite_id = chat_invitations.invite_id
                      AND ${STILL_OPEN_SQL} AND ${CHAT_INVITATION_SHOWN_SQL})`,
      binds: [userId, ...inviteIds, now, userId, userId],
    };
    const results = await this.#database.batch([
      this.#event("to_user_id", now, condition),
      this.#visibleEvent(now, condition),
      this.#database
        .prepare(
          `UPDATE chat_invitations SET seen_at = ?, delivered_at = COALESCE(delivered_at, ?) WHERE ${condition.sql}`,
        )
        .bind(now, now, ...condition.binds),
    ]);
    return (results.at(-1)?.meta.changes ?? 0) > 0;
  }

  async decline(userId: string, inviteId: string, block: boolean, now: number): Promise<"declined" | "missing"> {
    const own: SqlCondition = {
      sql: `invite_id = ? AND to_user_id = ? AND joined_at IS NULL
        AND NOT EXISTS(SELECT 1 FROM remote_invites
                        WHERE remote_invites.invite_id = chat_invitations.invite_id AND used_at IS NOT NULL)`,
      binds: [inviteId, userId],
    };
    const open: SqlCondition = {
      sql: `${own.sql} AND declined_at IS NULL AND cancelled_at IS NULL AND expires_at > ?`,
      binds: [...own.binds, now],
    };
    const [found] = await this.#database.batch<{ found: number }>([
      this.#database.prepare(`SELECT 1 AS found FROM chat_invitations WHERE ${own.sql}`).bind(...own.binds),
      this.#event("to_user_id", now, open),
      this.#visibleEvent(now, open),
      this.#database
        .prepare(
          `UPDATE remote_invites SET revoked_at = ?
            WHERE used_at IS NULL AND revoked_at IS NULL
              AND invite_id IN (SELECT invite_id FROM chat_invitations
                                 WHERE ${open.sql} AND NOT ${CHAT_INVITATION_HIDDEN_SQL})`,
        )
        .bind(now, ...open.binds, this.#directoryOwnerId),
      this.#database.prepare(`UPDATE chat_invitations SET declined_at = ? WHERE ${open.sql}`).bind(now, ...open.binds),
      ...(block
        ? [
            this.#database
              .prepare(
                `INSERT INTO chat_invite_blocks(user_id, blocked_user_id, created_at)
                 SELECT to_user_id, from_user_id, ? FROM chat_invitations WHERE ${own.sql}
                 ON CONFLICT DO NOTHING`,
              )
              .bind(now, ...own.binds),
          ]
        : []),
    ]);
    return found?.results.length ? "declined" : "missing";
  }

  async byToken(
    tokenHash: string,
  ): Promise<{ inviteId: string; toEmail: string; toUserId: string | null; expiresAt: number } | null> {
    const row = await this.#database
      .prepare(
        `SELECT c.invite_id, c.to_email, c.to_user_id, c.expires_at FROM remote_invites i
           JOIN chat_invitations c ON c.invite_id = i.invite_id
          WHERE i.token_hash = ? AND i.used_at IS NULL AND i.revoked_at IS NULL
            AND c.kind = 'chat' AND c.joined_at IS NULL AND c.cancelled_at IS NULL`,
      )
      .bind(tokenHash)
      .first<{ invite_id: string; to_email: string; to_user_id: string | null; expires_at: number }>();
    return row
      ? { inviteId: row.invite_id, toEmail: row.to_email, toUserId: row.to_user_id, expiresAt: row.expires_at }
      : null;
  }

  async claim(userId: string, inviteId: string, now: number): Promise<boolean> {
    const condition: SqlCondition = {
      sql: "invite_id = ? AND claimed_at IS NULL AND COALESCE(to_user_id, ?) = ?",
      binds: [inviteId, userId, userId],
    };
    const claimed: SqlCondition = {
      sql: "invite_id = ? AND to_user_id = ? AND claimed_at = ?",
      binds: [inviteId, userId, now],
    };
    const [, update] = await this.#database.batch([
      this.#visibleEvent(now, condition),
      this.#database
        .prepare(`UPDATE chat_invitations SET to_user_id = ?, claimed_at = ? WHERE ${condition.sql}`)
        .bind(userId, now, ...condition.binds),
      this.#event("to_user_id", now, claimed),
    ]);
    return (update?.meta.changes ?? 0) === 1;
  }

  async blocks(userId: string): Promise<ChatInvitationBlock[]> {
    const { results } = await this.#database
      .prepare(
        `SELECT u.id, u.name FROM chat_invite_blocks b JOIN users u ON u.id = b.blocked_user_id
          WHERE b.user_id = ? ORDER BY b.created_at DESC LIMIT ?`,
      )
      .bind(userId, BLOCK_LIMIT)
      .all<{ id: string; name: string | null }>();
    return results.map((row) => ({ userId: row.id, name: row.name }));
  }

  async block(userId: string, blockedUserId: string, now: number): Promise<boolean> {
    const condition: SqlCondition = { sql: "to_user_id = ? AND from_user_id = ?", binds: [userId, blockedUserId] };
    const [found] = await this.#database.batch<{ found: number }>([
      this.#database
        .prepare(`SELECT 1 AS found FROM chat_invitations WHERE ${condition.sql} LIMIT 1`)
        .bind(...condition.binds),
      this.#database
        .prepare(
          `INSERT INTO chat_invite_blocks(user_id, blocked_user_id, created_at)
           SELECT ?, ?, ? WHERE EXISTS(SELECT 1 FROM chat_invitations WHERE ${condition.sql})
           ON CONFLICT DO NOTHING`,
        )
        .bind(userId, blockedUserId, now, ...condition.binds),
      this.#event("to_user_id", now, condition),
    ]);
    return (found?.results.length ?? 0) > 0;
  }

  async unblock(userId: string, blockedUserId: string, now: number): Promise<void> {
    await this.#database.batch([
      this.#database
        .prepare("DELETE FROM chat_invite_blocks WHERE user_id = ? AND blocked_user_id = ?")
        .bind(userId, blockedUserId),
      this.#event("to_user_id", now, { sql: "to_user_id = ? AND from_user_id = ?", binds: [userId, blockedUserId] }),
    ]);
  }

  async savePushDevice(
    tokenHash: string,
    device: { token: string; environment: "production" | "development"; serverInvitations: boolean },
    now: number,
  ): Promise<boolean> {
    const session = `FROM auth_sessions s JOIN mobile_auth_sessions m ON m.session_id = s.id
      WHERE s.token_hash = ? AND s.revoked_at IS NULL AND s.expires_at > ?`;
    const [, saved] = await this.#database.batch([
      this.#database
        .prepare(`DELETE FROM account_push_devices WHERE token = ? AND EXISTS(SELECT 1 ${session})`)
        .bind(device.token, tokenHash, now),
      this.#database
        .prepare(
          `INSERT INTO account_push_devices(session_id, user_id, token, environment, server_invitations, updated_at)
           SELECT s.id, s.user_id, ?, ?, ?, ? ${session}
           ON CONFLICT(session_id) DO UPDATE SET
             token = excluded.token, environment = excluded.environment,
             server_invitations = excluded.server_invitations, updated_at = excluded.updated_at`,
        )
        .bind(device.token, device.environment, device.serverInvitations ? 1 : 0, now, tokenHash, now),
    ]);
    return (saved?.meta.changes ?? 0) === 1;
  }

  async removePushDevice(tokenHash: string): Promise<void> {
    await this.#database
      .prepare(
        "DELETE FROM account_push_devices WHERE session_id IN (SELECT id FROM auth_sessions WHERE token_hash = ?)",
      )
      .bind(tokenHash)
      .run();
  }

  async devicesFor(
    inviteId: string,
    now: number,
  ): Promise<{ userId: string; kind: InvitationKind; devices: DeviceRow[] } | null> {
    const { results } = await this.#database
      .prepare(
        `SELECT d.session_id, d.token, d.environment, d.user_id, c.kind FROM remote_invites
           JOIN chat_invitations c ON c.invite_id = remote_invites.invite_id
           JOIN account_push_devices d ON d.user_id = c.to_user_id
           JOIN auth_sessions s ON s.id = d.session_id AND s.revoked_at IS NULL AND s.expires_at > ?
          WHERE remote_invites.invite_id = ?
            AND remote_invites.used_at IS NULL AND remote_invites.revoked_at IS NULL
            AND c.joined_at IS NULL AND c.declined_at IS NULL AND c.cancelled_at IS NULL
            AND (c.kind = 'chat' OR d.server_invitations = 1)
            AND NOT EXISTS(SELECT 1 FROM chat_invite_blocks b
                            WHERE b.user_id = c.to_user_id AND b.blocked_user_id = c.from_user_id)
          ORDER BY d.updated_at DESC LIMIT 20`,
      )
      .bind(now, inviteId)
      .all<DeviceRow & { user_id: string; kind: InvitationKind }>();
    const [first] = results;
    return first ? { userId: first.user_id, kind: first.kind, devices: results } : null;
  }

  async forgetDevice(device: DeviceRow): Promise<void> {
    await this.#database
      .prepare("DELETE FROM account_push_devices WHERE session_id = ? AND token = ?")
      .bind(device.session_id, device.token)
      .run();
  }

  async prune(now: number): Promise<number> {
    const [invitations] = await this.#database.batch([
      this.#database
        .prepare(
          `DELETE FROM chat_invitations
            WHERE COALESCE(
              cancelled_at, joined_at, CASE WHEN ${CHAT_INVITATION_HIDDEN_SQL} THEN NULL ELSE declined_at END, expires_at
            ) <= ?`,
        )
        .bind(this.#directoryOwnerId, now - KEEP_ENDED_MS),
      this.#database.prepare(
        `DELETE FROM account_push_devices
          WHERE session_id IN (SELECT id FROM auth_sessions WHERE revoked_at IS NOT NULL)`,
      ),
      this.#database.prepare("DELETE FROM auth_rate_limits WHERE window_start <= ?").bind(now - RATE_WINDOW_KEPT_MS),
    ]);
    return invitations?.meta.changes ?? 0;
  }

  async #sentRows(condition: SqlCondition, limit: number): Promise<SentRow[]> {
    const { results } = await this.#database
      .prepare(
        `SELECT c.kind, i.role AS role, c.invite_id, c.to_email, c.to_user_id, u.name AS to_name, c.by_email, c.email_sent_at, c.created_at,
                c.expires_at, c.delivered_at, c.seen_at, c.joined_at, c.declined_at,
                i.invite_id IS NOT NULL AS link_exists, i.used_at AS link_used_at, i.revoked_at AS link_revoked_at
           FROM chat_invitations c
           LEFT JOIN remote_invites i ON i.invite_id = c.invite_id
           LEFT JOIN users u ON u.id = c.to_user_id
          WHERE ${condition.sql} AND c.cancelled_at IS NULL
          ORDER BY c.created_at DESC, c.rowid DESC LIMIT ?`,
      )
      .bind(...condition.binds, limit)
      .all<SentRow>();
    return results;
  }

  #visibleEvent(now: number, condition: SqlCondition): D1PreparedStatement {
    return this.#event("from_user_id", now, {
      sql: `${condition.sql} AND NOT ${CHAT_INVITATION_HIDDEN_SQL}`,
      binds: [...condition.binds, this.#directoryOwnerId],
    });
  }

  #event(column: "from_user_id" | "to_user_id", now: number, condition: SqlCondition): D1PreparedStatement {
    return chatInvitationEventStatement(this.#database, column, now, condition);
  }
}
