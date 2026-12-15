import { apiError } from "./responses";

const RETRY_AFTER_SECONDS = 60;

/** The answer of server/marketplace-request-policy.ts, without its Worker source address. */
export class MarketplaceRateLimited extends Error {
  constructor() {
    super("Too many marketplace requests. Try again later.");
    this.name = "MarketplaceRateLimited";
  }
}

export function marketplaceRateLimitResponse(): Response {
  const response = apiError(429, "rate_limited", "Too many marketplace requests. Try again later.");
  response.headers.set("Retry-After", String(RETRY_AFTER_SECONDS));
  return response;
}
