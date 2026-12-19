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
  objectField,
  ROOT,
  registerHost,
  startAccountService,
  textField,
} from "./account-e2e-support";

// Invitations to a whole server: the same service parts as the invitations to a chat, with a role that the owner chooses.

const PASSWORD = "e2e-own-password-7c1d";
const ADMIN_ENTRY = join(ROOT, "apps", "auth-api", "src", "bun", "admin.ts");
const SERVER_NAME = "Studio";

const checks = new Checks();
const services: AccountService[] = [];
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
  return `10.2.${Math.floor(addresses / 250)}.${addresses % 250}`;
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

function listOf(value: unknown, key: string): DynamicRecord[] {
  return isDynamicRecord(value) && Array.isArray(value[key]) ? value[key].filter(isDynamicRecord) : [];
}

function is(answer: JsonAnswer, status: number, code?: string): boolean {
  return answer.status === status && (code === undefined || errorCode(answer) === code);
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
    invite: (at: Host, target: DynamicRecord, role: unknown = "member", who: Person = at.owner) =>
      call(`/v2/remote/hosts/${at.hostId}/server-invitations`, who, { role, ...target }),
    list: async (at: Host, who: Person = at.owner) =>
      listOf((await call(`/v2/remote/hosts/${at.hostId}/server-invitations`, who)).body, "invitations"),
    /** An app that knows invitations to a whole server asks for them. */
    inbox: async (who: Person) =>
      listOf((await call("/v2/chat-invitations?kinds=chat,server", who)).body, "invitations"),
    oldInbox: async (who: Person) => listOf((await call("/v2/chat-invitations", who)).body, "invitations"),
    accept: (who: Person, inviteId: string, body?: unknown) =>
      call(`/v2/chat-invitations/${inviteId}/accept`, who, body, "POST"),
    decline: (who: Person, inviteId: string, block?: boolean) =>
      call(`/v2/chat-invitations/${inviteId}/decline`, who, block === undefined ? {} : { block }),
    seen: (who: Person, inviteIds: string[]) => call("/v2/chat-invitations/seen", who, { inviteIds }),
    claim: (who: Person, token: string) => call("/v2/chat-invitations/claim", who, { token }),
    cancel: (who: Person, inviteId: string) => call(`/v2/remote/invites/${inviteId}`, who, undefined, "DELETE"),
    acceptToken: (who: Person, token: string) => call("/v2/remote/invites/accept", who, { token }),
    preview: (token: string) => call("/v2/remote/invites/preview", null, { token }),
    hosts: async (who: Person) => listOf((await call("/v2/remote/hosts", who)).body, "hosts"),
    members: async (at: Host) =>
      listOf((await call(`/v2/remote/hosts/${at.hostId}/members`, at.owner)).body, "members"),
  };
}

function inviteId(answer: JsonAnswer): string {
  return textField(answer.body, "inviteId");
}

function change(service: AccountService, sql: string, ...values: (string | number)[]): void {
  const database = new Database(join(service.dataDir, "account.sqlite"));
  database.exec("PRAGMA busy_timeout = 5000");
  database.query(sql).run(...values);
  database.close();
}

/** The owner of the service allows these people: they see each other. */
function allowPeople(service: AccountService, ...people: Person[]): void {
  for (const who of people) {
    change(
      service,
      "INSERT OR REPLACE INTO account_access(user_id, state, decided_at) VALUES (?, 'allowed', ?)",
      who.id,
      Date.now(),
    );
  }
}

