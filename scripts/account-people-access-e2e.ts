// Tests of "only people I allow": the owner decides who is in the list of people.
//   bun scripts/account-people-access-e2e.ts
import { randomBytes } from "node:crypto";
import { type DynamicRecord, isDynamicRecord } from "@codebot/contracts/runtime-values";
import {
  type AccountService,
  api,
  Checks,
  closeAll,
  errorCode,
  freePort,
  type JsonAnswer,
  objectField,
  registerHost,
  type SignalMock,
  startAccountService,
  startSignalMock,
  textField,
} from "./account-e2e-support";

const PASSWORD = "e2e-own-password-7c1d";
const WEBHOOK_SECRET = "e2e-signal-webhook-secret-with-48-bytes-minimum-0123456789";
const checks = new Checks();
const signals: SignalMock[] = [];
const services: AccountService[] = [];
let addresses = 0;

interface Person {
  token: string;
  id: string;
  email: string;
}

async function start(owner?: string, previous?: AccountService): Promise<AccountService> {
  const signal = await startSignalMock(WEBHOOK_SECRET);
  signals.push(signal);
  const service = await startAccountService({
    port: await freePort(),
    provider: null,
    clientId: "",
    clientSecret: "",
    environment: {
      ACCOUNT_TRUST_PROXY: "true",
      REMOTE_SIGNAL_URL: "ws://127.0.0.1:9/v1/signal",
      REMOTE_AUTH_WEBHOOK_URL: `${signal.origin}/internal/auth-events`,
      REMOTE_AUTH_WEBHOOK_SECRET: WEBHOOK_SECRET,
      ...(owner ? { ACCOUNT_DIRECTORY_OWNER_ID: owner } : {}),
    },
    ...(previous ? { dataDir: previous.dataDir, keys: previous.keys } : {}),
  });
  services.push(service);
  return service;
}

async function person(origin: string, name: string): Promise<Person> {
  addresses += 1;
  const email = `${name.toLowerCase()}-${randomBytes(3).toString("hex")}@example.com`;
  const answer = await api(origin, "/v1/auth/password/sign-up", {
    body: { email, password: PASSWORD, name },
    headers: { "X-Forwarded-For": `10.2.0.${addresses}` },
  });
  const token = textField(answer.body, "sessionToken");
  if (!token) throw new Error(`The account was not made: ${answer.status} ${JSON.stringify(answer.body)}`);
  return { token, id: textField(objectField(answer.body, "user"), "id"), email };
}

const list = (answer: JsonAnswer, key = "people"): DynamicRecord[] =>
  isDynamicRecord(answer.body) && Array.isArray(answer.body[key]) ? answer.body[key].filter(isDynamicRecord) : [];
const ids = (answer: JsonAnswer): string[] => list(answer).map((entry) => String(entry.userId));
const scope = (answer: JsonAnswer): string => textField(answer.body, "scope");
const is = (answer: JsonAnswer, status: number, code?: string): boolean =>
  answer.status === status && (code === undefined || errorCode(answer) === code);

