import { Effect } from "effect";
import { AuthService } from "../server/auth-service";
import { D1AuthRepository } from "../server/d1-auth-repository";
import { type ApnsConfig, ApnsRelaySender } from "../server/live-activity-relay";
import {
  deliverPendingRemoteAuthEvents,
  notifyAccountProfileChanged,
  RemoteControlPlane,
} from "../server/remote-control-plane";
import type { WorkerBindings } from "../server/types";
import type { AccountConfig } from "./config";
import { createErrorResponder, type ErrorResponder } from "./http/responses";
import { sendInvitationPush } from "./invitations/push";
import { ChatInvitationService } from "./invitations/service";
import { ChatInvitationStore } from "./invitations/store";
import type { Logger } from "./logging";
import { AccountGuard } from "./login/account-guard";
import { IdentityStore } from "./login/identity-store";
import { LoginService } from "./login/login-service";
import { IdentityProvider } from "./login/provider";
import { SecretBox } from "./login/secret-box";
import { ApnsHttp2 } from "./runtime/apns-http2";
import type { BackgroundTasks } from "./runtime/background";
import { MemoryRateLimit } from "./runtime/memory-rate-limit";
import type { SqliteD1Database } from "./runtime/sqlite-d1";

type AccountBindings = Pick<
  WorkerBindings,
  | "DB"
  | "AVATARS"
  | "SKILLS"
  | "MARKETPLACE_INGRESS_RATE_LIMITER"
  | "MARKETPLACE_MUTATION_RATE_LIMITER"
  | "MARKETPLACE_UPLOAD_RATE_LIMITER"
  | "REMOTE_TICKET_PRIVATE_JWK"
  | "REMOTE_TICKET_PUBLIC_JWKS"
  | "REMOTE_TICKET_KEY_ID"
  | "REMOTE_SIGNAL_URL"
  | "REMOTE_SIGNAL_HOMES"
  | "REMOTE_AUTH_WEBHOOK_URL"
  | "REMOTE_AUTH_WEBHOOK_URLS"
  | "REMOTE_AUTH_WEBHOOK_SECRET"
  | "SLACK_ROUTE_PRIVATE_JWK"
  | "SLACK_ROUTE_KEY_ID"
  | "DISCORD_ROUTE_PRIVATE_JWK"
  | "DISCORD_ROUTE_KEY_ID"
  | "TELEGRAM_BOT_ID"
  | "TELEGRAM_BOT_USERNAME"
>;

export interface AccountServices {
  config: AccountConfig;
  logger: Logger;
  database: SqliteD1Database;
  bindings: AccountBindings;
  background: BackgroundTasks;
  respondToError: ErrorResponder;
  auth: AuthService;
  remote: RemoteControlPlane;
  invitations: ChatInvitationService;
  provider: IdentityProvider | null;
  identities: IdentityStore;
  login: LoginService;
  guard: AccountGuard;
  /** The relay to Apple's push service; null without a push key. */
  push: PushRelay | null;
  flushAuthEvents: () => void;
}

export interface PushRelay {
  sender: ApnsRelaySender;
  limit: RateLimit;
  close(): void;
}

// The limit of `LIVE_ACTIVITY_RATE_LIMITER` (wrangler.jsonc): for each host and each kind of push, in one minute.
const PUSH_LIMIT = 300;
const INVITATION_PUSHES = { limit: 6, periodSeconds: 15 * 60 };

export function createPushRelay(config: ApnsConfig, logger: Pick<Logger, "warn">): PushRelay {
  const connection = new ApnsHttp2();
  const send = async (input: string, init: RequestInit) => {
    const response = await connection.fetch(input, init);
    // Apple's reason, such as InvalidProviderToken for a wrong key. The address has the phone's token: not logged.
    if (!response.ok)
      logger.warn("Apple did not accept a push.", { status: response.status, reason: await reason(response) });
    return response;
  };
  return {
    sender: new ApnsRelaySender(config, send),
    limit: new MemoryRateLimit({ limit: PUSH_LIMIT, periodSeconds: 60 }),
    close: () => connection.close(),
  };
}

// The limits of the Worker rate limit bindings (wrangler.jsonc), each for one minute.
const MARKETPLACE_LIMITS = { ingress: 300, mutation: 30, upload: 5 } as const;

async function reason(response: Response): Promise<string> {
  const match = /"reason"\s*:\s*"([A-Za-z]{1,60})"/u.exec(await response.clone().text());
  return match?.[1] ?? "unknown";
}

