import type { SqlCondition } from "../../server/remote-control-plane";

/**
 * Ends each way that is open into an account: sessions, remote sessions, sign-ins that are not finished, tickets and
 * phone links. The account itself stays as it is. `users` is a query that gives the account IDs.
 * Signal gets the queued events from the running service.
 */
export function endAccessStatements(database: D1Database, users: SqlCondition, now: number): D1PreparedStatement[] {
  const each = `user_id IN (${users.sql})`;
  return [
    // The trigger of migration 0018 ends the remote sessions of each session. The next two statements end the others.
    database
      .prepare(`UPDATE auth_sessions SET revoked_at = ? WHERE revoked_at IS NULL AND ${each}`)
      .bind(now, ...users.binds),
    database
      .prepare(
        `INSERT INTO remote_auth_events(event_id, payload, created_at, attempts, next_attempt_at)
         SELECT lower(hex(randomblob(16))),
                json_object('type', 'remote-session-ended', 'hostId', host_id, 'sessionId', session_id),
                ?, 0, ?
           FROM remote_sessions WHERE ended_at IS NULL AND ${each}`,
      )
      .bind(now, now, ...users.binds),
    database
      .prepare(`UPDATE remote_sessions SET ended_at = ? WHERE ended_at IS NULL AND ${each}`)
      .bind(now, ...users.binds),
    database
      .prepare(`UPDATE account_login_codes SET redeemed_at = ? WHERE redeemed_at IS NULL AND ${each}`)
      .bind(now, ...users.binds),
    database
      .prepare(
        `UPDATE account_device_logins SET status = 'denied', approval_hash = NULL
          WHERE status IN ('waiting', 'approved') AND ${each}`,
      )
      .bind(...users.binds),
    database
      .prepare(`UPDATE team_auth_tickets SET consumed_at = ? WHERE consumed_at IS NULL AND ${each}`)
      .bind(now, ...users.binds),
    database
      .prepare(`UPDATE mobile_connect_links SET revoked_at = ? WHERE revoked_at IS NULL AND ${each}`)
      .bind(now, ...users.binds),
  ];
}