function confirmEmail(service: AccountService, who: Person): void {
  change(service, "INSERT INTO account_confirmed_emails VALUES (?, ?, ?)", who.id, who.email, Date.now());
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
  let service = await start({});
  let origin = service.origin;
  let c = client(origin);
  const ada = await person(origin, "Ada");
  const bob = await person(origin, "Bob");
  const eve = await person(origin, "Eve");
  const dan = await person(origin, "Dan");
  const admin = Bun.spawnSync([process.execPath, ADMIN_ENTRY, "directory-owner", "--email", ada.email], {
    env: { ...process.env, ACCOUNT_DATA_DIR: service.dataDir },
  });
  checks.add("admin: directory-owner prints only the account ID", admin.stdout.toString().trim() === ada.id);
  await service.stop();
  service = await start({ ACCOUNT_DIRECTORY_OWNER_ID: ada.id }, service);
  origin = service.origin;
  c = client(origin);
  const host = async (owner: Person): Promise<Host> => ({
    hostId: (await registerHost(origin, owner.token, SERVER_NAME)).hostId,
    owner,
  });

  await checks.scenario("config", async () => {
    const config = await c.call("/v2/chat-invitations/config", null);
    checks.add(
      "config: a service with this way says so, with no sign-in",
      config.status === 200 && isDynamicRecord(config.body) && config.body.serverInvitations === true,
      config.body,
    );
  });

  await checks.scenario("invite, read, see, accept", async () => {
    const at = await host(ada);
    const made = await c.invite(at, { userId: bob.id }, "admin");
    const id = inviteId(made);
    const invitation = objectField(made.body, "invitation");
    checks.add(
      "create: 201 with the token, kind server, the role and the state sent",
      made.status === 201 &&
        textField(made.body, "token").length >= 32 &&
        invitation?.kind === "server" &&
        invitation.role === "admin" &&
        invitation.state === "sent" &&
        invitation.delivery === "app",
      made.body,
    );
    checks.add(
      "inbox: an older app asks for no servers and sees nothing",
      (await c.oldInbox(bob)).length === 0,
      await c.oldInbox(bob),
    );
    const inbox = await c.inbox(bob);
    const from = objectField(inbox[0], "from");
    checks.add(
      "inbox: the card says server, the role and the name of the server, and who invites. No email.",
      inbox.length === 1 &&
        inbox[0]?.inviteId === id &&
        inbox[0]?.kind === "server" &&
        inbox[0]?.role === "admin" &&
        inbox[0]?.hostId === at.hostId &&
        inbox[0]?.chatName === SERVER_NAME &&
        from?.name === "Ada" &&
        !JSON.stringify(inbox).includes(ada.email),
      inbox,
    );
    checks.add("inbox: nobody else reads it", (await c.inbox(eve)).length === 0 && (await c.inbox(ada)).length === 0);
    const owners = await c.list(at);
    checks.add(
      "list: the owner sees the invitation, delivered, with the role",
      owners.length === 1 && owners[0]?.state === "delivered" && owners[0]?.role === "admin",
      owners,
    );
    const stranger = await c.call(`/v2/remote/hosts/${at.hostId}/server-invitations`, eve);
    checks.add(
      "attack: a stranger cannot read the list of a server",
      is(stranger, 403, "remote_permission_denied"),
      stranger,
    );
    checks.add(
      "attack: another person cannot mark it seen",
      is(await c.seen(eve, [id]), 204) && (await c.list(at))[0]?.state === "delivered",
    );
    await c.seen(bob, [id]);
    checks.add("seen: the owner sees seen", (await c.list(at))[0]?.state === "seen");
    const stolen = await c.accept(eve, id);
    const unknown = await c.accept(eve, crypto.randomUUID());
    checks.add(
      "attack: another account accepts: the same 404 as for an ID that does not exist, and no access",
      is(stolen, 404, "invite_invalid") &&
        JSON.stringify(stolen.body) === JSON.stringify(unknown.body) &&
        (await c.hosts(eve)).length === 0,
      stolen,
    );
    checks.add("attack: another account cannot decline it", is(await c.decline(eve, id), 404, "invite_invalid"));
    checks.add("attack: another account cannot cancel it", (await c.cancel(eve, id)).status === 403);
    checks.add(
      "attack: the link works only for the invited account: another account gets 403 and no access",
      (await c.acceptToken(eve, textField(made.body, "token"))).status !== 200 && (await c.hosts(eve)).length === 0,
    );
    const attempt = await c.accept(bob, id, { role: "member", hostId: crypto.randomUUID(), userId: eve.id });
    checks.add(
      "attack: the invited person cannot change the role: the role is the one of the owner",
      attempt.status === 200 && textField(attempt.body, "role") === "admin",
      attempt.body,
    );
    checks.add(
      "accept: the server is in the list of the person, as the owner chose, and the state is joined",
      (await c.hosts(bob)).some((entry) => entry.hostId === at.hostId && entry.role === "admin") &&
        (await c.list(at))[0]?.state === "joined" &&
        (await c.inbox(bob)).length === 0,
    );
    const again = await c.accept(bob, id);
    checks.add(
      "accept: a second time gives the same answer",
      again.status === 200 && JSON.stringify(again.body) === JSON.stringify(attempt.body),
    );
    checks.add(
      "create: a person who is in the server is 409",
      is(await c.invite(at, { userId: bob.id }), 409, "already_joined"),
    );
    checks.add("create: oneself is 400", is(await c.invite(at, { userId: ada.id }), 400, "invite_self"));
  });

  await checks.scenario("who may invite, and which role", async () => {
    const at = await host(ada);
    const first = await c.invite(at, { userId: bob.id }, "member");
    await c.accept(bob, inviteId(first));
    checks.add(
      "role: a member of the server who was invited as member gets member",
      (await c.members(at)).some((entry) => entry.email === bob.email && entry.role === "member"),
    );
    checks.add(
      "attack: a member cannot invite to the server",
      is(await c.invite(at, { userId: dan.id }, "member", bob), 403, "remote_permission_denied"),
    );
    checks.add(
      "attack: a person outside the server cannot invite to it",
      is(await c.invite(at, { userId: dan.id }, "member", eve), 403, "remote_permission_denied"),
    );
    for (const role of ["owner", "superuser", "", 1]) {
      checks.add(
        `attack: the role ${JSON.stringify(role)} is refused`,
        is(await c.invite(at, { userId: dan.id }, role), 400, "invalid_request"),
      );
    }
    checks.add(
      "create: a person and an email together, or none, are refused",
      is(await c.invite(at, { userId: dan.id, email: dan.email }), 400, "invalid_request") &&
        is(await c.invite(at, {}), 400, "invalid_request"),
    );
    const membership = textField(
      (await c.members(at)).find((entry) => entry.email === bob.email),
      "membershipId",
    );
    await c.call(`/v2/remote/hosts/${at.hostId}/members/${membership}`, ada, { role: "admin" }, "PATCH");
    allowPeople(service, bob, dan);
    const byAdmin = await c.invite(at, { userId: dan.id }, "member", bob);
    const card = (await c.inbox(dan))[0];
    checks.add(
      "admin: an admin invites, and the card names the admin",
      byAdmin.status === 201 && objectField(card, "from")?.name === "Bob" && card?.chatName === SERVER_NAME,
      card,
    );
    const seenByOwner = await c.list(at);
    checks.add(
      "list: the owner sees the invitation of the admin",
      seenByOwner.some((entry) => entry.inviteId === inviteId(byAdmin)),
      seenByOwner,
    );
    checks.add(
      "cancel: the owner cancels the invitation of the admin",
      is(await c.cancel(ada, inviteId(byAdmin)), 204) &&
        (await c.inbox(dan)).length === 0 &&
        is(await c.accept(dan, inviteId(byAdmin)), 404, "invite_invalid"),
    );
    await c.call(`/v2/remote/hosts/${at.hostId}/members/${membership}`, ada, undefined, "DELETE");
    checks.add(
      "attack: an admin who was removed can no longer invite",
      is(await c.invite(at, { userId: dan.id }, "member", bob), 403, "remote_permission_denied"),
    );
  });

  await checks.scenario("a removed admin and the open invitations", async () => {
    const at = await host(ada);
    const link = await c.call(`/v2/remote/hosts/${at.hostId}/invites`, ada, { role: "admin" });
    await c.acceptToken(bob, textField(link.body, "token"));
    allowPeople(service, bob, dan);
    const open = await c.invite(at, { userId: dan.id }, "member", bob);
    checks.add("admin: the invitation of the admin was made", open.status === 201, open.body);
    const membership = textField(
      (await c.members(at)).find((entry) => entry.email === bob.email),
      "membershipId",
    );
    await c.call(`/v2/remote/hosts/${at.hostId}/members/${membership}`, ada, undefined, "DELETE");
    checks.add(
      "attack: an invitation of an admin who was removed is dead",
      (await c.inbox(dan)).length === 0 && is(await c.accept(dan, inviteId(open)), 404, "invite_invalid"),
    );
  });

  await checks.scenario("a removed person who accepts a new invitation", async () => {
    const at = await host(ada);
    const first = await c.invite(at, { userId: dan.id }, "admin");
    await c.accept(dan, inviteId(first));
    const entry = async () => (await c.members(at)).find((member) => member.email === dan.email);
    checks.add("rejoin: the first invitation made an admin", (await entry())?.role === "admin");
    await c.call(
      `/v2/remote/hosts/${at.hostId}/members/${textField(await entry(), "membershipId")}`,
      ada,
      undefined,
      "DELETE",
    );
    checks.add("rejoin: the person is out", (await entry())?.status !== "active");
    const again = await c.invite(at, { userId: dan.id }, "member");
    checks.add(
      "rejoin: a new invitation is shown",
      again.status === 201 && (await c.inbox(dan)).length === 1,
      again.body,
    );
    await c.accept(dan, inviteId(again));
    const back = await entry();
    checks.add(
      "rejoin: no old admin role comes back, only the role of the new invitation",
      back?.status === "active" && back?.role === "member",
      back,
    );
  });

  await checks.scenario("cancel, replace, expire", async () => {
    const at = await host(ada);
    const first = await c.invite(at, { userId: dan.id }, "member");
    const second = await c.invite(at, { userId: dan.id }, "admin");
    checks.add(
      "create: a new invitation replaces the old one, with its role",
      (await c.inbox(dan)).map((entry) => entry.inviteId).join() === inviteId(second) &&
        (await c.inbox(dan))[0]?.role === "admin" &&
        (await c.list(at)).length === 1 &&
        is(await c.accept(dan, inviteId(first)), 404) &&
        is(await c.acceptToken(dan, textField(first.body, "token")), 404),
    );
    const cancelled = await c.cancel(ada, inviteId(second));
    checks.add(
      "cancel: not shown, not listed, and dead by ID, by link and by claim",
      cancelled.status === 204 &&
        (await c.inbox(dan)).length === 0 &&
        (await c.list(at)).length === 0 &&
        is(await c.accept(dan, inviteId(second)), 404, "invite_invalid") &&
        is(await c.acceptToken(dan, textField(second.body, "token")), 404, "invite_invalid") &&
        is(await c.claim(dan, textField(second.body, "token")), 404, "invite_invalid"),
    );
    const third = await c.invite(at, { userId: dan.id }, "member");
    change(service, "UPDATE remote_invites SET expires_at = ? WHERE invite_id = ?", Date.now() - 1, inviteId(third));
    change(service, "UPDATE chat_invitations SET expires_at = ? WHERE invite_id = ?", Date.now() - 1, inviteId(third));
    checks.add(
      "expire: not shown, dead by ID and by link, and listed as expired",
      (await c.inbox(dan)).length === 0 &&
        is(await c.accept(dan, inviteId(third)), 404, "invite_invalid") &&
        is(await c.acceptToken(dan, textField(third.body, "token")), 404, "invite_invalid") &&
        (await c.list(at))[0]?.state === "expired",
      await c.list(at),
    );
    const link = await c.invite(at, { userId: dan.id }, "member");
    const claimed = await c.claim(dan, textField(link.body, "token"));
    checks.add(
      "link: the claim route is for chats only: a server token gives the same 404",
      is(claimed, 404, "invite_invalid"),
      claimed,
    );
    const preview = await c.preview(textField(link.body, "token"));
    checks.add(
      "link: the preview of a server link has no chat name",
      preview.status === 200 && isDynamicRecord(preview.body) && preview.body.chatName === undefined,
      preview.body,
    );
    const joined = await c.acceptToken(dan, textField(link.body, "token"));
    checks.add(
      "link: the link still works for the invited account, as member",
      joined.status === 200 && textField(joined.body, "role") === "member" && (await c.list(at))[0]?.state === "joined",
      joined.body,
    );
  });

  await checks.scenario("decline and block", async () => {
    const at = await host(ada);
    const made = await c.invite(at, { userId: eve.id }, "member");
    const id = inviteId(made);
    const declined = await c.decline(eve, id);
    checks.add(
      "decline: 204, and the card, the ID and the link are dead; the owner sees declined",
      declined.status === 204 &&
        (await c.inbox(eve)).length === 0 &&
        is(await c.accept(eve, id), 404, "invite_invalid") &&
        is(await c.acceptToken(eve, textField(made.body, "token")), 404, "invite_invalid") &&
        (await c.list(at))[0]?.state === "declined",
    );
    checks.add(
      "decline: no new invitation for 24 hours",
      is(await c.invite(at, { userId: eve.id }, "member"), 429, "invite_declined"),
    );
    const other = await host(ada);
    const toBlock = await c.invite(other, { userId: eve.id }, "member");
    const blocked = await c.decline(eve, inviteId(toBlock), true);
    const third = await host(ada);
    const later = await c.invite(third, { userId: eve.id }, "admin");
    checks.add(
      "block: new invitations from this person are not shown, the ID does not work, and the owner only sees sent",
      blocked.status === 204 &&
        later.status === 201 &&
        (await c.inbox(eve)).length === 0 &&
        is(await c.accept(eve, inviteId(later)), 404, "invite_invalid") &&
        (await c.list(third))[0]?.state === "sent",
    );
    await c.call(`/v2/chat-invitations/blocks/${ada.id}`, eve, undefined, "DELETE");
    checks.add("unblock: the open invitation shows again", (await c.inbox(eve)).length === 1);
  });

  await checks.scenario("invite by email", async () => {
    const carol = await person(origin, "Carol");
    const gus = await person(origin, "Gus");
    const at = await host(carol);
    const nobody = `nobody-${randomBytes(3).toString("hex")}@example.com`;
    const known = await c.invite(at, { email: ` ${gus.email.toUpperCase()} ` });
    const unknown = await c.invite(at, { email: nobody });
    checks.add(
      "email: the same answer with and without an account, and an unconfirmed email gets no card",
      known.status === 201 &&
        withoutChangingValues(known, gus.email) === withoutChangingValues(unknown, nobody) &&
        (await c.inbox(gus)).length === 0 &&
        objectField(known.body, "invitation")?.delivery === "link",
      { known: known.body, unknown: unknown.body },
    );
    confirmEmail(service, gus);
    const confirmed = await c.invite(at, { email: gus.email });
    checks.add(
      "email: a confirmed email gets the card, and the answer is still the same",
      confirmed.status === 201 &&
        withoutChangingValues(confirmed, gus.email) ===
          withoutChangingValues(unknown, nobody).replace(nobody, "email") &&
        (await c.inbox(gus))[0]?.inviteId === inviteId(confirmed),
      confirmed.body,
    );
    checks.add(
      "email: a typed address of a person who has no account has a link that works for the invited email only",
      (await c.acceptToken(gus, textField(unknown.body, "token"))).status === 403,
    );
  });

  await checks.scenario("people who may be seen", async () => {
    const hal = await person(origin, "Hal");
    const ivy = await person(origin, "Ivy");
    const at = await host(ada);
    const link = await c.call(`/v2/remote/hosts/${at.hostId}/invites`, ada, { role: "admin" });
    await c.acceptToken(hal, textField(link.body, "token"));
    const hidden = await c.invite(at, { userId: ivy.id }, "member", hal);
    const missing = await c.invite(at, { userId: crypto.randomUUID() }, "member", hal);
    checks.add(
      "attack: an admin who is not on the list of allowed people cannot pick an account by its ID",
      is(hidden, 404, "person_not_found") && JSON.stringify(hidden.body) === JSON.stringify(missing.body),
      hidden.body,
    );
  });

  await checks.scenario("limits", async () => {
    const jon = await person(origin, "Jon");
    const at = await host(jon);
    let last: JsonAnswer | null = null;
    let made = 0;
    for (let index = 0; index < 32; index += 1) {
      last = await c.invite(at, { email: `many-${index}-${randomBytes(2).toString("hex")}@example.com` });
      if (last.status === 201) made += 1;
    }
    checks.add(
      "limit: 30 invitations in a day, then 429 for everybody",
      made === 30 && last !== null && is(last, 429, "invite_limit_reached"),
      { made, last: last?.body },
    );
  });

  checks.add(
    "attack: the new routes need a sign-in",
    (
      await Promise.all(
        [
          ["POST", "/v2/remote/hosts/any/server-invitations"],
          ["GET", "/v2/remote/hosts/any/server-invitations"],
        ].map(async ([method, path]) => (await fetch(`${origin}${path}`, { method: method ?? "" })).status),
      )
    ).every((status) => status === 401),
  );
  const answers = await c.call("/v2/remote/hosts/any/server-invitations", ada);
  checks.add("answers are never stored by a cache", answers.headers.get("Cache-Control") === "no-store");
  const logs = service.logs.join("\n");
  checks.add("log: no email, name or token", ![ada.email, bob.email, ada.token].some((text) => logs.includes(text)));
  const stopped = await service.stop();
  checks.add("the service stops clean", stopped.clean, stopped);
}

await checks.scenario("server invitations", theService);
await closeAll({ services });
process.exit((await checks.writeReport("account-server-invitations")) ? 0 : 1);
