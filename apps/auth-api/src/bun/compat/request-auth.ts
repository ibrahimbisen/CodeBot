import { Effect } from "effect";
import { AgentMarketplace, AgentMarketplaceError } from "../../server/agent-marketplace";
import { AgentTemplates } from "../../server/agent-templates";
import type { AuthService } from "../../server/auth-service";
import { MarketplaceQueryError } from "../../server/marketplace-pagination";
import { type RemoteControlPlane, verifyRemoteServiceSignature } from "../../server/remote-control-plane";
import { SkillMarketplace, SkillMarketplaceError } from "../../server/skill-marketplace";
import { MarketplaceRateLimited, marketplaceRateLimitResponse } from "../http/marketplace-rate-limit";
import { apiError, bearerToken, json } from "../http/responses";
import { routeServices } from "./route-host";

export { apiError, bearerToken, json };

export function requestAuthService(): AuthService {
  return routeServices().auth;
}

export function requestRemoteControlPlane(): RemoteControlPlane {
  return routeServices().remote;
}

export function requestUser(request: Request) {
  const token = bearerToken(request);
  if (!token) return Effect.succeed(null);
  return routeServices().auth.authenticate(token);
}

export function requestAvatarBucket(): R2Bucket {
  return routeServices().bindings.AVATARS;
}

export function requestOwnerTransferEmailDelivery(): null {
  return null;
}

export function requestAdoptUnlinkedHostedSites(): Effect.Effect<void> {
  return Effect.void;
}

export function schedule<E>(work: Effect.Effect<void, E>): void {
  routeServices().background.schedule(work);
}

export function authErrorResponse(error: unknown): Response {
  return routeServices().respondToError(error);
}

export function remoteControlPlaneErrorResponse(error: unknown): Response {
  return routeServices().respondToError(error);
}

export function verifyRemoteServiceRequest(request: Request, body: string) {
  const secret = routeServices().config.signal.webhookSecret;
  if (!secret) return Effect.succeed(false);
  return verifyRemoteServiceSignature(
    secret,
    body,
    request.headers.get("CodeBot-Timestamp") ?? "",
    request.headers.get("CodeBot-Signature") ?? "",
  );
}

export function requestSkillMarketplace(): SkillMarketplace {
  return new SkillMarketplace(routeServices().bindings, { autoApprove: true });
}

export function requestAgentMarketplace(): AgentMarketplace {
  return new AgentMarketplace(routeServices().bindings);
}

export function requestAgentTemplates(): AgentTemplates {
  return new AgentTemplates(routeServices().bindings);
}

/** The relay to Apple's push service. Without a push key in the settings it is null, and the routes answer 503. */
export function requestApnsRelay() {
  const push = routeServices().push;
  if (!push) return null;
  const limit = (key: string) => Effect.promise(() => push.limit.limit({ key })).pipe(Effect.map((r) => r.success));
  return {
    sender: push.sender,
    allow: (hostId: string) => limit(`host:${hostId}`),
    allowNotification: (hostId: string) => limit(`notification:host:${hostId}`),
  };
}

// This service has no Firebase (FCM) key: the Android push route answers 503.
export function requestFcmRelay(): null {
  return null;
}

export function enforceMarketplaceMutationRateLimit(kind: "mutation" | "upload", principal: string) {
  const bindings = routeServices().bindings;
  const limiter =
    kind === "upload" ? bindings.MARKETPLACE_UPLOAD_RATE_LIMITER : bindings.MARKETPLACE_MUTATION_RATE_LIMITER;
  return Effect.promise(() => limiter.limit({ key: `${kind}:${principal}` })).pipe(
    Effect.flatMap((outcome) => (outcome.success ? Effect.void : Effect.fail(new MarketplaceRateLimited()))),
  );
}

export function publicMarketplaceJson(value: unknown): Response {
  return Response.json(value, {
    headers: {
      "Cache-Control": "public, max-age=60, stale-while-revalidate=300, stale-if-error=300",
      "X-Content-Type-Options": "nosniff",
    },
  });
}

export function skillErrorResponse(error: unknown): Response {
  if (error instanceof MarketplaceQueryError) return apiError(400, error.code, error.message);
  if (error instanceof MarketplaceRateLimited) return marketplaceRateLimitResponse();
  if (error instanceof SkillMarketplaceError) return apiError(error.status, error.code, error.message);
  return authErrorResponse(error);
}

export function marketplaceErrorResponse(error: unknown): Response {
  if (error instanceof AgentMarketplaceError) return apiError(error.status, error.code, error.message);
  return skillErrorResponse(error);
}
