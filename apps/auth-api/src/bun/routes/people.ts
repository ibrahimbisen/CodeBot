import { PERSON_ACCESS_STATES } from "@codebot/contracts/chat-invitations";
import { isBoolean, isOneOf } from "@codebot/contracts/runtime-values";
import { Effect } from "effect";
import { readJsonObject } from "../../server/json-body";
import { json } from "../http/responses";
import type { Router } from "../http/router";
import type { AccountServices } from "../services";
import { invalidRequest, noContent, signedIn } from "./signed-in";

const PEOPLE_READS = { name: "people", calls: 300 };
const ACCESS_CHANGES = { name: "people-access", calls: 120 };
const IDENTIFIER_LIMIT = 128;

export function registerPeopleRoutes(router: Router, services: AccountServices): void {
  router.get(
    "/v2/people",
    signedIn(services, PEOPLE_READS, (user) => services.invitations.people(user.id).pipe(Effect.map((p) => json(p)))),
  );

  router.get(
    "/v2/people/access",
    signedIn(services, PEOPLE_READS, (user) =>
      services.invitations.peopleAccess(user.id).pipe(Effect.map((list) => json(list))),
    ),
  );

  router.put(
    "/v2/people/access",
    signedIn(services, ACCESS_CHANGES, (user, { request }) =>
      Effect.gen(function* () {
        const { allowNew } = yield* readJsonObject(request);
        if (!isBoolean(allowNew)) return invalidRequest();
        yield* services.invitations.setAllowNew(user.id, allowNew);
        return noContent();
      }),
    ),
  );

  router.put(
    "/v2/people/:userId/access",
    signedIn(services, ACCESS_CHANGES, (user, { request, params }) =>
      Effect.gen(function* () {
        const { userId } = params;
        const { state } = yield* readJsonObject(request);
        if (!userId || userId.length > IDENTIFIER_LIMIT || !isOneOf(PERSON_ACCESS_STATES, state)) {
          return invalidRequest();
        }
        yield* services.invitations.setPersonAccess(user.id, userId, state);
        return noContent();
      }),
    ),
  );
}
