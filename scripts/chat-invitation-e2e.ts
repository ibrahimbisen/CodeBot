import type { ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ChannelInvitations, ChatInvitationList, PeopleDirectory } from "@codebot/contracts/chat-invitations";
import { api, Checks, freePort, registerHost, startAccountService, textField } from "./account-e2e-support";
import { SHELL, say, sleep, startOwner, until } from "./chat-e2e-support";
import { type SignalProcess, startSignal, stopSignal } from "./signal-e2e-support";

const PASSWORD = "chat-invitation-password-1";
const checks = new Checks();
const secret = () => randomBytes(48).toString("hex");
const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "chat-invitation-"));
const closers: Array<() => Promise<unknown> | unknown> = [];
const running: { owner?: ChildProcess; signal?: SignalProcess } = {};

interface Person {
  token: string;
  id: string;
  email: string;
}

async function main(): Promise<void> {
  if (!existsSync(SHELL)) throw new Error(`No shell binary at ${SHELL}.`);
  const [accountPort, signalPort, healthPort, turnPort] = [
    await freePort(),
    await freePort(),
    await freePort(),
    await freePort(),
  ];
  const webhookSecret = secret();
  const service = await startAccountService({
    port: accountPort,
    provider: null,
    clientId: "",
    clientSecret: "",
    dataDir: join(runDir, "account"),
    environment: {
      ACCOUNT_SIGN_UP: "true",
      REMOTE_SIGNAL_URL: `ws://127.0.0.1:${signalPort}/v1/signal`,
      REMOTE_AUTH_WEBHOOK_URL: `http://127.0.0.1:${signalPort}/internal/auth-events`,
      REMOTE_AUTH_WEBHOOK_SECRET: webhookSecret,
    },
  });
  closers.push(() => service.stop());
  running.signal = await startSignal({
    port: signalPort,
    healthPort,
    jwksUrl: `${service.origin}/.well-known/jwks.json`,
    controlPlaneUrl: service.origin,
    sessionSecret: secret(),
    webhookSecret,
    turnSecret: secret(),
    turnHost: "127.0.0.1",
    turnPort,
  });
  const app = await startOwner(join(runDir, "owner"), service.origin.replace("127.0.0.1", "localhost"));
  running.owner = app.child;
  closers.push(() => app.steps.stop());
  if (!(await app.steps.waitForHello(120_000))) throw new Error(`The page did not start. See ${app.log}.`);
  const call = <R>(source: string, arg?: unknown) => app.steps.run<R>(source, arg ?? null, 60_000);
  const failure = (source: string, arg?: unknown) =>
    call<string>(`async (arg) => (${source})(arg).then(() => "", (error) => String(error?.message ?? error))`, arg);
  await call(
    `async ({ email, password }) => window.codebot.auth.passwordSignIn({ email, password, name: "Ada Owner", createAccount: true })`,
    { email: "ada@example.com", password: PASSWORD },
  );
  const signedIn = await until(
    "Ada is signed in",
    () =>
      call<{ status: string; user?: { id: string } }>(
        `async () => { const state = await window.codebot.auth.getState(); return { status: state.status, user: state.user ? { id: state.user.id } : undefined }; }`,
      ),
    (state) => state.status === "signed_in",
  );
  const adaId = signedIn.user?.id ?? "";
  for (const [channelId, name] of [
    ["trip", "Weekend trip"],
    ["work", "Work"],
  ]) {
    await call(
      `async ({ channelId, name }) => window.codebot.agent.channelCommand({ type: "save", operationId: "save-" + channelId, channelId, draft: { name, title: "", instructions: "", members: [], leadAgentId: null, people: [], talk: "people" } }, "local")`,
      { channelId, name },
    );
  }
  const invitations = (input: object) =>
    call<ChannelInvitations>(`async (input) => window.codebot.agent.channelInvitations(input, "local")`, input);
  const listed = (channelId: string) => invitations({ channelId, action: "list" });
  const signUp = async (email: string, name: string): Promise<Person> => {
    const answer = await api(service.origin, "/v1/auth/password/sign-up", {
      body: { email, password: PASSWORD, name },
    });
    const token = textField(answer.body, "sessionToken");
    const id = /"user":\{[^}]*"id":"([^"]+)"/u.exec(JSON.stringify(answer.body))?.[1] ?? "";
    if (!token || !id) throw new Error(`sign-up: ${answer.status}`);
    return { token, id, email };
  };
  const ann = await signUp("ann@example.com", "Ann Guest");
  const bob = await signUp("bob@example.com", "Bob Outsider");
  const as = (who: Person, path: string, body?: unknown) =>
    api(service.origin, path, { token: who.token, ...(body === undefined ? {} : { body }) });

  const unknown = await failure(
    `(id) => window.codebot.agent.channelInvitations({ channelId: "trip", action: "invite", userId: id, showEarlier: true }, "local")`,
    ann.id,
  );
  checks.add("a person outside the list cannot be invited by id", unknown.includes("full email"), unknown);

  const typed = await invitations({ channelId: "trip", action: "invite", email: ann.email, showEarlier: true });
  const invite = typed.invites[0];
  checks.add(
    "a typed email gives a link and no name",
    invite?.delivery === "link" &&
      invite.state === "sent" &&
      invite.name === undefined &&
      typed.sentInviteId === invite.inviteId,
    { ...invite, inviteUrl: undefined },
  );
  const again = await listed("trip");
  checks.add("the link is still there when the list is read again", again.invites[0]?.inviteUrl === invite?.inviteUrl);
  const link = new URL(invite?.inviteUrl ?? "https://none.invalid/");
  const token = new URLSearchParams(link.hash.slice(1)).get("invite") ?? "";
  checks.add(
    "the secret is only behind the # of the link",
    link.pathname === "/join" && link.search === "" && token !== "",
  );
  const stolen = await as(bob, "/v2/remote/invites/accept", { token });
  checks.add("another account cannot use the link", stolen.status >= 400, stolen.status);
  const joined = await as(ann, "/v2/remote/invites/accept", { token });
  const doorId = textField(joined.body, "hostId");
  const inside = await until(
    "Ann is in the chat",
    () => listed("trip"),
    (value) => value.guests.length === 1,
  );
  checks.add("Ann joins by the link and stays", inside.invites.length === 0 && doorId !== "", inside);
  await sleep(3_000);
  const members = await as(ann, "/v2/remote/hosts");
  checks.add("Ann is not thrown out after the next reads", JSON.stringify(members.body).includes(doorId));

  const directory = await call<PeopleDirectory>(`async () => window.codebot.chatInvitations.directory()`);
  checks.add(
    "Ann is now in the people of Ada",
    directory.people.some((person) => person.userId === ann.id && person.known),
  );
  const card = await invitations({ channelId: "work", action: "invite", userId: ann.id, showEarlier: false });
  checks.add("a known person gets a card", card.invites[0]?.delivery === "app" && card.invites[0].userId === ann.id, {
    ...card.invites[0],
    inviteUrl: undefined,
  });
  const cardId = card.sentInviteId ?? "";
  const inbox = JSON.stringify((await as(ann, "/v2/chat-invitations")).body);
  checks.add(
    "the card names the chat and the inviter",
    inbox.includes(cardId) && inbox.includes("Work") && inbox.includes("Ada Owner"),
    inbox,
  );
  await as(ann, "/v2/chat-invitations/seen", { inviteIds: [cardId] });
  const seen = await until(
    "the inviter sees it",
    () => listed("work"),
    (value) => value.invites[0]?.state === "seen",
  );
  checks.add("the inviter sees that the card was seen", seen.invites[0]?.inviteId === cardId);
  const foreign = await as(bob, `/v2/chat-invitations/${cardId}/accept`, {});
  checks.add("another account cannot accept the card", foreign.status === 404, foreign.status);
  const accepted = await as(ann, `/v2/chat-invitations/${cardId}/accept`, {});
  const workDoor = textField(accepted.body, "hostId");
  const work = await until(
    "Ann is in the second chat",
    () => listed("work"),
    (value) => value.guests.length === 1,
  );
  await sleep(3_000);
  checks.add(
    "Ann accepts the card and stays",
    work.invites.length === 0 && JSON.stringify((await as(ann, "/v2/remote/hosts")).body).includes(workDoor),
  );
  const memberId = work.guests[0]?.memberId ?? "";
  await call(
    `async (memberId) => window.codebot.agent.channelGuests({ channelId: "work", action: "remove", memberId }, "local")`,
    memberId,
  );
  await until(
    "the membership of Ann ends",
    async () => JSON.stringify((await as(ann, "/v2/remote/hosts")).body),
    (text) => !text.includes(workDoor),
    30_000,
  );
  const after = await as(ann, `/v2/chat-invitations/${cardId}/accept`, {});
  checks.add("a used card does not let a removed person in", after.status === 404, after.status);
  const removed = await listed("work");
  checks.add("the removed person is in no list", removed.guests.length === 0 && removed.invites.length === 0, removed);
  const second = await invitations({ channelId: "work", action: "invite", userId: ann.id, showEarlier: false });
  const secondId = second.sentInviteId ?? "";
  await as(ann, `/v2/chat-invitations/${secondId}/decline`, { block: false });
  const declined = await until(
    "the decline shows",
    () => listed("work"),
    (value) => value.invites[0]?.state === "declined",
  );
  checks.add("the inviter sees the decline", declined.invites[0]?.inviteId === secondId);
  const cleared = await invitations({ channelId: "work", action: "cancel", inviteId: secondId });
  checks.add("a declined invitation can be taken from the list", cleared.invites.length === 0);

  const cards = () => call<ChatInvitationList>(`async () => window.codebot.chatInvitations.list()`);
  checks.add(
    "the app of Ada supports invitations and has none",
    JSON.stringify(await cards()) === '{"supported":true,"invitations":[]}',
  );
  const host = await registerHost(service.origin, ann.token, "Chat: Dinner");
  const toAda = (chatName: string) =>
    as(ann, `/v2/remote/hosts/${host.hostId}/chat-invitations`, { chatKey: "dinner", chatName, userId: adaId });
  await call(
    `async () => { window.__changes = 0; window.codebot.chatInvitations.onChanged(() => { window.__changes += 1; }); }`,
  );
  const first = textField((await toAda("Dinner")).body, "inviteId");
  const started = Date.now();
  const shown = await until("the card reaches the app", cards, (value) => value.invitations.length === 1, 75_000);
  checks.add(
    "the app of Ada shows the card",
    shown.invitations[0]?.inviteId === first && shown.invitations[0].from.name === "Ann Guest",
    {
      milliseconds: Date.now() - started,
      changes: await call(`async () => window.__changes`),
    },
  );
  await call(`async (inviteId) => window.codebot.chatInvitations.seen({ inviteIds: [inviteId] })`, first);
  const state = await as(ann, "/v2/chat-invitations/sent?chatKey=dinner");
  checks.add("Ann sees that Ada has seen it", JSON.stringify(state.body).includes('"state":"seen"'), state.body);
  await toAda("Dinner again");
  const dead = await failure(`(inviteId) => window.codebot.chatInvitations.accept({ inviteId })`, first);
  checks.add("an old card gives the code that the screen expects", dead.includes("invite_invalid"), dead);
  const next = await until("the new card", cards, (value) => value.invitations[0]?.chatName === "Dinner again", 75_000);
  const opened = await call<{ serverId: string }>(
    `async (inviteId) => window.codebot.chatInvitations.accept({ inviteId })`,
    next.invitations[0]?.inviteId,
  );
  const servers = await call<{ id: string; active: boolean }[]>(
    `async () => (await window.codebot.servers.list()).map(({ id, active }) => ({ id, active }))`,
  );
  checks.add(
    "accept opens the chat although its computer is offline",
    opened.serverId === host.hostId && servers.some((server) => server.id === host.hostId),
    servers,
  );
  checks.add("the accepted card is gone", (await cards()).invitations.length === 0);
  const third = textField((await toAda("Dinner")).body, "inviteId");
  checks.add("a person in the chat gets no second card", third === "");

  const other = await registerHost(service.origin, ann.token, "Chat: Games");
  const games = await as(ann, `/v2/remote/hosts/${other.hostId}/chat-invitations`, {
    chatKey: "games",
    chatName: "Games",
    userId: adaId,
  });
  const gamesId = textField(games.body, "inviteId");
  await until("the third card", cards, (value) => value.invitations.length === 1, 75_000);
  await call(`async (inviteId) => window.codebot.chatInvitations.decline({ inviteId, block: false })`, gamesId);
  await call(`async (inviteId) => window.codebot.chatInvitations.decline({ inviteId, block: true })`, gamesId);
  const blocked = await call<{ people: { userId: string }[] }>(`async () => window.codebot.chatInvitations.blocks()`);
  checks.add(
    "the person is blocked after the decline",
    blocked.people.some((person) => person.userId === ann.id),
    blocked,
  );
  await call(`async (userId) => window.codebot.chatInvitations.unblock({ userId })`, ann.id);
  const unblocked = await call<{ people: unknown[] }>(`async () => window.codebot.chatInvitations.blocks()`);
  checks.add("the block can be removed", unblocked.people.length === 0);

  const last = await invitations({ channelId: "work", action: "invite", email: bob.email, showEarlier: false });
  const lastLink = new URL(last.invites.find((entry) => entry.inviteId === last.sentInviteId)?.inviteUrl ?? "");
  const lastToken = new URLSearchParams(lastLink.hash.slice(1)).get("invite") ?? "";
  await call(
    `async () => window.codebot.agent.channelCommand({ type: "archive", operationId: "archive-work", channelId: "work", archived: true }, "local")`,
  );
  await sleep(3_000);
  const late = await as(bob, "/v2/remote/invites/accept", { token: lastToken });
  checks.add("an archived chat has no open invitation", lastToken !== "" && late.status >= 400, late.status);
  const files = ["codebot-chat-guest-invites-v1.json", "codebot-chat-invitation-notices-v1.json"]
    .map((name) => join(runDir, "owner", "user-data", name))
    .filter(existsSync)
    .map((path) => readFileSync(path, "utf8"))
    .join("\n");
  const log = readFileSync(app.log, "utf8");
  checks.add("no file keeps a link", !files.includes("/join") && !files.includes(token), files.length);
  const leaked = [token, lastToken, ann.email, "ada@example.com", "Ann Guest"].filter((text) => log.includes(text));
  checks.add("the log has no link, email or name", leaked.length === 0, leaked.length);
}

let code = 1;
try {
  await main();
  code = (await checks.writeReport("chat-invitation-e2e")) ? 0 : 1;
} catch (error) {
  for (const check of checks.list.filter((entry) => !entry.passed))
    say(`  ${check.name}: ${JSON.stringify(check.detail)}`);
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  const child = running.owner;
  if (child?.pid) {
    try {
      process.kill(-child.pid, "SIGTERM");
    } catch {}
  }
  if (running.signal) await stopSignal(running.signal);
  for (const close of closers.reverse()) await Promise.resolve(close()).catch(() => undefined);
}
say(`RESULT: ${code === 0 ? "PASS" : "FAIL"} (${runDir})`);
process.exit(code);
