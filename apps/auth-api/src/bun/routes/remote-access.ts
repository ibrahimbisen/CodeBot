import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { runApiEffect } from "../../server/effect-runtime";
import { bindRouteServices, rememberSourceIp } from "../compat/route-host";
import { installRouteCompat } from "../compat/route-modules";
import { type CapturedHandler, takeCapturedRoutes } from "../compat/tanstack-route";
import { marketplaceRateLimitResponse } from "../http/marketplace-rate-limit";
import { bearerToken } from "../http/responses";
import type { HttpMethod, Router } from "../http/router";
import type { AccountServices } from "../services";

const ROUTES_DIRECTORY = resolve(import.meta.dirname, "../../routes");

const ROUTE_FILES = [
  "[.]well-known/apple-app-site-association.ts",
  "v1/me.ts",
  "v1/me/profile.ts",
  "v1/me/avatar.ts",
  "v1/me/chat-color.ts",
  "v1/avatars/$userId.ts",
  "v1/auth/logout.ts",
  "v1/mobile-auth/devices.ts",
  "v1/mobile-auth/devices/$sessionId.ts",
  "v1/mobile-auth/link.ts",
  "v1/mobile-auth/redeem.ts",
  "v1/mobile-auth/session.ts",
  "v1/mobile-auth/ticket.ts",
  "v1/team-auth/redeem.ts",
  "v1/team-auth/ticket.ts",
  "v1/team-hosts/ice-servers.ts",
  "v1/team-tunnels/provision.ts",
  "v1/app/minimum-version.ts",
  "v1/mobile/features.ts",
  "v2/remote/hosts/index.ts",
  "v2/remote/hosts/register.ts",
  "v2/remote/hosts/$hostId/appearance.ts",
  "v2/remote/hosts/$hostId/hidden.ts",
  "v2/remote/hosts/$hostId/index.ts",
  "v2/remote/hosts/$hostId/invites.ts",
  "v2/remote/hosts/$hostId/key-handover.ts",
  "v2/remote/hosts/$hostId/logo.ts",
  "v2/remote/hosts/$hostId/owner-session.ts",
  "v2/remote/hosts/$hostId/signal-homes.ts",
  "v2/remote/hosts/$hostId/ticket.ts",
  "v2/remote/hosts/$hostId/webhook-route.ts",
  "v2/remote/hosts/$hostId/webhook-routes.ts",
  "v2/remote/hosts/$hostId/members/index.ts",
  "v2/remote/hosts/$hostId/members/$membershipId.ts",
  "v2/remote/hosts/$hostId/owner-transfer.ts",
  "v2/remote/owner-transfers/index.ts",
  "v2/remote/owner-transfers/$transferId/accept.ts",
  "v2/remote/owner-transfers/$transferId/decline.ts",
  // Phone pushes. iPhone: needs the APNS_* settings. Android: this service has no Firebase key. Without a key: 503.
  "v2/remote/hosts/$hostId/notification.ts",
  "v2/remote/hosts/$hostId/live-activity.ts",
  "v2/remote/hosts/$hostId/android-notification.ts",
  "v2/remote/invites/$inviteId.ts",
  "v2/remote/invites/accept.ts",
  "v2/remote/invites/preview.ts",
  "v2/remote/resume/validate.ts",
  "v2/remote/sessions/index.ts",
  "v2/remote/sessions/$sessionId/end.ts",
  "v2/remote/sessions/$sessionId/ticket.ts",
  "v2/remote/webhook-route/validate.ts",
  "v2/server-claims/index.ts",
  "v2/server-claims/redeem.ts",
] as const;