async function main(): Promise<void> {
  let service = await start();
  const ada = await person(service.origin, "Ada");
  const bob = await person(service.origin, "Bob");
  const cy = await person(service.origin, "Cyrus");
  const dee = await person(service.origin, "Deedee");
  const eve = await person(service.origin, "Eve");
  const noOwner = (who: Person, path: string, body?: unknown, method?: string) =>
    api(service.origin, path, { token: who.token, ...(body ? { body } : {}), ...(method ? { method } : {}) });

  await checks.scenario("no owner is set", async () => {
    checks.add("no owner: the list of access is 403 for everybody", is(await noOwner(ada, "/v2/people/access"), 403));
    checks.add(
      "no owner: nobody can allow a person",
      is(await noOwner(ada, `/v2/people/${bob.id}/access`, { state: "allowed" }, "PUT"), 403),
    );
  });

  await service.stop();
  service = await start(ada.id, service);
  const { origin } = service;
  const as = (who: Person | null, path: string, body?: unknown, method?: string) =>
    api(origin, path, {
      ...(who ? { token: who.token } : {}),
      ...(body === undefined ? {} : { body }),
      ...(method ? { method } : {}),
    });
  const people = (who: Person) => as(who, "/v2/people");
  const allow = (who: Person, target: Person, state: string) =>
    as(who, `/v2/people/${target.id}/access`, { state }, "PUT");

  await checks.scenario("a stranger", async () => {
    for (const [path, method, body] of [
      ["/v2/people", "GET"],
      ["/v2/people/access", "GET"],
      ["/v2/people/access", "PUT", { allowNew: true }],
      [`/v2/people/${bob.id}/access`, "PUT", { state: "allowed" }],
    ] as const) {
      checks.add(
        `stranger: ${method} ${path.replace(bob.id, ":id")} is 401`,
        is(await as(null, path, body, method), 401),
      );
    }
  });

  await checks.scenario("a waiting person", async () => {
    const answer = await people(bob);
    checks.add(
      "waiting: a new account sees nobody (scope none, no list, no manage)",
      answer.status === 200 &&
        scope(answer) === "none" &&
        list(answer).length === 0 &&
        !JSON.stringify(answer.body).includes("manage"),
      answer.body,
    );
    checks.add(
      "waiting: the list of access is 403",
      is(await as(bob, "/v2/people/access"), 403, "remote_permission_denied"),
    );
    checks.add("waiting: allowing a person is 403", is(await allow(bob, cy, "allowed"), 403));
    checks.add("waiting: allowing oneself is 403", is(await allow(bob, bob, "allowed"), 403));
    const own = await registerHost(origin, bob.token, "Bob computer");
    checks.add(
      "waiting: the own computer still works",
      (await as(bob, "/v2/remote/hosts")).status === 200 && own.hostId !== "",
    );
    const hidden = await as(bob, `/v2/remote/hosts/${own.hostId}/chat-invitations`, {
      chatKey: "c1",
      chatName: "Trip",
      userId: ada.id,
    });
    const nobody = await as(bob, `/v2/remote/hosts/${own.hostId}/chat-invitations`, {
      chatKey: "c1",
      chatName: "Trip",
      userId: crypto.randomUUID(),
    });
    checks.add(
      "waiting: inviting the owner by ID answers as an ID that does not exist",
      is(hidden, 404, "person_not_found") && JSON.stringify(hidden.body) === JSON.stringify(nobody.body),
      { hidden: hidden.body, nobody: nobody.body },
    );
    const viaEmail = await as(bob, `/v2/remote/hosts/${own.hostId}/chat-invitations`, {
      chatKey: "c1",
      chatName: "Trip",
      email: cy.email,
    });
    checks.add("waiting: an invitation by email still works", viaEmail.status === 201, viaEmail.status);
  });

  await checks.scenario("the owner", async () => {
    const answer = await people(ada);
    checks.add(
      "owner: sees the waiting people, with the mark waiting, and manage",
      scope(answer) === "all" &&
        ids(answer).sort().join() === [bob.id, cy.id, dee.id, eve.id].sort().join() &&
        list(answer).every((entry) => entry.access === "waiting") &&
        isDynamicRecord(answer.body) &&
        answer.body.manage === true,
      answer.body,
    );
    const access = await as(ada, "/v2/people/access");
    checks.add(
      "owner: the list of access has name, email, state and sign-up time for each account",
      access.status === 200 &&
        list(access).length === 4 &&
        list(access).every(
          (entry) =>
            entry.access === "waiting" && typeof entry.email === "string" && typeof entry.createdAt === "number",
        ) &&
        !ids(access).includes(ada.id),
      access.body,
    );
    checks.add("owner: allowing a person is 204", is(await allow(ada, bob, "allowed"), 204));
    checks.add("owner: allowing a second person is 204", is(await allow(ada, cy, "allowed"), 204));
    checks.add("owner: refusing a person is 204", is(await allow(ada, dee, "refused"), 204));
    checks.add("owner: allowing oneself is 400", is(await allow(ada, ada, "allowed"), 400, "access_self"));
    checks.add(
      "owner: an unknown account is 404",
      is(await as(ada, `/v2/people/${crypto.randomUUID()}/access`, { state: "allowed" }, "PUT"), 404),
    );
    for (const body of [{ state: "owner" }, { state: 1 }, {}, null]) {
      checks.add(
        `owner: the body ${JSON.stringify(body)} is 400`,
        is(await as(ada, `/v2/people/${bob.id}/access`, body ?? undefined, "PUT"), 400),
      );
    }
    const after = await as(ada, "/v2/people/access");
    const states = Object.fromEntries(list(after).map((entry) => [entry.userId, entry.access]));
    checks.add(
      "owner: the list of access shows allowed, allowed, refused, waiting",
      states[bob.id] === "allowed" &&
        states[cy.id] === "allowed" &&
        states[dee.id] === "refused" &&
        states[eve.id] === "waiting",
      states,
    );
    const mine = await people(ada);
    const marks = Object.fromEntries(list(mine).map((entry) => [entry.userId, entry.access ?? "allowed"]));
    checks.add(
      "owner: the list of people has allowed and waiting accounts and no refused account",
      scope(mine) === "all" && marks[bob.id] === "allowed" && marks[eve.id] === "waiting" && !(dee.id in marks),
      marks,
    );
  });

  await checks.scenario("an allowed person", async () => {
    const answer = await people(bob);
    checks.add(
      "allowed: sees the allowed people and the owner, with name and email, and nobody else",
      scope(answer) === "all" &&
        ids(answer).sort().join() === [ada.id, cy.id].sort().join() &&
        list(answer).every((entry) => typeof entry.email === "string" && entry.access === undefined) &&
        isDynamicRecord(answer.body) &&
        answer.body.manage === undefined,
      answer.body,
    );
    checks.add("allowed: the list of access is 403", is(await as(bob, "/v2/people/access"), 403));
    checks.add("allowed: allowing a person is 403", is(await allow(bob, eve, "allowed"), 403));
    checks.add("allowed: refusing a person is 403", is(await allow(bob, cy, "refused"), 403));
    checks.add("allowed: putting oneself back is 403", is(await allow(bob, bob, "waiting"), 403));
    const own = await registerHost(origin, bob.token, "Bob chat");
    const invite = (target: Person) =>
      as(bob, `/v2/remote/hosts/${own.hostId}/chat-invitations`, {
        chatKey: "c2",
        chatName: "Plans",
        userId: target.id,
      });
    const toCy = await invite(cy);
    checks.add("allowed: invites an allowed person by ID, and the card is for the app", toCy.status === 201, toCy.body);
    const hidden = await invite(eve);
    const gone = await invite({ ...eve, id: crypto.randomUUID() });
    checks.add(
      "allowed: a waiting person cannot be invited by ID, with the answer for an ID that does not exist",
      is(hidden, 404, "person_not_found") && JSON.stringify(hidden.body) === JSON.stringify(gone.body),
      hidden.body,
    );
    const refusedOne = await invite(dee);
    checks.add("allowed: a refused person cannot be invited by ID", is(refusedOne, 404, "person_not_found"));
    const email = await as(bob, `/v2/remote/hosts/${own.hostId}/chat-invitations`, {
      chatKey: "c2",
      chatName: "Plans",
      email: eve.email,
    });
    checks.add(
      "allowed: a typed email gives only a link, as for every account (no right of the owner)",
      email.status === 201 &&
        JSON.stringify(email.body).includes('"delivery":"link"') &&
        !JSON.stringify(email.body).includes(eve.id),
      email.body,
    );
    const inbox = await as(cy, "/v2/chat-invitations");
    checks.add("allowed: the invited person gets the card", JSON.stringify(inbox.body).includes("Plans"));
  });

  await checks.scenario("a refused person", async () => {
    const answer = await people(dee);
    checks.add(
      "refused: sees nobody",
      scope(answer) === "none" && list(answer).length === 0 && is(await as(dee, "/v2/people/access"), 403),
    );
    checks.add(
      "refused: can still sign in and use the own computers",
      (await as(dee, "/v2/remote/hosts")).status === 200,
    );
    const others = await people(cy);
    checks.add("refused: is not in the list of an allowed person", !ids(others).includes(dee.id), others.body);
  });

  await checks.scenario("a card and a link reach a waiting person", async () => {
    const at = await registerHost(origin, ada.token, "Ada chat");
    const card = await as(ada, `/v2/remote/hosts/${at.hostId}/chat-invitations`, {
      chatKey: "c3",
      chatName: "Hello",
      userId: eve.id,
    });
    checks.add("owner: invites a waiting person by ID", card.status === 201, card.body);
    const id = textField(card.body, "inviteId");
    const inbox = await as(eve, "/v2/chat-invitations");
    checks.add("waiting: the card arrives", JSON.stringify(inbox.body).includes(id));
    const joined = await as(eve, `/v2/chat-invitations/${id}/accept`, {}, "POST");
    checks.add("waiting: the card can be accepted", joined.status === 200, joined.body);
    const after = await people(eve);
    checks.add(
      "waiting: after joining a chat of the owner the list stays empty",
      list(after).length === 0 && scope(after) === "none",
    );
  });

  await checks.scenario("take the permission back", async () => {
    checks.add("owner: puts an allowed person back to waiting", is(await allow(ada, bob, "waiting"), 204));
    const now = await people(bob);
    checks.add("removed: sees nobody at the next read", scope(now) === "none" && list(now).length === 0, now.body);
    checks.add("removed: is not in the list of the others", !ids(await people(cy)).includes(bob.id));
    checks.add(
      "removed: the own computers and the chat that was joined stay",
      (await as(bob, "/v2/remote/hosts")).status === 200,
    );
    const state = list(await as(ada, "/v2/people/access")).find((entry) => entry.userId === bob.id)?.access;
    checks.add("removed: the owner sees the account as waiting", state === "waiting", state);
    checks.add(
      "owner: allows the person again",
      is(await allow(ada, bob, "allowed"), 204) && ids(await people(bob)).includes(cy.id),
    );
  });

  await checks.scenario("allow new people automatically", async () => {
    const choose = (who: Person | null, allowNew: unknown) => as(who, "/v2/people/access", { allowNew }, "PUT");
    const chosen = async () => {
      const answer = await as(ada, "/v2/people/access");
      return isDynamicRecord(answer.body) ? answer.body.allowNew : undefined;
    };
    const stateOf = async (who: Person) =>
      list(await as(ada, "/v2/people/access")).find((entry) => entry.userId === who.id)?.access;
    checks.add("switch: it is off at the start", (await chosen()) === false);
    checks.add("switch: a stranger gets 401", is(await choose(null, true), 401));
    checks.add("switch: a waiting person gets 403", is(await choose(eve, true), 403));
    checks.add("switch: an allowed person gets 403", is(await choose(cy, true), 403));
    checks.add("switch: a refused person gets 403", is(await choose(dee, true), 403));
    for (const bad of [1, "true", null]) {
      checks.add(`switch: the value ${JSON.stringify(bad)} is 400`, is(await choose(ada, bad), 400));
    }
    checks.add("switch: it is still off after the refused changes", (await chosen()) === false);
    const before = await person(origin, "Fay");
    checks.add("switch off: a new account waits and sees nobody", scope(await people(before)) === "none");
    checks.add("switch: the owner turns it on", is(await choose(ada, true), 204) && (await chosen()) === true);
    const gus = await person(origin, "Gus");
    const seen = await people(gus);
    checks.add(
      "switch on: a new account is allowed at once and sees only allowed people and the owner",
      scope(seen) === "all" && ids(seen).sort().join() === [ada.id, bob.id, cy.id].sort().join(),
      seen.body,
    );
    checks.add("switch on: the others see the new account", ids(await people(cy)).includes(gus.id));
    checks.add("switch on: the new account gets no right of the owner", is(await choose(gus, false), 403));
    checks.add(
      "switch on: accounts that exist keep their state",
      (await stateOf(before)) === "waiting" && (await stateOf(eve)) === "waiting" && (await stateOf(dee)) === "refused",
    );
    checks.add(
      "switch on: the owner can still take the permission back",
      is(await allow(ada, gus, "waiting"), 204) && scope(await people(gus)) === "none",
    );
    await service.stop();
    service = await start(ada.id, service);
    const kept = await api(service.origin, "/v2/people/access", { token: ada.token });
    checks.add("switch: a restart keeps it", isDynamicRecord(kept.body) && kept.body.allowNew === true);
    const off = await api(service.origin, "/v2/people/access", {
      token: ada.token,
      body: { allowNew: false },
      method: "PUT",
    });
    const hal = await person(service.origin, "Hal");
    const halSees = await api(service.origin, "/v2/people", { token: hal.token });
    checks.add("switch: off again, a new account waits", is(off, 204) && scope(halSees) === "none");
  });

  await checks.scenario("a restart keeps the answers", async () => {
    await service.stop();
    service = await start(ada.id, service);
    const again = await api(service.origin, "/v2/people", { token: cy.token });
    checks.add("restart: an allowed person still sees the list", scope(again) === "all" && ids(again).includes(bob.id));
  });
}

try {
  await checks.scenario("people access", main);
} finally {
  await closeAll({ services });
  for (const signal of signals) await signal.close().catch(() => undefined);
}
process.exitCode = (await checks.writeReport("people-access")) ? 0 : 1;
