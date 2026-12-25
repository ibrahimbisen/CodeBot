import type { OptionalRouteCodec } from "./admin-wire";
import { adminRoute, boolean, count, empty, fields, list, nullable, oneOf, string } from "./admin-wire";
import { PROVIDER_ACCOUNT_ID } from "./provider-accounts-v1";

export const PROVIDER_ACCOUNT_USE_CAPABILITY = "provider-account-use-v1";

export const PROVIDER_ACCOUNT_USE_ROUTES = {
  list: "/v1/admin/providers/accounts/use",
  update: "/v1/admin/providers/accounts/use/update",
} as const;

const PROVIDER_LIMIT = 64;
const ACCOUNTS_PER_PROVIDER = 20;
const AGENT_LIMIT = 1_000;
const provider = string(PROVIDER_LIMIT);
const accounts = list(PROVIDER_ACCOUNT_ID, ACCOUNTS_PER_PROVIDER);
const blocked = list(
  fields({
    accountId: PROVIDER_ACCOUNT_ID,
    reason: oneOf("limit", "signed-out", "not-ready"),
    resetsAt: nullable(count),
  }),
  ACCOUNTS_PER_PROVIDER,
);

export const PROVIDER_ACCOUNT_USE_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [
    PROVIDER_ACCOUNT_USE_ROUTES.list,
    adminRoute(
      empty,
      fields({
        uses: list(
          fields({
            provider,
            inUse: nullable(PROVIDER_ACCOUNT_ID),
            waiting: list(string(128), AGENT_LIMIT),
            blocked,
            paid: accounts,
            moved: count,
            fixed: count,
          }),
          PROVIDER_LIMIT,
        ),
      }),
    ),
  ],
  [
    PROVIDER_ACCOUNT_USE_ROUTES.update,
    adminRoute(fields({ provider, accountId: PROVIDER_ACCOUNT_ID }, { acceptCost: boolean }), empty),
  ],
]);
