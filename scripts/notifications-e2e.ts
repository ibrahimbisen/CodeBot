import { generateKeyPairSync, randomBytes } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { createServer, type Http2Server, type IncomingHttpHeaders } from "node:http2";
import { join } from "node:path";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import { decodeLiveActivityBytes, encodeLiveActivityBytes } from "@codebot/team-client/live-activity-seal";
import { pushNotificationKeys } from "@codebot/team-client/push-notification-seal";
import { hmac } from "@noble/hashes/hmac.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { concatBytes } from "@noble/hashes/utils.js";
import { Checks, freePort } from "./account-e2e-support";
import { type AppHandle, type Person, say, sleep, until, World } from "./server-connection-e2e/world";

interface ApplePush {
  at: number;
  path: string;
  headers: IncomingHttpHeaders;
  body: { aps?: unknown; sealed?: string };
}

interface Shown {
  at: number;
  title: string;
  body: string;
  opens: unknown;
}

interface RegistrationOptions {
  mutedUntil?: number;
  preview?: boolean;
  away?: boolean;
}

interface ListedHost {
  hostId: string;
  devicePublicKey: string;
}

function isShown(value: unknown): value is Shown {
  return (
    typeof value === "object" &&
    value !== null &&
    "at" in value &&
    typeof value.at === "number" &&
    "title" in value &&
    "body" in value
  );
}

function listedHosts(value: unknown): ListedHost[] {
  if (typeof value !== "object" || value === null || !("hosts" in value) || !Array.isArray(value.hosts)) return [];
  return value.hosts.flatMap((entry: unknown) =>
    typeof entry === "object" && entry !== null && "hostId" in entry && typeof entry.hostId === "string"
      ? [
          {
            hostId: entry.hostId,
            devicePublicKey:
              "devicePublicKey" in entry && typeof entry.devicePublicKey === "string" ? entry.devicePublicKey : "",
          },
        ]
      : [],
  );
}

interface Opened {
  serverId: string;
  agentId: string;
  threadId: string | null;
  kind: string;
  title: string;
  body: string;
}

interface Phone {
  name: string;
  peer: string;
  token: string;
  secret: Uint8Array;
  hostId: string;
}

const checks = new Checks();
const table: Array<{ case: string; desktop: string; phone: string }> = [];
const ONLY = new Set((process.env.NE_ONLY ?? "").split(",").filter(Boolean));
const wanted = (name: string) => ONLY.size === 0 || ONLY.has(name);

async function startApple() {
  const pushes: ApplePush[] = [];
  const server: Http2Server = createServer();
  server.on("stream", (stream, headers) => {
    let text = "";
    stream.setEncoding("utf8");
    stream.on("data", (chunk: string) => {
      text += chunk;
    });
    stream.on("end", () => {
      pushes.push({ at: Date.now(), path: String(headers[":path"]), headers, body: JSON.parse(text || "{}") });
      stream.respond({ ":status": 200 });
      stream.end("");
    });
  });
  const port = await freePort();
  await new Promise<void>((ready) => server.listen(port, "127.0.0.1", ready));
  return { origin: `http://127.0.0.1:${port}`, pushes, close: () => server.close() };
}

function openSealed(sealed: string, secret: Uint8Array): Opened | null {
  const bytes = decodeLiveActivityBytes(sealed);
  if (!bytes || bytes.length < 32) return null;
  const keys = pushNotificationKeys(secret);
  const body = bytes.subarray(0, bytes.length - 16);
  const tag = hmac(sha256, keys.tag, body).subarray(0, 16);
  if (encodeLiveActivityBytes(tag) !== encodeLiveActivityBytes(bytes.subarray(bytes.length - 16))) return null;
  const nonce = body.subarray(0, 16);
  const cipher = body.subarray(16);
  const plain = new Uint8Array(cipher.length);
  for (let offset = 0; offset < cipher.length; offset += 32) {
    const counter = new Uint8Array(4);
    new DataView(counter.buffer).setUint32(0, offset / 32);
    const stream = hmac(sha256, keys.seal, concatBytes(nonce, counter));
    for (let index = 0; index < 32 && offset + index < cipher.length; index += 1)
      plain[offset + index] = (cipher[offset + index] ?? 0) ^ (stream[index] ?? 0);
  }
  return JSON.parse(new TextDecoder().decode(plain));
}

const world = new World({});
let apple: Awaited<ReturnType<typeof startApple>> | undefined;
const phones: Phone[] = [];

function idleFile(app: string): string {
  return join(world.runDir, `${app}-idle.txt`);
}

