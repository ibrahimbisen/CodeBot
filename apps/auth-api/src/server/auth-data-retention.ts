import { Context, Effect, Layer, Schema } from "effect";

const RATE_LIMIT_WINDOW_MS = 15 * 60_000;
const CREDIT_CODE_LIMIT_WINDOW_MS = 60 * 60_000;

export interface AuthRetentionResult {
  challenges: number;
  sessions: number;
  rateLimits: number;
  creditCodeLimits: number;
  teamTickets: number;
  remoteSessions: number;
  remoteInvites: number;
  mobileConnectLinks: number;
  serverClaims: number;
  companySignIn: number;
}

interface AuthRetentionOperation {
  name: keyof AuthRetentionResult;
  sql: string;
  cutoff: number;
}

export interface AuthRetentionOptions {
  /**
   * The database has chat invitations (the CodeBot account service). They read their row of `remote_invites` to show
   * their state, and they have their own time limit, so that row stays for as long as they do.
   */
  chatInvitations?: boolean;
}

const NO_CHAT_INVITATION_SQL =
  "NOT EXISTS(SELECT 1 FROM chat_invitations WHERE chat_invitations.invite_id = remote_invites.invite_id)";

function authRetentionOperations(now: number, options: AuthRetentionOptions): AuthRetentionOperation[] {
  const unlinked = options.chatInvitations ? ` AND ${NO_CHAT_INVITATION_SQL}` : "";
  return [
    {
      name: "challenges",
      sql: "DELETE FROM email_login_challenges WHERE expires_at <= ?",
      cutoff: now,
    },
    {
      name: "sessions",
      sql: "DELETE FROM auth_sessions WHERE expires_at <= ? OR revoked_at IS NOT NULL",
      cutoff: now,
    },
    {
      name: "rateLimits",
      sql: "DELETE FROM auth_rate_limits WHERE window_start <= ?",
      cutoff: now - RATE_LIMIT_WINDOW_MS,
    },
    {
      name: "creditCodeLimits",
      sql: "DELETE FROM credit_code_limits WHERE window_start <= ?",
      cutoff: now - CREDIT_CODE_LIMIT_WINDOW_MS,
    },
    {
      name: "teamTickets",
      sql: "DELETE FROM team_auth_tickets WHERE expires_at <= ? OR consumed_at IS NOT NULL",
      cutoff: now,
    },
    {
      name: "remoteSessions",
      sql: "DELETE FROM remote_sessions WHERE expires_at <= ?",
      cutoff: now - 10 * 60_000,
    },
    {
      name: "remoteSessions",
      sql: "DELETE FROM remote_sessions WHERE ended_at IS NOT NULL AND ended_at <= ?",
      cutoff: now - 10 * 60_000,
    },
    {
      name: "remoteInvites",
      sql: `DELETE FROM remote_invites WHERE expires_at <= ?${unlinked}`,
      cutoff: now - 24 * 60 * 60_000,
    },
    {
      name: "remoteInvites",
      sql: `DELETE FROM remote_invites WHERE used_at IS NOT NULL AND used_at <= ?${unlinked}`,
      cutoff: now - 24 * 60 * 60_000,
    },
    {
      name: "remoteInvites",
      sql: `DELETE FROM remote_invites WHERE revoked_at IS NOT NULL AND revoked_at <= ?${unlinked}`,
      cutoff: now - 24 * 60 * 60_000,
    },
    {
      name: "mobileConnectLinks",
      sql: "DELETE FROM mobile_connect_links WHERE revoked_at IS NOT NULL AND revoked_at <= ?",
      cutoff: now,
    },
    {
      name: "serverClaims",
      sql: "DELETE FROM server_claims WHERE expires_at <= ? OR redeemed_at IS NOT NULL",
      cutoff: now,
    },
    {
      name: "companySignIn",
      sql: "DELETE FROM company_sign_in_flows WHERE expires_at <= ?",
      cutoff: now,
    },
    {
      name: "companySignIn",
      sql: "DELETE FROM company_sign_in_codes WHERE expires_at <= ? OR redeemed_at IS NOT NULL",
      cutoff: now,
    },
  ];
}

class AuthRetentionDatabase extends Context.Service<AuthRetentionDatabase, D1Database>()(
  "@codebot/auth-api/AuthRetentionDatabase",
) {}

class AuthRetentionError extends Schema.TaggedError<AuthRetentionError>()("AuthRetentionError", {
  message: Schema.String,
}) {}

const prune = Effect.fn("AuthRetention.prune")(function* (now: number, options: AuthRetentionOptions) {
  const database = yield* AuthRetentionDatabase;
  const operations = authRetentionOperations(now, options);
  const results = yield* Effect.tryPromise({
    try: () => database.batch(operations.map((operation) => database.prepare(operation.sql).bind(operation.cutoff))),
    catch: () => new AuthRetentionError({ message: "Account data retention failed." }),
  });
  const deleted: AuthRetentionResult = {
    challenges: 0,
    sessions: 0,
    rateLimits: 0,
    creditCodeLimits: 0,
    teamTickets: 0,
    remoteSessions: 0,
    remoteInvites: 0,
    mobileConnectLinks: 0,
    serverClaims: 0,
    companySignIn: 0,
  };
  for (const [index, operation] of operations.entries()) {
    deleted[operation.name] += results[index]?.meta.changes ?? 0;
  }
  return deleted;
});

export function pruneExpiredAuthData(database: D1Database, now: number, options: AuthRetentionOptions = {}) {
  return prune(now, options).pipe(Effect.provide(Layer.succeed(AuthRetentionDatabase)(database)));
}
