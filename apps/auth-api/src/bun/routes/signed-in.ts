import { Effect } from "effect";
import { runApiEffect } from "../../server/effect-runtime";
import type { AuthUser } from "../../server/types";
import { apiError, bearerToken } from "../http/responses";
import type { RouteHandler } from "../http/router";
import { enforceRateLimit, RateLimited } from "../login/rate-limit";
import type { AccountServices } from "../services";

type Context = Parameters<RouteHandler>[0];

export interface RequestLimit {
  name: string;
  calls: number;
}

export function invalidRequest(): Response {
  return apiError(400, "invalid_request", "The request is invalid.");
}

export function noContent(): Response {
  return new Response(null, { status: 204, headers: { "Cache-Control": "no-store" } });
}

export function signedIn<E>(
  services: AccountServices,
  limit: RequestLimit,
  handle: (user: AuthUser, context: Context) => Effect.Effect<Response, E>,
): RouteHandler {
  return async (context) => {
    try {
      return await runApiEffect(
        Effect.gen(function* () {
          const token = bearerToken(context.request);
          const user = token ? yield* services.auth.authenticate(token) : null;
          if (!user) return apiError(401, "unauthorized", "Sign in is required.");
          yield* services.guard.requireFreshUser(user.id);
          yield* enforceRateLimit(services.database, `${limit.name}:user:${user.id}`, limit.calls, Date.now());
          return yield* handle(user, context);
        }),
      );
    } catch (error) {
      if (error instanceof RateLimited) {
        const response = apiError(429, "rate_limited", "Too many requests. Try again later.");
        response.headers.set("Retry-After", String(error.retryAfterSeconds));
        return response;
      }
      return services.respondToError(error);
    }
  };
}
