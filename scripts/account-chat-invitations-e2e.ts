import { Database } from "bun:sqlite";
import { randomBytes } from "node:crypto";
import { join } from "node:path";
import { type DynamicRecord, isDynamicRecord } from "@codebot/contracts/runtime-values";
import {
  type AccountService,
  api,
  Checks,
  closeAll,
  errorCode,
  freePort,
  type JsonAnswer,
  numberField,
  objectField,
  ROOT,
  registerHost,
  type SignalMock,
  startAccountService,
  startSignalMock,
  textField,
  waitFor,
} from "./account-e2e-support";

const PASSWORD = "e2e-own-password-7c1d";
const WEBHOOK_SECRET = "e2e-signal-webhook-secret-with-48-bytes-minimum-0123456789";
const ADMIN_ENTRY = join(ROOT, "apps", "auth-api", "src", "bun", "admin.ts");
const HOUR = 60 * 60_000;
const DAY = 24 * HOUR;

const checks = new Checks();
const services: AccountService[] = [];
const signals: SignalMock[] = [];
let addresses = 0;

interface Person {
  token: string;
  id: string;
  email: string;
  name: string;
}

interface Host {
  hostId: string;
  owner: Person;
}

function address(): string {
  addresses += 1;
  return `10.1.${Math.floor(addresses / 250)}.${addresses % 250}`;
}

async function settled(signal: SignalMock): Promise<number> {
  let count = -1;
  while (count !== signal.events.length) {
    count = signal.events.length;
    await Bun.sleep(400);
  }
  return count;
}

async function person(origin: string, name: string): Promise<Person> {
  const email = `${name.toLowerCase()}-${randomBytes(3).toString("hex")}@example.com`;
  const answer = await api(origin, "/v1/auth/password/sign-up", {
    body: { email, password: PASSWORD, name },
    headers: { "X-Forwarded-For": address() },
  });
  const token = textField(answer.body, "sessionToken");
  if (!token) throw new Error(`The account was not made: ${answer.status}`);
  return { token, id: textField(objectField(answer.body, "user"), "id"), email, name };
}

async function host(origin: string, owner: Person): Promise<Host> {
  return { hostId: (await registerHost(origin, owner.token, "Chat address")).hostId, owner };
}

function listOf(value: unknown, key: string): DynamicRecord[] {
  return isDynamicRecord(value) && Array.isArray(value[key]) ? value[key].filter(isDynamicRecord) : [];
}

function client(origin: string) {
  const call = (path: string, who: Person | null, body?: unknown, method?: string) =>
    api(origin, path, {
      ...(who ? { token: who.token } : {}),
      ...(body === undefined ? {} : { body }),
      ...(method ? { method } : {}),
    });
  return {
    call,
    people: (who: Person) => call("/v2/people", who),
    invite: (at: Host, target: DynamicRecord, chatKey = "chat-1", chatName = "Design", who = at.owner) =>
      call(`/v2/remote/hosts/${at.hostId}/chat-invitations`, who, { chatKey, chatName, ...target }),
    inbox: async (who: Person) => listOf((await call("/v2/chat-invitations", who)).body, "invitations"),
    sent: async (who: Person, chatKey = "chat-1") =>
      listOf((await call(`/v2/chat-invitations/sent?chatKey=${chatKey}`, who)).body, "invitations"),
    accept: (who: Person, inviteId: string) => call(`/v2/chat-invitations/${inviteId}/accept`, who, undefined, "POST"),
    decline: (who: Person, inviteId: string, block?: boolean) =>
      call(`/v2/chat-invitations/${inviteId}/decline`, who, block === undefined ? {} : { block }),
    seen: (who: Person, inviteIds: string[]) => call("/v2/chat-invitations/seen", who, { inviteIds }),
    claim: (who: Person, token: string) => call("/v2/chat-invitations/claim", who, { token }),
    cancel: (who: Person, inviteId: string) => call(`/v2/remote/invites/${inviteId}`, who, undefined, "DELETE"),
    acceptToken: (who: Person, token: string) => call("/v2/remote/invites/accept", who, { token }),
    preview: (token: string) => call("/v2/remote/invites/preview", null, { token }),
    hosts: async (who: Person) => listOf((await call("/v2/remote/hosts", who)).body, "hosts").map((h) => h.hostId),
    block: (who: Person, other: string, on: boolean) =>
      call(`/v2/chat-invitations/blocks/${other}`, who, undefined, on ? "PUT" : "DELETE"),
    blocks: async (who: Person) => listOf((await call("/v2/chat-invitations/blocks", who)).body, "people"),
    removeMember: async (at: Host, who: Person) => {
      const members = listOf((await call(`/v2/remote/hosts/${at.hostId}/members`, at.owner)).body, "members");
      const membership = textField(
        members.find((entry) => entry.email === who.email),
        "membershipId",
      );
      return call(`/v2/remote/hosts/${at.hostId}/members/${membership}`, at.owner, undefined, "DELETE");
    },
  };
}

function inviteId(answer: JsonAnswer): string {
  return textField(answer.body, "inviteId");
}

function is(answer: JsonAnswer, status: number, code?: string): boolean {
  return answer.status === status && (code === undefined || errorCode(answer) === code);
}