// The Marketplace of Skills and Agents: reading, downloading and install receipts. Skill publishing is on: a
// signed-in user POSTs a skill (listed at once as a community skill), PATCHes the author photo choice and
// DELETEs (unpublishes) only their own listing. Agent publishing and the admin routes stay off.
// Agent templates (private share links of one agent) are served in full.
const MARKETPLACE_ROUTE_FILES: Readonly<Record<string, readonly HttpMethod[]>> = {
  "v1/skills/index.ts": ["GET", "POST"],
  "v1/skills/mine.ts": ["GET"],
  "v1/skills/slug/$slug.ts": ["GET"],
  "v1/skills/$skillId.ts": ["GET", "PATCH", "DELETE"],
  "v1/skills/$skillId/card.ts": ["GET"],
  "v1/skills/$skillId/content.ts": ["GET"],
  "v1/skills/$skillId/icon.ts": ["GET"],
  "v1/skills/$skillId/install.ts": ["POST"],
  "v1/skills/$skillId/versions/$versionId.ts": ["GET"],
  "v1/skills/$skillId/versions/$versionId/content.ts": ["GET"],
  "v1/marketplace/agents/index.ts": ["GET"],
  "v1/marketplace/agents/mine.ts": ["GET"],
  "v1/marketplace/agents/$agentId.ts": ["GET"],
  "v1/marketplace/agents/$agentId/avatar.ts": ["GET"],
  "v1/marketplace/agents/$agentId/card.ts": ["GET"],
  "v1/marketplace/agents/$agentId/install.ts": ["POST"],
  "v1/marketplace/agents/$agentId/listing.ts": ["GET"],
  "v1/agent-templates/index.ts": ["POST"],
  "v1/agent-templates/mine.ts": ["GET"],
  "v1/agent-templates/$templateId.ts": ["GET", "DELETE"],
  "v1/agent-templates/$templateId/card.ts": ["GET"],
  "v1/agent-templates/$templateId/avatar.ts": ["GET"],
};

const UNGUARDED = new Set(["POST /v1/auth/logout", "DELETE /v1/mobile-auth/session"]);
const HOST_OWNER_GUARDED = new Set([
  "POST /v2/remote/hosts/:hostId/ticket",
  "POST /v2/remote/hosts/:hostId/owner-session",
]);
function isHttpMethod(method: string): method is HttpMethod {
  return method === "GET" || method === "POST" || method === "PUT" || method === "PATCH" || method === "DELETE";
}

function routerPattern(path: string): string {
  const converted = path.replace(/\$([A-Za-z0-9_]+)/gu, ":$1");
  return converted.length > 1 && converted.endsWith("/") ? converted.slice(0, -1) : converted;
}

export async function registerRemoteAccessRoutes(router: Router, services: AccountServices): Promise<void> {
  bindRouteServices(services);
  installRouteCompat();
  const files: [string, readonly HttpMethod[] | null, boolean][] = [
    ...ROUTE_FILES.map((file): [string, null, boolean] => [file, null, false]),
    ...Object.entries(MARKETPLACE_ROUTE_FILES).map(([file, methods]): [string, readonly HttpMethod[], boolean] => [
      file,
      methods,
      true,
    ]),
  ];
  for (const [file, methods, marketplace] of files) {
    await import(pathToFileURL(resolve(ROUTES_DIRECTORY, file)).href);
    for (const route of takeCapturedRoutes()) {
      const pattern = routerPattern(route.path);
      for (const [method, handler] of Object.entries(route.handlers)) {
        if (!handler || !isHttpMethod(method) || (methods && !methods.includes(method))) continue;
        router.add(method, pattern, guarded(services, `${method} ${pattern}`, handler, marketplace));
      }
    }
  }
}

function guarded(
  services: AccountServices,
  key: string,
  handler: CapturedHandler,
  marketplace = false,
): (context: { request: Request; params: Readonly<Record<string, string>>; sourceIp: string }) => Promise<Response> {
  return async ({ request, params, sourceIp }) => {
    rememberSourceIp(request, sourceIp);
    try {
      if (marketplace) {
        const outcome = await services.bindings.MARKETPLACE_INGRESS_RATE_LIMITER.limit({ key: `ip:${sourceIp}` });
        if (!outcome.success) return marketplaceRateLimitResponse();
      }
      if (!UNGUARDED.has(key)) {
        const token = bearerToken(request);
        if (token) {
          const user = await runApiEffect(services.auth.authenticate(token));
          if (user) await runApiEffect(services.guard.requireFreshUser(user.id));
        }
      }
      const hostId = params.hostId;
      if (hostId && HOST_OWNER_GUARDED.has(key)) await runApiEffect(services.guard.requireFreshHostOwner(hostId));
    } catch (error) {
      return services.respondToError(error);
    }
    return handler({ request, params: { ...params } });
  };
}