function shownFile(app: string): string {
  return join(world.runDir, `${app}-shown.jsonl`);
}

function setIdle(app: string, seconds: number): void {
  writeFileSync(idleFile(app), `${seconds}\n`);
}

function shown(app: string, since: number): Shown[] {
  const path = shownFile(app);
  if (!existsSync(path)) return [];
  return readFileSync(path, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line): unknown => JSON.parse(line))
    .filter(isShown)
    .filter((entry) => entry.at >= since);
}

function pushesTo(phone: Phone, since: number): Array<ApplePush & { opened: Opened | null }> {
  return (apple?.pushes ?? [])
    .filter((push) => push.at >= since && push.path.endsWith(`/${phone.token}`))
    .map((push) => ({ ...push, opened: openSealed(push.body.sealed ?? "", phone.secret) }));
}

function logSize(app: AppHandle): number {
  return existsSync(app.log) ? readFileSync(app.log).length : 0;
}

function logLines(app: AppHandle, from: number, pattern: RegExp): string[] {
  return readFileSync(app.log)
    .subarray(from)
    .toString("utf8")
    .split("\n")
    .filter((line) => pattern.test(line))
    .map((line) => line.replace(new RegExp(`${String.fromCharCode(27)}\\[[0-9;]*m`, "gu"), "").slice(0, 400));
}

async function registerPhone(phone: Phone, options: RegistrationOptions = {}) {
  const body = {
    serverId: phone.hostId,
    token: phone.token,
    environment: "production",
    secret: encodeLiveActivityBytes(phone.secret),
    locale: "en",
    away: true,
    level: "all",
    mutedUntil: null,
    preview: true,
    sound: "default",
    liveActivityStartedAt: null,
    ...options,
  };
  const answer = await world.ask(phone.peer, "POST", "/v1/push-notifications/registration", body);
  if (!answer.ok || (answer.status ?? 500) >= 400) throw new Error(`register ${phone.name}: ${JSON.stringify(answer)}`);
}

async function removePhone(phone: Phone) {
  await world.ask(phone.peer, "POST", "/v1/push-notifications/registration/remove", {});
}

async function setLevel(peer: string, chat: string | null, level: string | null) {
  const answer =
    chat === null
      ? await world.ask(peer, "POST", "/v1/agent-notification-levels/server", { level })
      : await world.ask(peer, "POST", "/v1/agent-notification-levels/set", { agentId: chat, level });
  if (!answer.ok || (answer.status ?? 500) >= 400) throw new Error(`level ${peer}: ${JSON.stringify(answer)}`);
}

interface Outcome {
  desktop: Record<string, Shown[]>;
  phone: Record<string, Array<ApplePush & { opened: Opened | null }>>;
  logs: string[];
}

const quiet = () => sleep(31_000);

async function observe(apps: Record<string, AppHandle>, action: () => Promise<void>, waitMs = 9_000): Promise<Outcome> {
  const since = Date.now();
  const marks = Object.fromEntries(Object.entries(apps).map(([name, app]) => [name, logSize(app)]));
  await action();
  await sleep(waitMs);
  const desktop: Record<string, Shown[]> = {};
  for (const name of Object.keys(apps)) desktop[name] = shown(name, since);
  const phone: Record<string, Array<ApplePush & { opened: Opened | null }>> = {};
  for (const item of phones) phone[item.name] = pushesTo(item, since);
  const logs: string[] = [];
  for (const [name, app] of Object.entries(apps))
    for (const line of logLines(app, marks[name] ?? 0, /Phone push of a message of a person|E2E-DEBUG/u))
      logs.push(`${name}: ${line.slice(Math.max(0, line.search(/Phone push|E2E-DEBUG/u)))}`);
  return { desktop, phone, logs };
}

function describe(outcome: Outcome): string {
  const desktop = Object.entries(outcome.desktop)
    .filter(([, list]) => list.length > 0)
    .map(([name, list]) => `${name}=${list.map((entry) => `"${entry.title} | ${entry.body}"`).join(",")}`)
    .join("; ");
  const phone = Object.entries(outcome.phone)
    .filter(([, list]) => list.length > 0)
    .map(
      ([name, list]) =>
        `${name}=${list.map((push) => `${push.path.split("/")[1]}:${push.opened?.kind}:"${push.opened?.title} | ${push.opened?.body}"`).join(",")}`,
    )
    .join("; ");
  return `desktop[${desktop}] phone[${phone}] logs[${outcome.logs.join(" / ")}]`;
}

