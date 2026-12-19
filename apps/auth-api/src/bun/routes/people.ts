import { Effect } from "effect";
import { json } from "../http/responses";
import type { Router } from "../http/router";
import type { AccountServices } from "../services";
import { signedIn } from "./signed-in";

const PEOPLE_READS = { name: "people", calls: 300 };

export function registerPeopleRoutes(router: Router, services: AccountServices): void {
  router.get(
    "/v2/people",
    signedIn(services, PEOPLE_READS, (user) => services.invitations.people(user.id).pipe(Effect.map((p) => json(p)))),
  );
}