async function start(environment: Record<string, string>, previous?: AccountService): Promise<AccountService> {
  const service = await startAccountService({
    port: await freePort(),
    provider: null,
    clientId: "",
    clientSecret: "",
    environment: { ACCOUNT_TRUST_PROXY: "true", ...environment },
    ...(previous ? { dataDir: previous.dataDir, keys: previous.keys } : {}),
  });
  services.push(service);
  return service;
}

function change(service: AccountService, sql: string, ...values: (string | number)[]): void {
  const database = new Database(join(service.dataDir, "account.sqlite"));
  database.exec("PRAGMA busy_timeout = 5000");
  database.query(sql).run(...values);
  database.close();
}

function confirmEmail(service: AccountService, who: Person): void {
  change(service, "INSERT INTO account_confirmed_emails VALUES (?, ?, ?)", who.id, who.email, Date.now());
}

function withoutChangingValues(answer: JsonAnswer, email: string): string {
  const record = isDynamicRecord(answer.body) ? answer.body : {};
  const invitation = objectField(record, "invitation") ?? {};
  const same = {
    ...record,
    inviteId: "id",
    token: "token",
    expiresAt: 0,
    invitation: { ...invitation, inviteId: "id", createdAt: 0, stateAt: 0, expiresAt: 0 },
  };
  return `${answer.status} ${JSON.stringify(same)}`.replaceAll(email, "email");
}