function row(name: string, desktop: boolean, phone: boolean, outcome: Outcome): void {
  table.push({ case: name, desktop: desktop ? "works" : "FAILS", phone: phone ? "works" : "FAILS" });
  say(`CASE ${name}: ${describe(outcome)}`);
}

async function main(): Promise<void> {
  const started = await startApple();
  apple = started;
  const { privateKey } = generateKeyPairSync("ec", { namedCurve: "P-256" });
  const pem = privateKey.export({ type: "pkcs8", format: "pem" }).toString();
  world.options.accountEnvironment = {
    APNS_PRIVATE_KEY: pem,
    APNS_KEY_ID: "E2EKEY0001",
    APNS_TEAM_ID: "E2ETEAM001",
    APNS_ORIGIN: started.origin,
  };
  world.options.appEnvironment = (name) => ({
    CODEBOT_TEST_NOTIFICATIONS_FILE: shownFile(name),
    CODEBOT_TEST_IDLE_SECONDS_FILE: idleFile(name),
  });
  await world.start();
  setIdle("host", 600);
  setIdle("client", 600);
  await world.startHost();
  const host = world.host;
  const bob = await world.addMember("Bob Member", "bob@example.com", "member");
  const client = await world.startClientApp();
  await world.signInApp(client, bob, false);
  const listed = await until(
    "the client app lists the host",
    () => client.call<Array<{ id: string; kind: string; state: string }>>(`async () => window.codebot.servers.list()`),
    (items) => items.some((item) => item.kind !== "local" && item.state === "online"),
    120_000,
  );
  const remoteId = listed.find((item) => item.kind !== "local")?.id ?? "";
  say(`client servers: ${JSON.stringify(listed).slice(0, 600)}`);
  for (const app of [host, client])
    await app.call(
      `async () => window.codebot.notifications.setPreference({ desktopNotifications: true, messagePreview: true })`,
    );
  await host.call(`async () => window.codebot.servers.setNotificationLevel({ serverId: "local", level: "all" })`);
  await client.call(
    `async (serverId) => window.codebot.servers.setNotificationLevel({ serverId, level: "all" })`,
    remoteId,
  );

  await world.startPage();
  const owner: Person = world.owner;
  await world.addPeer(owner.name);
  await world.addPeer(bob.name);
  await world.online(owner.name);
  await world.online(bob.name);
  const idOf = async (peer: string) => {
    const me = await world.ask(peer, "GET", "/v1/me");
    const body = JSON.stringify(me.body);
    say(`${peer} /v1/me: ${body.slice(0, 300)}`);
    return /"id":"([^"]+)"/u.exec(body)?.[1] ?? "";
  };
  const adaId = await idOf(owner.name);
  const bobId = await idOf(bob.name);
  const adaPhone: Phone = {
    name: "ada-phone",
    peer: owner.name,
    token: "a1".repeat(32),
    secret: randomBytes(32),
    hostId: world.hostId,
  };
  const bobPhone: Phone = {
    name: "bob-phone",
    peer: bob.name,
    token: "b1".repeat(32),
    secret: randomBytes(32),
    hostId: world.hostId,
  };
  phones.push(adaPhone, bobPhone);
  await registerPhone(adaPhone);
  await registerPhone(bobPhone);
  const apps = { host, client };

  const direct = (app: AppHandle, memberId: string, text: string) =>
    app.call(
      `async ({ memberId, text }) => { await window.codebot.servers.sendDirectMessage({ memberId, text, clientMessageId: crypto.randomUUID() }); return true; }`,
      { memberId, text },
    );
  const chatSend = (app: AppHandle, serverId: string, text: string, mentions: string[] = [], channelId = "trip") =>
    app.call(
      `async ({ serverId, text, mentions, channelId }) => { await window.codebot.agent.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId, text, recipientAgentId: null, replyToMessageId: null, attachmentDraftIds: [], ...(mentions.length ? { mentionMemberIds: mentions } : {}) }, serverId); return true; }`,
      { serverId, text, mentions, channelId },
    );

  if (wanted("agent")) {
    const reply = await observe(
      apps,
      async () => {
        await host.call(
          `async () => { await window.codebot.agent.createAgent({ name: "Helper", description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "plan the trip" }, "local"); return true; }`,
        );
      },
      20_000,
    );
    const toAda = reply.phone["ada-phone"] ?? [];
    const desk = reply.desktop.host ?? [];
    const phoneOk =
      toAda.length === 1 &&
      toAda[0]?.path.startsWith("/production/3/device/") === true &&
      toAda[0]?.opened?.kind === "reply" &&
      toAda[0]?.opened?.title === "Helper" &&
      (toAda[0]?.opened?.body ?? "").includes("E2E claude reply");
    const deskOk = desk.some((entry) => entry.title.includes("Helper") && entry.body.includes("E2E claude reply"));
    checks.add(
      "agent reply: one push to the owner's phone, production, kind reply, title and preview",
      phoneOk,
      describe(reply),
    );
    checks.add("agent reply: a desktop notification on the host", deskOk, desk);
    checks.add("agent reply: no push to Bob", (reply.phone["bob-phone"] ?? []).length === 0, describe(reply));
    row("agent reply to the owner", deskOk, phoneOk, reply);

    const helper = await host.call<string>(
      `async () => (await window.codebot.agent.listAgents("local")).find((agent) => agent.name === "Helper")?.id ?? ""`,
    );
    const question = await observe(
      apps,
      async () => {
        await host.call(
          `async (agentId) => { await window.codebot.agent.sendMessage({ agentId, text: "[claude ask] which day?", clientMessageId: crypto.randomUUID() }); return true; }`,
          helper,
        );
      },
      15_000,
    );
    const asked = question.phone["ada-phone"] ?? [];
    const askOk = asked.length === 1 && asked[0]?.opened?.kind === "input" && asked[0]?.opened?.title === "Helper";
    const askDesk = (question.desktop.host ?? []).some((entry) => entry.title.includes("Helper"));
    checks.add("agent question: one push to the owner's phone, kind input", askOk, describe(question));
    checks.add("agent question: a desktop notification on the host", askDesk, describe(question));
    checks.add("agent question: no push to Bob", (question.phone["bob-phone"] ?? []).length === 0, describe(question));
    row("agent question to the owner", askDesk, askOk, question);
  }

  if (wanted("direct")) {
    await quiet();
    const toBob = await observe(apps, () => direct(host, bobId, "See you at six").then(() => undefined));
    const bobPushes = toBob.phone["bob-phone"] ?? [];
    const phoneOk =
      bobPushes.length === 1 &&
      bobPushes[0]?.opened?.kind === "direct-message" &&
      bobPushes[0]?.opened?.title === "Ada Owner" &&
      bobPushes[0]?.opened?.body === "See you at six" &&
      bobPushes[0]?.opened?.agentId === `direct:${adaId}`;
    const deskOk = (toBob.desktop.client ?? []).some((entry) => entry.body.includes("See you at six"));
    checks.add("direct Ada to Bob: one push to Bob's phone with the name and the text", phoneOk, describe(toBob));
    checks.add("direct Ada to Bob: a desktop notification on Bob's computer", deskOk, describe(toBob));
    checks.add(
      "direct Ada to Bob: nothing to the sender",
      (toBob.phone["ada-phone"] ?? []).length === 0 && (toBob.desktop.host ?? []).length === 0,
      describe(toBob),
    );
    row("direct message owner to member", deskOk, phoneOk, toBob);

    const again = await observe(apps, () => direct(host, bobId, "and one more thing").then(() => undefined));
    const second = again.phone["bob-phone"] ?? [];
    const secondOk = second.length === 1 && second[0]?.opened?.body === "and one more thing";
    checks.add(
      "direct Ada to Bob, a second message in a row: Bob's computer showing the first does not stop the push",
      secondOk,
      describe(again),
    );
    row(
      "second direct message in a row (Bob's computer is open)",
      (again.desktop.client ?? []).length >= 1,
      secondOk,
      again,
    );

    await client.call(`async (id) => window.codebot.servers.select(id)`, remoteId);
    const toAda = await observe(apps, () => direct(client, adaId, "On my way").then(() => undefined));
    const adaPushes = toAda.phone["ada-phone"] ?? [];
    const phoneOk2 =
      adaPushes.length === 1 &&
      adaPushes[0]?.opened?.kind === "direct-message" &&
      adaPushes[0]?.opened?.body === "On my way";
    const deskOk2 = (toAda.desktop.host ?? []).some((entry) => entry.body.includes("On my way"));
    checks.add("direct Bob to Ada: one push to Ada's phone", phoneOk2, describe(toAda));
    checks.add("direct Bob to Ada: a desktop notification on the host", deskOk2, describe(toAda));
    checks.add(
      "direct Bob to Ada: nothing to the sender",
      (toAda.phone["bob-phone"] ?? []).length === 0 && (toAda.desktop.client ?? []).length === 0,
      describe(toAda),
    );
    row("direct message member to owner", deskOk2, phoneOk2, toAda);
  }

  if (wanted("group")) {
    await host.call(
      `async () => window.codebot.hostAdmin.setAdvancedFeature({ feature: "channels", enabled: true }, "local")`,
    );
    await host.call(
      `async (bobId) => window.codebot.agent.channelCommand({ type: "save", operationId: crypto.randomUUID(), channelId: "trip", draft: { name: "Weekend trip", title: "", instructions: "", members: [], leadAgentId: null, people: [{ memberId: bobId }], talk: "people" } }, "local")`,
      bobId,
    );
    await quiet();
    const first = await observe(apps, () => chatSend(host, "local", "dinner at eight?").then(() => undefined));
    const bobPushes = first.phone["bob-phone"] ?? [];
    const phoneOk =
      bobPushes.length === 1 &&
      bobPushes[0]?.opened?.kind === "chat-message" &&
      bobPushes[0]?.opened?.title === "Weekend trip" &&
      bobPushes[0]?.opened?.body === "Ada Owner: dinner at eight?";
    const deskOk = (first.desktop.client ?? []).some((entry) => entry.body.includes("dinner at eight?"));
    checks.add("group Ada: one push to Bob's phone, title the chat, body name: text", phoneOk, describe(first));
    checks.add("group Ada: a desktop notification on Bob's computer", deskOk, describe(first));
    checks.add(
      "group Ada: nothing to the sender",
      (first.phone["ada-phone"] ?? []).length === 0 && (first.desktop.host ?? []).length === 0,
      describe(first),
    );
    row("group message owner to member (no mention)", deskOk, phoneOk, first);

    const back = await observe(apps, () => chatSend(client, remoteId, "yes, eight is fine").then(() => undefined));
    const adaPushes = back.phone["ada-phone"] ?? [];
    const phoneOk2 = adaPushes.length === 1 && adaPushes[0]?.opened?.body === "Bob Member: yes, eight is fine";
    const deskOk2 = (back.desktop.host ?? []).some((entry) => entry.body.includes("yes, eight is fine"));
    checks.add("group Bob: one push to Ada's phone", phoneOk2, describe(back));
    checks.add("group Bob: a desktop notification on the host", deskOk2, describe(back));
    row("group message member to owner (no mention)", deskOk2, phoneOk2, back);

    await setLevel(bob.name, "trip", "nothing");
    await quiet();
    const muted = await observe(apps, () => chatSend(host, "local", "anyone there?").then(() => undefined));
    const phoneMuted = (muted.phone["bob-phone"] ?? []).length === 0;
    const deskMuted = (muted.desktop.client ?? []).length === 0;
    checks.add("group, chat muted by Bob: no push", phoneMuted, describe(muted));
    checks.add("group, chat muted by Bob: no desktop notification", deskMuted, describe(muted));
    row("muted chat, no mention", deskMuted, phoneMuted, muted);

    const mention = await observe(apps, () =>
      chatSend(host, "local", "@Bob please answer", [bobId]).then(() => undefined),
    );
    const phoneMention = (mention.phone["bob-phone"] ?? []).length === 1;
    const deskMention = (mention.desktop.client ?? []).some((entry) => entry.body.includes("please answer"));
    checks.add("group, chat muted, a mention: a push to Bob", phoneMention, describe(mention));
    checks.add(
      "group, chat muted, a mention: a desktop notification on Bob's computer",
      deskMention,
      describe(mention),
    );
    row("muted chat, with a mention", deskMention, phoneMention, mention);
    await setLevel(bob.name, "trip", null);
  }

  if (wanted("guest")) {
    await host.call(
      `async () => window.codebot.hostAdmin.setAdvancedFeature({ feature: "channels", enabled: true }, "local")`,
    );
    const save = (channelId: string, name: string, people: string[]) =>
      host.call(
        `async ({ channelId, name, people }) => window.codebot.agent.channelCommand({ type: "save", operationId: crypto.randomUUID(), channelId, draft: { name, title: "", instructions: "", members: [], leadAgentId: null, people: people.map((memberId) => ({ memberId })), talk: "people" } }, "local")`,
        { channelId, name, people },
      );
    await save("picnic", "Picnic", []);
    await save("secret-trip", "Secret trip", [bobId]);
    const invited = await until(
      "the invitation of the guest",
      () =>
        host.call<{ invites: Array<{ inviteUrl: string }> }>(
          `async () => window.codebot.agent.channelGuests({ channelId: "picnic", action: "invite", email: "cleo@example.com", showEarlier: false }, "local")`,
        ),
      (value) => value.invites.length >= 1,
      120_000,
    );
    const inviteToken = new URL(invited.invites[0]?.inviteUrl ?? "http://x/").searchParams.get("invite") ?? "";
    const cleo = await world.signUp("Cleo Guest", "cleo@example.com");
    const accepted = await world.api("/v2/remote/invites/accept", cleo.token, { token: inviteToken });
    say(`guest accept: ${accepted.status}`);
    const door = await until(
      "the guest's account lists the chat",
      () => world.useGuestChatHost(cleo.name),
      (found) => found,
      60_000,
    );
    checks.add("chat guest: the guest joins the host of the chat", door && accepted.status === 200, accepted.status);
    await world.addPeer(cleo.name);
    await world.online(cleo.name);
    await until(
      "the guest is in the chat",
      () => world.ask(cleo.name, "POST", "/v1/channels/guest-view", {}),
      (answer) => answer.status === 200,
      60_000,
    );
    const cleoId = await idOf(cleo.name);
    const doorId = world.targets.get(cleo.name)?.hostId ?? "";
    const support = (await world.ask(cleo.name, "GET", "/v1/compatibility")).body;
    const absent = isDynamicRecord(support) && Array.isArray(support.absent) ? support.absent : [];
    const listed = isDynamicRecord(support) && Array.isArray(support.capabilities) ? support.capabilities : [];
    checks.add(
      "chat guest: the chat names push notifications",
      listed.length > 0 && !absent.includes("push-notifications-v1"),
      JSON.stringify(support).slice(0, 1200),
    );
    const cleoPhone: Phone = {
      name: "cleo-phone",
      peer: cleo.name,
      token: "c1".repeat(32),
      secret: randomBytes(32),
      hostId: doorId,
    };
    phones.push(cleoPhone);
    const registered = await registerPhone(cleoPhone).then(
      () => true,
      (error) => {
        say(`guest registration: ${String(error)}`);
        return false;
      },
    );
    checks.add("chat guest: the phone registers with the chat", registered);
    await quiet();

    const first = await observe(apps, () =>
      chatSend(host, "local", "picnic at noon?", [], "picnic").then(() => undefined),
    );
    const toCleo = first.phone["cleo-phone"] ?? [];
    const guestOk =
      toCleo.length === 1 &&
      toCleo[0]?.opened?.kind === "chat-message" &&
      toCleo[0]?.opened?.serverId === doorId &&
      toCleo[0]?.opened?.agentId === "picnic" &&
      toCleo[0]?.opened?.title === "Picnic" &&
      toCleo[0]?.opened?.body === "Ada Owner: picnic at noon?";
    checks.add(
      "chat guest: one push to the guest's phone, for the chat on the chat's address",
      guestOk,
      describe(first),
    );
    checks.add(
      "chat guest: no push to a member who is not in the chat",
      (first.phone["bob-phone"] ?? []).length === 0,
      describe(first),
    );
    row("chat guest gets a group message", true, guestOk, first);

    const other = await observe(apps, () =>
      chatSend(host, "local", "only for Bob", [], "secret-trip").then(() => undefined),
    );
    const privateOk = (other.phone["cleo-phone"] ?? []).length === 0;
    checks.add("chat guest: no push for a chat that the guest is not in", privateOk, describe(other));
    row("chat guest, another chat (privacy)", true, privateOk, other);

    const back = await observe(apps, async () => {
      await world.ask(cleo.name, "POST", "/v1/channels/commands", {
        type: "send",
        operationId: crypto.randomUUID(),
        channelId: "picnic",
        text: "noon is good",
        recipientAgentId: null,
        replyToMessageId: null,
        attachmentDraftIds: [],
      });
    });
    const senderQuiet = (back.phone["cleo-phone"] ?? []).length === 0;
    const toAda = back.phone["ada-phone"] ?? [];
    checks.add("chat guest sends: no push to the guest", senderQuiet, describe(back));
    checks.add(
      "chat guest sends: one push to the owner's phone",
      toAda.length === 1 && (toAda[0]?.opened?.body ?? "").includes("noon is good"),
      describe(back),
    );
    row("chat guest sends a message", (back.desktop.host ?? []).length >= 1, senderQuiet && toAda.length === 1, back);

    await world.ask(cleo.name, "POST", "/v1/agent-notification-levels/set", { agentId: "picnic", level: "nothing" });
    await sleep(1_500);
    const muted = await observe(apps, () =>
      chatSend(host, "local", "still there?", [], "picnic").then(() => undefined),
    );
    const mutedOk = (muted.phone["cleo-phone"] ?? []).length === 0;
    checks.add("chat guest muted the chat: no push", mutedOk, describe(muted));
    row("chat guest, muted chat", true, mutedOk, muted);
    const called = await observe(apps, () =>
      chatSend(host, "local", "@Cleo answer please", [cleoId], "picnic").then(() => undefined),
    );
    const calledOk = (called.phone["cleo-phone"] ?? []).length === 1;
    checks.add("chat guest muted the chat, a mention: one push", calledOk, describe(called));
    row("chat guest, muted chat with a mention", true, calledOk, called);
    await world.ask(cleo.name, "POST", "/v1/agent-notification-levels/set", { agentId: "picnic", level: null });

    await registerPhone(cleoPhone, { preview: false });
    const hidden = await observe(apps, () =>
      chatSend(host, "local", "secret picnic plan", [], "picnic").then(() => undefined),
    );
    const hiddenOk =
      (hidden.phone["cleo-phone"] ?? []).length === 1 &&
      !(hidden.phone["cleo-phone"]?.[0]?.opened?.body ?? "secret").includes("secret");
    checks.add("chat guest, previews off: the push has no text", hiddenOk, describe(hidden));
    row("chat guest, previews off", true, hiddenOk, hidden);

    await registerPhone(cleoPhone, { away: false });
    const open = await observe(apps, () => chatSend(host, "local", "app open?", [], "picnic").then(() => undefined));
    const openOk = (open.phone["cleo-phone"] ?? []).length === 0;
    checks.add("chat guest, phone app in front: no push", openOk, describe(open));
    row("chat guest, phone app in front", true, openOk, open);
    await removePhone(cleoPhone);
  }

  if (wanted("levels")) {
    await setLevel(bob.name, null, "nothing");
    await sleep(1_500);
    const server = await observe(apps, () => direct(host, bobId, "server muted?").then(() => undefined));
    const phoneOk = (server.phone["bob-phone"] ?? []).length === 0;
    const deskOk = (server.desktop.client ?? []).length === 0;
    checks.add("server level nothing (Bob): no push", phoneOk, describe(server));
    checks.add("server level nothing (Bob): no desktop notification", deskOk, describe(server));
    row("server level nothing", deskOk, phoneOk, server);
    await setLevel(bob.name, null, "all");

    await client.call(`async (serverId) => window.codebot.servers.setMuted({ serverId, muted: true })`, remoteId);
    await registerPhone(bobPhone, { mutedUntil: Math.ceil(Date.now() / 1000) + 3_600 });
    await quiet();
    const mutedServer = await observe(apps, () => direct(host, bobId, "muted server?").then(() => undefined));
    const phoneMuted = (mutedServer.phone["bob-phone"] ?? []).length === 0;
    const deskMuted = (mutedServer.desktop.client ?? []).length === 0;
    checks.add("server muted on the phone: no push", phoneMuted, describe(mutedServer));
    checks.add("server muted on Bob's computer: no desktop notification", deskMuted, describe(mutedServer));
    row("muted server", deskMuted, phoneMuted, mutedServer);
    await client.call(`async (serverId) => window.codebot.servers.setMuted({ serverId, muted: false })`, remoteId);

    await registerPhone(bobPhone, { preview: false });
    await client.call(
      `async () => window.codebot.notifications.setPreference({ desktopNotifications: true, messagePreview: false })`,
    );
    await quiet();
    const hidden = await observe(apps, () => direct(host, bobId, "secret plan").then(() => undefined));
    const push = hidden.phone["bob-phone"]?.[0]?.opened;
    const phoneHidden = (hidden.phone["bob-phone"] ?? []).length === 1 && push?.body === "Sent a message";
    const desk = hidden.desktop.client ?? [];
    const deskHidden = desk.length === 1 && !desk[0]?.body.includes("secret plan");
    checks.add("previews off: the push has no text", phoneHidden, describe(hidden));
    checks.add("previews off: the desktop notification has no text", deskHidden, describe(hidden));
    row("previews off", deskHidden, phoneHidden, hidden);
    await client.call(
      `async () => window.codebot.notifications.setPreference({ desktopNotifications: true, messagePreview: true })`,
    );
    await registerPhone(bobPhone);
  }

  if (wanted("presence")) {
    await registerPhone(bobPhone, { away: false });
    const front = await observe(apps, () => direct(host, bobId, "phone open").then(() => undefined));
    const phoneFront = (front.phone["bob-phone"] ?? []).length === 0;
    checks.add("phone app in front: no push", phoneFront, describe(front));
    row("phone app in front", true, phoneFront, front);
    await registerPhone(bobPhone);

    await quiet();
    setIdle("client", 0);
    await sleep(12_000);
    const atDesk = await observe(apps, () => direct(host, bobId, "at your desk?").then(() => undefined));
    setIdle("client", 600);
    const phoneQuiet = (atDesk.phone["bob-phone"] ?? []).length === 0;
    const deskShown = (atDesk.desktop.client ?? []).length === 1;
    checks.add("Bob at his computer: the computer shows it", deskShown, describe(atDesk));
    checks.add("Bob at his computer: no push to his phone", phoneQuiet, describe(atDesk));
    checks.add(
      "Bob at his computer: the host logs the reason",
      atDesk.logs.some((line) => line.includes("member-at-another-computer")),
      atDesk.logs,
    );
    row("member at the computer", deskShown, phoneQuiet, atDesk);

    setIdle("host", 0);
    await sleep(2_000);
    const ownerDesk = await observe(apps, () => direct(client, adaId, "Ada, at the Mac?").then(() => undefined));
    setIdle("host", 600);
    const phoneOwnerQuiet = (ownerDesk.phone["ada-phone"] ?? []).length === 0;
    const deskOwner = (ownerDesk.desktop.host ?? []).length === 1;
    checks.add("Ada at the host computer: the host shows it", deskOwner, describe(ownerDesk));
    checks.add("Ada at the host computer: no push to her phone", phoneOwnerQuiet, describe(ownerDesk));
    checks.add(
      "Ada at the host computer: the host logs the reason",
      ownerDesk.logs.some((line) => line.includes("owner-at-the-host-computer")),
      ownerDesk.logs,
    );
    row("owner at the host computer", deskOwner, phoneOwnerQuiet, ownerDesk);
  }

  if (wanted("own")) {
    await client
      .call(`async () => { await window.codebot.host.start(); return true; }`)
      .catch((error) => say(String(error)));
    const listedOwn = await until(
      "Bob's computer is in his account",
      async () => JSON.stringify((await world.api("/v2/remote/hosts", bob.token)).body),
      (text) => (text.match(/"hostId"/gu) ?? []).length >= 2,
    );
    const hosts = listedHosts(JSON.parse(listedOwn));
    const own = hosts.find((entry) => entry.hostId !== world.hostId);
    const device = await world.newDevice("Bob Phone Own", bob);
    world.targets.set(device.name, { hostId: own?.hostId ?? "", hostKey: own?.devicePublicKey ?? "" });
    await world.addPeer(device.name);
    await world.online(device.name);
    const ownPhone: Phone = { ...bobPhone, name: "bob-phone-own", peer: device.name, hostId: own?.hostId ?? "" };
    await registerPhone(ownPhone);
    await quiet();
    const both = await observe(apps, () => direct(host, bobId, "one push only").then(() => undefined));
    const count = (apple?.pushes ?? []).filter(
      (push) => push.at >= Date.now() - 12_000 && push.path.endsWith(bobPhone.token),
    );
    const single = (both.phone["bob-phone"] ?? []).length === 1;
    checks.add("phone on both computers: exactly one push", single, { count: count.length, detail: describe(both) });
    row("no double push (phone on both computers)", true, single, both);

    await removePhone(bobPhone);
    await sleep(1_000);
    const brother = await observe(apps, () => direct(host, bobId, "did you get this?").then(() => undefined));
    const got = (brother.phone["bob-phone"] ?? []).length === 1;
    const deskBrother = (brother.desktop.client ?? []).length === 1;
    checks.add("phone only on Bob's own computer: Bob's computer shows it", deskBrother, describe(brother));
    checks.add(
      "phone only on Bob's own computer: no push, and the host logs no-phone-registered",
      !got && brother.logs.some((line) => line.includes("no-phone-registered")),
      brother.logs,
    );
    row("brother case: phone registered only with his own computer (gap)", deskBrother, got, brother);
    await registerPhone(bobPhone);
  }
}

let code = 1;
try {
  await main();
  code = (await checks.writeReport("notifications-e2e")) ? 0 : 1;
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
  await checks.writeReport("notifications-e2e").catch(() => undefined);
} finally {
  say("\nTABLE");
  for (const entry of table) say(`| ${entry.case} | ${entry.desktop} | ${entry.phone} |`);
  await world.stop();
  apple?.close();
}
say(`RESULT: ${code === 0 ? "PASS" : "FAIL"} (${world.runDir})`);
process.exit(code);
