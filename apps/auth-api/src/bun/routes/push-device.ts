import { NOTIFICATION_TOKEN_PATTERN } from "@codebot/contracts/notification-relay";
import { isString } from "@codebot/contracts/runtime-values";
import { Effect } from "effect";
import { readJsonObject } from "../../server/json-body";
import { apiError, bearerToken } from "../http/responses";
import type { Router } from "../http/router";
import type { AccountServices } from "../services";
import { invalidRequest, noContent, signedIn } from "./signed-in";

const CHANGES = { name: "push-device", calls: 60 };
const KINDS_LIMIT = 10;

export function registerPushDeviceRoutes(router: Router, services: AccountServices): void {
  const { invitations } = services;

  router.put(
    "/v2/me/push-device",
    signedIn(services, CHANGES, (_user, { request }) =>
      Effect.gen(function* () {
        const { token, environment, kinds } = yield* readJsonObject(request);
        if (!isString(token) || !NOTIFICATION_TOKEN_PATTERN.test(token)) return invalidRequest();
        if (environment !== "production" && environment !== "development") return invalidRequest();
        if (kinds !== undefined && !(Array.isArray(kinds) && kinds.length <= KINDS_LIMIT && kinds.every(isString)))
          return invalidRequest();
        const serverInvitations = Array.isArray(kinds) && kinds.includes("server");
        const saved = yield* invitations.savePushDevice(bearerToken(request) ?? "", {
          token,
          environment,
          serverInvitations,
        });
        return saved ? noContent() : apiError(403, "phone_session_required", "Only a phone can do this.");
      }),
    ),
  );

  router.delete(
    "/v2/me/push-device",
    signedIn(services, CHANGES, (_user, { request }) =>
      invitations.removePushDevice(bearerToken(request) ?? "").pipe(Effect.map(noContent)),
    ),
  );
}