function accountBindings(
  config: AccountConfig,
  database: D1Database,
  avatars: R2Bucket,
  marketplaceBundles: R2Bucket,
): AccountBindings {
  const bindings: AccountBindings = {
    DB: database,
    AVATARS: avatars,
    SKILLS: marketplaceBundles,
    MARKETPLACE_INGRESS_RATE_LIMITER: new MemoryRateLimit({ limit: MARKETPLACE_LIMITS.ingress, periodSeconds: 60 }),
    MARKETPLACE_MUTATION_RATE_LIMITER: new MemoryRateLimit({ limit: MARKETPLACE_LIMITS.mutation, periodSeconds: 60 }),
    MARKETPLACE_UPLOAD_RATE_LIMITER: new MemoryRateLimit({ limit: MARKETPLACE_LIMITS.upload, periodSeconds: 60 }),
    REMOTE_TICKET_PRIVATE_JWK: config.ticket.privateJwk,
    REMOTE_TICKET_PUBLIC_JWKS: config.ticket.publicJwks,
    REMOTE_TICKET_KEY_ID: config.ticket.keyId,
  };
  const assign = (
    name: Exclude<
      keyof AccountBindings,
      | "DB"
      | "AVATARS"
      | "SKILLS"
      | "MARKETPLACE_INGRESS_RATE_LIMITER"
      | "MARKETPLACE_MUTATION_RATE_LIMITER"
      | "MARKETPLACE_UPLOAD_RATE_LIMITER"
    >,
    value: string | null,
  ) => {
    if (value !== null) bindings[name] = value;
  };
  assign("REMOTE_SIGNAL_URL", config.signal.url);
  assign("REMOTE_SIGNAL_HOMES", config.signal.homes);
  assign("REMOTE_AUTH_WEBHOOK_URL", config.signal.webhookUrl);
  assign("REMOTE_AUTH_WEBHOOK_URLS", config.signal.webhookUrls);
  assign("REMOTE_AUTH_WEBHOOK_SECRET", config.signal.webhookSecret);
  assign("SLACK_ROUTE_PRIVATE_JWK", config.messaging.slackRoutePrivateJwk);
  assign("SLACK_ROUTE_KEY_ID", config.messaging.slackRouteKeyId);
  assign("DISCORD_ROUTE_PRIVATE_JWK", config.messaging.discordRoutePrivateJwk);
  assign("DISCORD_ROUTE_KEY_ID", config.messaging.discordRouteKeyId);
  assign("TELEGRAM_BOT_ID", config.messaging.telegramBotId);
  assign("TELEGRAM_BOT_USERNAME", config.messaging.telegramBotUsername);
  return bindings;
}

export function createAccountServices(input: {
  config: AccountConfig;
  logger: Logger;
  database: SqliteD1Database;
  avatars: R2Bucket;
  marketplaceBundles: R2Bucket;
  background: BackgroundTasks;
}): AccountServices {
  const { config, logger, database, background } = input;
  const bindings = accountBindings(config, database, input.avatars, input.marketplaceBundles);
  const flushAuthEvents = () =>
    background.schedule(
      deliverPendingRemoteAuthEvents(bindings, Date.now()).pipe(
        Effect.catch(() => Effect.sync(() => logger.warn("Auth events were not delivered. The service tries again."))),
      ),
    );
  const providerConfig = config.login.provider;
  const provider = providerConfig ? new IdentityProvider({ ...config.login, provider: providerConfig }) : null;
  const box = new SecretBox(config.secretKey);
  const identities = new IdentityStore(database, box);
  const guard = new AccountGuard({
    database,
    provider,
    identities,
    box,
    graceSeconds: config.login.revalidateGraceSeconds,
    freshnessSeconds: config.login.ticketFreshnessSeconds,
    logger,
    accessRevoked: flushAuthEvents,
  });
  const push = config.apns ? createPushRelay(config.apns, logger) : null;
  const invitationPushes = new MemoryRateLimit(INVITATION_PUSHES);
  const { directoryOwnerId } = config;
  const invitations = new ChatInvitationService({
    database,
    directoryOwnerId,
    emailOn: false,
    flushAuthEvents,
    invited: (inviteId) => {
      if (!push) return;
      const store = new ChatInvitationStore(database, directoryOwnerId);
      background.schedule(sendInvitationPush({ store, sender: push.sender, allowed: invitationPushes, inviteId }));
    },
  });
  return {
    config,
    logger,
    database,
    bindings,
    background,
    respondToError: createErrorResponder(logger),
    auth: new AuthService({
      repository: new D1AuthRepository(database),
      delivery: null,
      flushSessionRevocations: () => Effect.sync(flushAuthEvents),
      profileChanged: (userId) => notifyAccountProfileChanged(bindings, userId, background.schedule),
    }),
    remote: new RemoteControlPlane(bindings, {
      schedule: background.schedule,
      chatInvitations: { directoryOwnerId },
    }),
    invitations,
    provider,
    identities,
    login: new LoginService({ database, provider, identities, config, logger, sessionsRevoked: flushAuthEvents }),
    guard,
    push,
    flushAuthEvents,
  };
}