async function theService(): Promise<void> {
  const signal = await startSignalMock(WEBHOOK_SECRET);
  signals.push(signal);
  const signalSettings = {
    REMOTE_SIGNAL_URL: "ws://127.0.0.1:9/v1/signal",
    REMOTE_AUTH_WEBHOOK_URL: `${signal.origin}/internal/auth-events`,
    REMOTE_AUTH_WEBHOOK_SECRET: WEBHOOK_SECRET,
  };
  let service = await start(signalSettings);
  let origin = service.origin;
  let c = client(origin);
  const ada = await person(origin, "Ada");
  const bob = await person(origin, "Bob");
  const eve = await person(origin, "Eve");

  await checks.scenario("directory with no owner", async () => {
    const answers = await Promise.all([ada, bob, eve].map((who) => c.people(who)));
    checks.add(
      "people: with no owner set, nobody sees another account",
      answers.every(
        (a) => a.status === 200 && textField(a.body, "scope") === "known" && listOf(a.body, "people").length === 0,
      ),
      answers.map((a) => a.body),
    );
    const at = await host(origin, ada);
    const guessed = await c.invite(at, { userId: bob.id });
    const nobody = await c.invite(at, { userId: crypto.randomUUID() });
    checks.add(
      "people: an account ID that the caller may not see answers as an ID that does not exist",
      is(guessed, 404, "person_not_found") && JSON.stringify(guessed.body) === JSON.stringify(nobody.body),
      { guessed, nobody },
    );
  });

  const admin = Bun.spawnSync([process.execPath, ADMIN_ENTRY, "directory-owner", "--email", ada.email], {
    env: { ...process.env, ACCOUNT_DATA_DIR: service.dataDir },
  });
  checks.add("admin: directory-owner prints only the account ID", admin.stdout.toString().trim() === ada.id);
  await service.stop();
  service = await start({ ...signalSettings, ACCOUNT_DIRECTORY_OWNER_ID: ada.id }, service);
  origin = service.origin;
  c = client(origin);

  await checks.scenario("directory", async () => {
    const all = await c.people(ada);
    const people = listOf(all.body, "people");
    checks.add(
      "people: the owner of the service sees all other accounts, not the own one",
      textField(all.body, "scope") === "all" &&
        people.map((entry) => entry.userId).join() === [bob.id, eve.id].join() &&
        people.every((entry) => entry.known === false && entry.unconfirmed === true),
      all.body,
    );
    change(service, "UPDATE users SET created_at = ? WHERE id = ?", Date.now() - 8 * DAY, bob.id);
    change(service, "UPDATE account_identities SET status = 'blocked' WHERE user_id = ?", eve.id);
    const later = listOf((await c.people(ada)).body, "people");
    checks.add(
      "people: an old account stays marked as not confirmed, and an account that cannot sign in is not listed",
      later.length === 1 && later[0]?.userId === bob.id && later[0]?.unconfirmed === true,
      later,
    );
    confirmEmail(service, bob);
    checks.add(
      "people: a confirmed email takes the mark away",
      listOf((await c.people(ada)).body, "people")[0]?.unconfirmed === false,
    );
    change(service, "UPDATE account_identities SET status = 'active' WHERE user_id = ?", eve.id);
    const stranger = await c.people(eve);
    checks.add(
      "people: a stranger gets an empty list",
      stranger.status === 200 && listOf(stranger.body, "people").length === 0,
      stranger.body,
    );
    checks.add("people: no sign-in is 401", is(await c.call("/v2/people", null), 401, "unauthorized"));
    const config = await c.call("/v2/chat-invitations/config", null);
    checks.add(
      "config: answers with no sign-in",
      config.status === 200 && JSON.stringify(config.body) === '{"version":1,"email":false,"serverInvitations":true}',
      config.body,
    );
  });

  await checks.scenario("invite, read, see, accept", async () => {
    const at = await host(origin, ada);
    const before = await settled(signal);
    const made = await c.invite(at, { userId: bob.id });
    const id = inviteId(made);
    const invitation = objectField(made.body, "invitation");
    checks.add(
      "create: 201 with the token and the state sent",
      made.status === 201 &&
        textField(made.body, "token").length >= 32 &&
        textField(made.body, "email") === bob.email &&
        invitation?.state === "sent" &&
        invitation.delivery === "app" &&
        invitation.userId === bob.id &&
        numberField(made.body, "expiresAt") > Date.now() + 29 * DAY,
      made.body,
    );
    await waitFor("the events of an invitation", async () => {
      const users = signal.events.slice(before).map((event) => event.body.userId);
      return users.includes(ada.id) && users.includes(bob.id);
    });
    checks.add(
      "create: both accounts get the known event",
      signal.events.slice(before).every((event) => event.body.type === "account-servers-changed"),
      signal.events.slice(before).map((event) => event.body),
    );
    const inbox = await c.inbox(bob);
    const from = objectField(inbox[0], "from");
    checks.add(
      "inbox: the invited person reads the invitation, with the name and not the email of the inviter",
      inbox.length === 1 &&
        inbox[0]?.inviteId === id &&
        inbox[0]?.hostId === at.hostId &&
        inbox[0]?.chatName === "Design" &&
        from?.name === "Ada" &&
        !JSON.stringify(inbox).includes(ada.email),
      inbox,
    );
    checks.add("sent: delivered after the read", (await c.sent(ada))[0]?.state === "delivered");
    checks.add("inbox: nobody else reads it", (await c.inbox(eve)).length === 0 && (await c.inbox(ada)).length === 0);
    checks.add(
      "seen: another account changes nothing",
      is(await c.seen(eve, [id]), 204) && (await c.sent(ada))[0]?.state === "delivered",
    );
    const seen = await c.seen(bob, [id]);
    const first = (await c.sent(ada))[0];
    await c.seen(bob, [id]);
    checks.add(
      "seen: set once",
      seen.status === 204 && first?.state === "seen" && (await c.sent(ada))[0]?.stateAt === first?.stateAt,
      first,
    );
    const stolen = await c.accept(eve, id);
    const unknown = await c.accept(eve, crypto.randomUUID());
    checks.add(
      "attack: the invitation of another person and a guessed ID give the same 404",
      is(stolen, 404, "invite_invalid") &&
        JSON.stringify(stolen.body) === JSON.stringify(unknown.body) &&
        (await c.hosts(eve)).length === 0,
      stolen,
    );
    checks.add("attack: another person cannot decline it", is(await c.decline(eve, id), 404, "invite_invalid"));
    checks.add("attack: another person cannot cancel it", (await c.cancel(eve, id)).status === 403);
    checks.add("attack: the sent list of another person is empty", (await c.sent(eve)).length === 0);
    const [one, two] = await Promise.all([c.accept(bob, id), c.accept(bob, id)]);
    checks.add(
      "accept: two at the same time and a repeat give the same answer",
      one.status === 200 &&
        JSON.stringify(one.body) === JSON.stringify(two.body) &&
        JSON.stringify((await c.accept(bob, id)).body) === JSON.stringify(one.body) &&
        textField(one.body, "hostId") === at.hostId &&
        textField(one.body, "role") === "member",
      { one, two },
    );
    const joined = (await c.sent(ada))[0];
    checks.add(
      "accept: the state is joined, the card is gone, the person has the address",
      joined?.state === "joined" && (await c.inbox(bob)).length === 0 && (await c.hosts(bob)).includes(at.hostId),
      joined,
    );
    checks.add(
      "create: a person in the chat is 409",
      is(await c.invite(at, { userId: bob.id }), 409, "already_joined"),
    );
    checks.add("create: oneself is 400", is(await c.invite(at, { userId: ada.id }), 400, "invite_self"));
    const waitingBob = await c.people(bob);
    checks.add(
      "people: a waiting person sees nobody, also after joining a chat of the owner",
      textField(waitingBob.body, "scope") === "none" && listOf(waitingBob.body, "people").length === 0,
      waitingBob.body,
    );
    change(
      service,
      "INSERT INTO account_access(user_id, state, decided_at) VALUES (?, 'allowed', ?)",
      bob.id,
      Date.now(),
    );
    const knownByBob = listOf((await c.people(bob)).body, "people");
    checks.add(
      "people: an allowed person sees the owner, who shares the address, and no waiting person",
      knownByBob.length === 1 && knownByBob[0]?.userId === ada.id && knownByBob[0]?.known === true,
      knownByBob,
    );
    change(service, "DELETE FROM account_access WHERE user_id = ?", bob.id);
    await c.removeMember(at, bob);
    checks.add(
      "attack: a removed person cannot use the old invitation",
      is(await c.accept(bob, id), 404, "invite_invalid"),
    );
    checks.add("people: a removed person sees nobody again", listOf((await c.people(bob)).body, "people").length === 0);
    const again = await c.invite(at, { userId: bob.id });
    checks.add(
      "create: a removed person can be invited again and joins",
      again.status === 201 && (await c.accept(bob, inviteId(again))).status === 200,
    );
  });

  await checks.scenario("removed with an open invitation", async () => {
    const at = await host(origin, ada);
    const open = await c.invite(at, { userId: bob.id }, "chat-r");
    const link = await c.call(`/v2/remote/hosts/${at.hostId}/invites`, ada, { role: "member" });
    await c.acceptToken(bob, textField(link.body, "token"));
    await c.removeMember(at, bob);
    checks.add(
      "attack: an invitation from before the removal is not shown and gives no access",
      (await c.inbox(bob)).length === 0 &&
        is(await c.accept(bob, inviteId(open)), 404, "invite_invalid") &&
        is(await c.acceptToken(bob, textField(open.body, "token")), 404, "invite_invalid"),
    );
  });

  await checks.scenario("cancel, replace, expire", async () => {
    const at = await host(origin, ada);
    const first = await c.invite(at, { userId: bob.id }, "chat-2");
    const second = await c.invite(at, { userId: bob.id }, "chat-2");
    checks.add(
      "create: a new invitation replaces the old one",
      (await c.inbox(bob)).map((entry) => entry.inviteId).join() === inviteId(second) &&
        (await c.sent(ada, "chat-2")).length === 1 &&
        is(await c.accept(bob, inviteId(first)), 404) &&
        is(await c.acceptToken(bob, textField(first.body, "token")), 404),
    );
    const cancelled = await c.cancel(ada, inviteId(second));
    checks.add(
      "cancel: not shown, not listed, and dead by ID and by link",
      cancelled.status === 204 &&
        (await c.inbox(bob)).length === 0 &&
        (await c.sent(ada, "chat-2")).length === 0 &&
        is(await c.accept(bob, inviteId(second)), 404, "invite_invalid") &&
        is(await c.acceptToken(bob, textField(second.body, "token")), 404, "invite_invalid") &&
        is(await c.claim(bob, textField(second.body, "token")), 404, "invite_invalid"),
    );
    const third = await c.invite(at, { userId: bob.id }, "chat-2");
    change(service, "UPDATE remote_invites SET expires_at = ? WHERE invite_id = ?", Date.now() - 1, inviteId(third));
    change(service, "UPDATE chat_invitations SET expires_at = ? WHERE invite_id = ?", Date.now() - 1, inviteId(third));
    checks.add(
      "expire: not shown, dead, and listed as expired",
      (await c.inbox(bob)).length === 0 &&
        is(await c.accept(bob, inviteId(third)), 404, "invite_invalid") &&
        (await c.sent(ada, "chat-2"))[0]?.state === "expired",
    );
    const removedHost = await c.call(`/v2/remote/hosts/${at.hostId}`, ada, undefined, "DELETE");
    checks.add(
      "expire: still listed after the address was removed",
      removedHost.status === 204 && (await c.sent(ada, "chat-2"))[0]?.state === "expired",
    );
    checks.add(
      "cancel: the inviter removes the line also after the address was removed",
      is(await c.cancel(ada, inviteId(third)), 204) && (await c.sent(ada, "chat-2")).length === 0,
    );
    const gone = await host(origin, ada);
    const open = await c.invite(gone, { userId: bob.id }, "chat-3");
    await c.call(`/v2/remote/hosts/${gone.hostId}`, ada, undefined, "DELETE");
    checks.add(
      "address removed: the open invitation counts as cancelled",
      (await c.inbox(bob)).length === 0 &&
        (await c.sent(ada, "chat-3")).length === 0 &&
        is(await c.accept(bob, inviteId(open)), 404, "invite_invalid"),
    );
  });

  await checks.scenario("decline and block", async () => {
    const at = await host(origin, ada);
    const made = await c.invite(at, { userId: bob.id }, "chat-4");
    const id = inviteId(made);
    const declined = await c.decline(bob, id);
    checks.add(
      "decline: 204, also the second time, and the card, the ID and the link are dead",
      declined.status === 204 &&
        (await c.decline(bob, id)).status === 204 &&
        (await c.inbox(bob)).length === 0 &&
        is(await c.accept(bob, id), 404, "invite_invalid") &&
        is(await c.acceptToken(bob, textField(made.body, "token")), 404, "invite_invalid"),
    );
    checks.add("decline: the inviter sees it", (await c.sent(ada, "chat-4"))[0]?.state === "declined");
    checks.add(
      "decline: no new invitation for 24 hours",
      is(await c.invite(at, { userId: bob.id }, "chat-4"), 429, "invite_declined"),
    );
    for (const round of [2, 3]) {
      change(
        service,
        "UPDATE chat_invitations SET declined_at = declined_at - ? WHERE chat_key = 'chat-4' AND declined_at IS NOT NULL",
        25 * HOUR,
      );
      const next = await c.invite(at, { userId: bob.id }, "chat-4");
      checks.add(`decline: after 24 hours, invitation ${round} is possible`, next.status === 201, next);
      await c.decline(bob, inviteId(next));
    }
    change(
      service,
      "UPDATE chat_invitations SET declined_at = declined_at - ? WHERE chat_key = 'chat-4' AND declined_at IS NOT NULL",
      25 * HOUR,
    );
    checks.add(
      "decline: after 3 declines no more",
      is(await c.invite(at, { userId: bob.id }, "chat-4"), 429, "invite_declined"),
    );
    const list = await c.sent(ada, "chat-4");
    checks.add("sent: one line for each person", list.length === 1 && list[0]?.state === "declined", list);

    const other = await c.invite(at, { userId: bob.id }, "chat-5");
    const visible = await c.invite(at, { userId: bob.id }, "chat-6");
    const blocked = await c.decline(bob, inviteId(other), true);
    const people = await c.blocks(bob);
    checks.add(
      "block: the person is in the list with a name and no email",
      blocked.status === 204 && JSON.stringify(people) === JSON.stringify([{ userId: ada.id, name: "Ada" }]),
      people,
    );
    const later = await c.invite(at, { userId: bob.id }, "chat-7");
    checks.add(
      "block: open and new invitations are not shown, and the ID does not work",
      (await c.inbox(bob)).length === 0 &&
        later.status === 201 &&
        is(await c.accept(bob, inviteId(visible)), 404, "invite_invalid") &&
        is(await c.accept(bob, inviteId(later)), 404, "invite_invalid"),
    );
    await c.seen(bob, [inviteId(later)]);
    checks.add("block: the inviter sees only sent", (await c.sent(ada, "chat-7"))[0]?.state === "sent");
    checks.add(
      "block: only for a person who has invited the caller",
      is(await c.block(bob, eve.id, true), 404, "person_not_found") &&
        is(await c.block(bob, crypto.randomUUID(), true), 404, "person_not_found") &&
        is(await c.block(bob, ada.id, true), 204),
    );
    await c.block(bob, ada.id, false);
    checks.add(
      "unblock: the open invitations show again, newest first",
      (await c.inbox(bob)).map((entry) => entry.inviteId).join() === [inviteId(later), inviteId(visible)].join() &&
        (await c.blocks(bob)).length === 0,
    );
    for (const entry of await c.inbox(bob)) await c.cancel(ada, textField(entry, "inviteId"));
  });

  await checks.scenario("invite by email", async () => {
    const carol = await person(origin, "Carol");
    const at = await host(origin, carol);
    const nobody = `nobody-${randomBytes(3).toString("hex")}@example.com`;
    const known = await c.invite(at, { email: ` ${bob.email.toUpperCase()} ` });
    const unknown = await c.invite(at, { email: nobody });
    checks.add(
      "email: the same answer with and without an account",
      known.status === 201 && withoutChangingValues(known, bob.email) === withoutChangingValues(unknown, nobody),
      { known: known.body, unknown: unknown.body },
    );
    const id = inviteId(known);
    const before = await settled(signal);
    checks.add("email: an account gets the card", (await c.inbox(bob))[0]?.inviteId === id);
    await c.seen(bob, [id]);
    const compare = async () => {
      const list = await c.sent(carol);
      const view = (email: string) => {
        const entry = list.find((item) => item.email === email) ?? {};
        return JSON.stringify({ ...entry, inviteId: "", email: "", stateAt: 0, createdAt: 0, expiresAt: 0 });
      };
      const server = listOf((await c.call(`/v2/remote/hosts/${at.hostId}/invites`, carol)).body, "invites");
      const old = (inviteIdentifier: string) =>
        JSON.stringify({
          ...server.find((item) => item.inviteId === inviteIdentifier),
          inviteId: "",
          email: "",
          expiresAt: 0,
        });
      const link = async (answer: JsonAnswer) => {
        const preview = await c.preview(textField(answer.body, "token"));
        return `${preview.status} ${JSON.stringify({ ...objectField({ body: preview.body }, "body"), inviteId: "", expiresAt: 0 })}`;
      };
      return (
        view(bob.email) === view(nobody) &&
        old(id) === old(inviteId(unknown)) &&
        (await link(known)) === (await link(unknown))
      );
    };
    checks.add("email: after the card was seen, no route shows a difference", await compare(), await c.sent(carol));
    await c.decline(bob, id);
    checks.add("email: after a decline, no route shows a difference", await compare(), await c.sent(carol));
    await settled(signal);
    const quiet = signal.events.slice(before).every((event) => event.body.userId !== carol.id);
    checks.add(
      "email: seen and declined send no event to the inviter",
      quiet,
      signal.events.slice(before).map((event) => [event.body, event.body.userId === carol.id]),
    );
    checks.add(
      "email: a declined link does not work for the person",
      is(await c.acceptToken(bob, textField(known.body, "token")), 404, "invite_invalid"),
    );
    const again = await c.invite(at, { email: bob.email });
    checks.add(
      "email: a new one after a decline answers the same and is not shown",
      withoutChangingValues(again, bob.email) === withoutChangingValues(unknown, nobody) &&
        (await c.inbox(bob)).length === 0,
      again.body,
    );
    const nobodyAgain = await c.invite(at, { email: nobody });
    const oldLinks = await Promise.all([known, unknown].map((answer) => c.preview(textField(answer.body, "token"))));
    checks.add(
      "email: after a second invitation the first link is dead, with and without an account",
      nobodyAgain.status === 201 && oldLinks.every((answer) => is(answer, 404, "invite_invalid")),
      oldLinks,
    );
    checks.add("email: oneself is 400", is(await c.invite(at, { email: carol.email }), 400, "invite_self"));

    const at2 = await host(origin, carol);
    const open = await c.invite(at2, { email: bob.email }, "chat-e2");
    checks.add("email: accept works by ID", (await c.accept(bob, inviteId(open))).status === 200);
    const joined = (await c.sent(carol, "chat-e2"))[0];
    checks.add(
      "email: the account shows after the person joined",
      joined?.state === "joined" && joined.userId === bob.id && joined.name === "Bob",
      joined,
    );
  });

  await checks.scenario("somebody signs up later with an invited email", async () => {
    const at = await host(origin, ada);
    const email = `late-${randomBytes(3).toString("hex")}@example.com`;
    const made = await c.invite(at, { email }, "chat-late");
    checks.add(
      "owner of the service: an email with no account has delivery link",
      objectField(made.body, "invitation")?.delivery === "link",
      made.body,
    );
    const answer = await api(origin, "/v1/auth/password/sign-up", {
      body: { email, password: PASSWORD, name: "Late" },
      headers: { "X-Forwarded-For": address() },
    });
    const late: Person = {
      token: textField(answer.body, "sessionToken"),
      id: textField(objectField(answer.body, "user"), "id"),
      email,
      name: "Late",
    };
    const token = textField(made.body, "token");
    checks.add(
      "attack: the new account does not get the card and cannot accept by ID",
      (await c.inbox(late)).length === 0 && is(await c.accept(late, inviteId(made)), 404, "invite_invalid"),
    );
    checks.add("claim: another account is 403", is(await c.claim(eve, token), 403, "invite_email_mismatch"));
    checks.add("claim: a wrong token is 404", is(await c.claim(late, `${token}x`), 404, "invite_invalid"));
    const claimed = await c.claim(late, token);
    checks.add(
      "claim: with the link the person gets the card and can accept",
      claimed.status === 200 &&
        objectField(claimed.body, "invitation")?.inviteId === inviteId(made) &&
        (await c.inbox(late)).length === 1 &&
        (await c.accept(late, inviteId(made))).status === 200,
      claimed.body,
    );
  });

  await checks.scenario("links of old apps", async () => {
    const at = await host(origin, ada);
    const made = await c.invite(at, { userId: bob.id }, "chat-old", "Old way");
    const token = textField(made.body, "token");
    const preview = await c.preview(token);
    checks.add(
      "preview: the old fields and the chat and the inviter",
      preview.status === 200 &&
        textField(preview.body, "hostName") === "Chat address" &&
        textField(preview.body, "chatName") === "Old way" &&
        textField(preview.body, "fromName") === "Ada",
      preview.body,
    );
    checks.add("old link: another account is 403", is(await c.acceptToken(eve, token), 403, "invite_email_mismatch"));
    const accepted = await c.acceptToken(bob, token);
    checks.add(
      "old link: accept works and sets joined",
      accepted.status === 200 &&
        (await c.sent(ada, "chat-old"))[0]?.state === "joined" &&
        (await c.inbox(bob)).length === 0,
      accepted,
    );
    const plain = await c.call(`/v2/remote/hosts/${at.hostId}/invites`, ada, { role: "member", email: eve.email });
    const plainPreview = await c.preview(textField(plain.body, "token"));
    checks.add(
      "old invitation: no new field in the preview, no card, and it still works",
      !("chatName" in (isDynamicRecord(plainPreview.body) ? plainPreview.body : {})) &&
        (await c.inbox(eve)).length === 0 &&
        is(await c.accept(eve, inviteId(plain)), 404) &&
        is(await c.claim(eve, textField(plain.body, "token")), 404) &&
        (await c.acceptToken(eve, textField(plain.body, "token"))).status === 200,
      plain.body,
    );
  });

  await checks.scenario("rights of the inviter", async () => {
    const at = await host(origin, ada);
    const denied = await c.invite(at, { email: "x@example.com" }, "chat-1", "Design", eve);
    checks.add(
      "create: a person with no right on the address is 403",
      is(denied, 403, "remote_permission_denied"),
      denied,
    );
    checks.add(
      "create: no sign-in is 401",
      is(await c.call(`/v2/remote/hosts/${at.hostId}/chat-invitations`, null, {}), 401, "unauthorized"),
    );
    const link = await c.call(`/v2/remote/hosts/${at.hostId}/invites`, ada, { role: "admin" });
    await c.acceptToken(eve, textField(link.body, "token"));
    const squatter = await person(origin, "Squatter");
    const toNew = await c.invite(at, { email: squatter.email }, "chat-new", "Secret");
    const entry = objectField(toNew.body, "invitation");
    checks.add(
      "attack: a new account with an unconfirmed email gets no card for that email, only the link works",
      toNew.status === 201 &&
        entry?.delivery === "link" &&
        entry.userId === null &&
        (await c.inbox(squatter)).length === 0 &&
        is(await c.accept(squatter, inviteId(toNew)), 404, "invite_invalid"),
      entry,
    );
    confirmEmail(service, squatter);
    await c.invite(at, { email: squatter.email }, "chat-new", "Secret");
    checks.add("email: a confirmed account gets the card", (await c.inbox(squatter)).length === 1);

    const byAdmin = await c.invite(at, { email: bob.email }, "chat-admin", "By admin", eve);
    checks.add("create: an admin can invite", byAdmin.status === 201 && (await c.inbox(bob)).length === 1);
    await c.removeMember(at, eve);
    checks.add(
      "attack: the invitations of a removed admin are dead",
      (await c.inbox(bob)).length === 0 && is(await c.accept(bob, inviteId(byAdmin)), 404, "invite_invalid"),
    );
  });

  await checks.scenario("bad requests", async () => {
    const at = await host(origin, ada);
    const good = { chatKey: "chat-1", chatName: "Design", email: "x@example.com" };
    const bad: unknown[] = [
      {},
      { ...good, chatKey: "a b" },
      { ...good, chatKey: "" },
      { ...good, chatKey: "a".repeat(129) },
      { ...good, chatName: "" },
      { ...good, chatName: "   " },
      { ...good, chatName: "a".repeat(121) },
      { ...good, chatName: "a\nb" },
      { ...good, chatName: "a\u0085b" },
      { ...good, chatName: 4 },
      { ...good, email: "no email" },
      { ...good, email: 4 },
      { ...good, userId: bob.id },
      { chatKey: "chat-1", chatName: "Design", userId: { id: 1 } },
      { ...good, fingerprint: "short" },
    ];
    const answers = await Promise.all(
      bad.map((body) => c.call(`/v2/remote/hosts/${at.hostId}/chat-invitations`, ada, body)),
    );
    checks.add(
      "create: each bad body is 400 invalid_request",
      answers.every((answer) => is(answer, 400, "invalid_request")),
      answers.map((answer) => `${answer.status} ${errorCode(answer)}`),
    );
    const others = await Promise.all([
      c.call("/v2/chat-invitations/seen", bob, {}),
      c.call("/v2/chat-invitations/seen", bob, { inviteIds: [] }),
      c.call("/v2/chat-invitations/seen", bob, { inviteIds: Array.from({ length: 51 }, () => "a") }),
      c.call("/v2/chat-invitations/seen", bob, { inviteIds: [1] }),
      c.call("/v2/chat-invitations/claim", bob, {}),
      c.call("/v2/chat-invitations/sent", ada),
      c.call("/v2/chat-invitations/sent?chatKey=a%20b", ada),
      c.call(`/v2/chat-invitations/${crypto.randomUUID()}/decline`, bob, { block: "yes" }),
    ]);
    checks.add(
      "other routes: each bad request is 400",
      others.every((answer) => is(answer, 400, "invalid_request")),
      others,
    );
    const named = await c.invite(at, { email: "bidi@example.com" }, "chat-bidi", "good\u202Etxt.exe");
    const preview = await c.preview(textField(named.body, "token"));
    checks.add(
      "create: a character that turns the text around is taken out",
      textField(preview.body, "chatName") === "goodtxt.exe",
      preview.body,
    );
  });

  await checks.scenario("limits", async () => {
    const dora = await person(origin, "Dora");
    const at = await host(origin, dora);
    const statuses: number[] = [];
    for (let index = 0; index < 31; index += 1)
      statuses.push((await c.invite(at, { email: `many-${index}@example.com` }, "chat-many")).status);
    const last = await c.invite(at, { email: "many-31@example.com" }, "chat-other");
    checks.add(
      "limit: 30 invitations in a day, also over all chats",
      statuses.filter((status) => status === 201).length === 30 && is(last, 429, "invite_limit_reached"),
      { statuses, last: last.body },
    );
    change(
      service,
      "UPDATE chat_invitations SET created_at = created_at - ? WHERE from_user_id = ?",
      25 * HOUR,
      dora.id,
    );
    const next: number[] = [];
    for (let index = 40; index < 61; index += 1)
      next.push((await c.invite(at, { email: `many-${index}@example.com` }, "chat-many")).status);
    checks.add(
      "limit: 50 open invitations for a chat",
      next.filter((status) => status === 201).length === 20 && next.at(-1) === 429,
      next,
    );
    const again = await c.invite(at, { email: "many-40@example.com" }, "chat-many");
    checks.add(
      "limit: a new invitation for an invited person is still possible at the limit",
      again.status === 201,
      again,
    );
    let reads = 0;
    while (reads < 320 && (await c.people(dora)).status === 200) reads += 1;
    const limited = await c.people(dora);
    checks.add(
      "limit: 300 reads of the people list in 15 minutes",
      reads === 300 && is(limited, 429, "rate_limited") && Number(limited.headers.get("Retry-After")) > 0,
      { reads, limited },
    );
  });

  await checks.scenario("typed email of an old account that is not confirmed", async () => {
    const uma = await person(origin, "Uma");
    change(service, "UPDATE users SET created_at = 1 WHERE id = ?", uma.id);
    const typist = await person(origin, "Typist");
    for (const inviter of [ada, typist]) {
      const at = await host(origin, inviter);
      const nobody = `nobody-${randomBytes(3).toString("hex")}@example.com`;
      const made = await c.invite(at, { email: uma.email }, "chat-uma");
      const none = await c.invite(at, { email: nobody }, "chat-uma");
      const id = inviteId(made);
      const who = inviter === ada ? "the owner of the service" : "another account";
      checks.add(
        `unconfirmed: an email typed by ${who} makes no card, and the answer is the same as with no account`,
        made.status === 201 &&
          withoutChangingValues(made, uma.email) === withoutChangingValues(none, nobody) &&
          objectField(made.body, "invitation")?.delivery === "link" &&
          (await c.inbox(uma)).length === 0 &&
          is(await c.accept(uma, id), 404, "invite_invalid"),
        made.body,
      );
      change(service, "UPDATE chat_invitations SET to_user_id = ? WHERE invite_id = ?", uma.id, id);
      checks.add(
        `unconfirmed: an old card for an email typed by ${who} is not shown and gives no access`,
        (await c.inbox(uma)).length === 0 &&
          is(await c.accept(uma, id), 404, "invite_invalid") &&
          !(await c.hosts(uma)).includes(at.hostId),
      );
      const token = textField(made.body, "token");
      const viaLink =
        inviter === ada
          ? (await c.claim(uma, token)).status === 200 && (await c.accept(uma, id)).status === 200
          : (await c.acceptToken(uma, token)).status === 200;
      checks.add(
        `unconfirmed: the link of ${who} lets the person in`,
        viaLink && (await c.hosts(uma)).includes(at.hostId),
      );
    }
    const at = await host(origin, ada);
    const picked = await c.invite(at, { userId: uma.id }, "chat-picked");
    checks.add(
      "unconfirmed: a person picked from the list by account gets the card and can accept",
      objectField(picked.body, "invitation")?.delivery === "app" &&
        (await c.inbox(uma)).length === 1 &&
        (await c.accept(uma, inviteId(picked))).status === 200,
      picked.body,
    );
  });

  await checks.scenario("many strangers invite one person", async () => {
    const gus = await person(origin, "Gus");
    confirmEmail(service, gus);
    const strangers = await Promise.all(
      Array.from({ length: 5 }, async (_, index) => host(origin, await person(origin, `Stranger${index}`))),
    );
    const answers: JsonAnswer[] = [];
    for (const at of strangers)
      for (let index = 0; index < 12; index += 1)
        answers.push(await c.invite(at, { email: gus.email }, `chat-${index}`, "Noise"));
    const cards = await c.inbox(gus);
    const perHost = strangers.map((at) => cards.filter((card) => card.hostId === at.hostId).length);
    checks.add(
      "limit: one person gets at most 10 cards from a stranger and 30 from all strangers in a day",
      perHost.join() === "10,10,10,0,0",
      perHost,
    );
    checks.add(
      "limit: the inviter sees no difference between a card and no card",
      new Set(answers.map((answer) => withoutChangingValues(answer, gus.email))).size === 1,
    );
    const last = answers.at(-1);
    checks.add(
      "limit: the link works also without a card",
      last !== undefined && (await c.acceptToken(gus, textField(last.body, "token"))).status === 200,
    );
    const fromOwner = await c.invite(await host(origin, ada), { email: gus.email }, "chat-real", "Real");
    checks.add(
      "limit: strangers do not stop the card of the owner of the service",
      (await c.inbox(gus))[0]?.inviteId === inviteId(fromOwner),
    );
    change(service, "UPDATE chat_invitations SET created_at = created_at - ? WHERE to_user_id = ?", 25 * HOUR, gus.id);
    change(
      service,
      `WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 70)
       INSERT INTO chat_invitations(
         invite_id, host_id, chat_key, chat_name, from_user_id, to_user_id, to_email, by_email, created_at, expires_at
       ) SELECT 'filler-' || i, 'host', 'key', 'Noise', ?, ?, ?, 1, 1, ? FROM n`,
      strangers[0]?.owner.id ?? "",
      gus.id,
      gus.email,
      Date.now() + DAY,
    );
    const late = strangers[3];
    if (!late) throw new Error("Missing host.");
    const full = inviteId(await c.invite(late, { email: gus.email }, "chat-late"));
    const noCard = !(await c.inbox(gus)).some((card) => card.inviteId === full);
    await c.block(gus, strangers[0]?.owner.id ?? "", true);
    const free = inviteId(await c.invite(late, { email: gus.email }, "chat-later"));
    checks.add(
      "limit: no new card while 100 are open, and a block makes room",
      noCard && (await c.inbox(gus)).some((card) => card.inviteId === free),
    );
  });

  await checks.scenario("account deleted", async () => {
    const fay = await person(origin, "Fay");
    const at = await host(origin, ada);
    const made = await c.invite(at, { userId: fay.id }, "chat-fay");
    const removed = Bun.spawnSync([process.execPath, ADMIN_ENTRY, "delete-account", "--email", fay.email], {
      env: { ...process.env, ACCOUNT_DATA_DIR: service.dataDir },
    });
    checks.add(
      "account deleted: the invitation is gone and its link is dead",
      removed.exitCode === 0 &&
        (await c.sent(ada, "chat-fay")).length === 0 &&
        is(await c.preview(textField(made.body, "token")), 404, "invite_invalid"),
    );
  });

  const closed = await Promise.all(
    [
      ["GET", "/v2/people"],
      ["POST", "/v2/remote/hosts/any/chat-invitations"],
      ["GET", "/v2/chat-invitations/sent?chatKey=any"],
      ["GET", "/v2/chat-invitations"],
      ["POST", "/v2/chat-invitations/seen"],
      ["POST", "/v2/chat-invitations/claim"],
      ["POST", "/v2/chat-invitations/any/accept"],
      ["POST", "/v2/chat-invitations/any/decline"],
      ["GET", "/v2/chat-invitations/blocks"],
      ["PUT", "/v2/chat-invitations/blocks/any"],
      ["DELETE", "/v2/chat-invitations/blocks/any"],
      ["PUT", "/v2/me/push-device"],
      ["DELETE", "/v2/me/push-device"],
    ].map(async ([method, path]) => (await fetch(`${origin}${path}`, { method: method ?? "" })).status),
  );
  checks.add(
    "attack: every new route needs a sign-in",
    closed.every((status) => status === 401),
    closed,
  );

  const answers = await c.call("/v2/chat-invitations", bob);
  checks.add("answers are never stored by a cache", answers.headers.get("Cache-Control") === "no-store");
  const logs = service.logs.join("\n");
  checks.add(
    "log: no email, name or token",
    ![ada.email, bob.email, "many-1@example.com", ada.token, "Old way"].some((text) => logs.includes(text)),
  );
  const stopped = await service.stop();
  checks.add("the service stops clean", stopped.clean, stopped);
}

await checks.scenario("chat invitations", theService);
await closeAll({ services });
for (const signal of signals) await signal.close().catch(() => undefined);
process.exit((await checks.writeReport("account-chat-invitations")) ? 0 : 1);
