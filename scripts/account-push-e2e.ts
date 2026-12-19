// The iPhone push relay of the account service (Live Activities and notifications), with a mock of Apple's HTTP/2
// service: the headers, the two Apple addresses, the answers, the settings that are missing or wrong.
import { Database } from "bun:sqlite";
import { generateKeyPairSync } from "node:crypto";
import { createServer, type Http2Server, type IncomingHttpHeaders, type ServerHttp2Session } from "node:http2";
import { join } from "node:path";
import { type DynamicRecord, isDynamicRecord } from "@codebot/contracts/runtime-values";
import { jwtVerify } from "jose";
import {
  type AccountService,
  api,
  Checks,
  closeAll,
  errorCode,
  freePort,
  registerHost,
  startAccountService,
  startRemoteSession,
  textField,
} from "./account-e2e-support";

const KEY_ID = "E2EKEY0001";
const TEAM_ID = "E2ETEAM001";
const TOKEN = "ab".repeat(32);
const GONE_TOKEN = "cd".repeat(32);
const REFUSED_TOKEN = "ef".repeat(32);
const BUSY_TOKEN = "12".repeat(32);
const OTHER_TOKEN = "34".repeat(32);
const BLOCKER_TOKEN = "56".repeat(32);

const checks = new Checks();
const services: AccountService[] = [];

interface ApplePush {
  path: string;
  headers: IncomingHttpHeaders;
  body: unknown;
}

async function startAppleMock() {
  const pushes: ApplePush[] = [];
  const sessions = new Set<ServerHttp2Session>();
  let connections = 0;
  const server: Http2Server = createServer();
  server.on("session", (session) => {
    connections += 1;
    sessions.add(session);
    session.on("close", () => sessions.delete(session));
  });
  server.on("stream", (stream, headers) => {
    let text = "";
    stream.setEncoding("utf8");
    stream.on("data", (chunk: string) => {
      text += chunk;
    });
    stream.on("end", () => {
      const path = String(headers[":path"]);
      pushes.push({ path, headers, body: JSON.parse(text) });
      const answer = (status: number, reason?: string) => {
        stream.respond({ ":status": status });
        stream.end(reason ? JSON.stringify({ reason }) : "");
      };
      if (path.endsWith(GONE_TOKEN)) answer(410, "Unregistered");
      else if (path.endsWith(REFUSED_TOKEN)) answer(403, "InvalidProviderToken");
      else if (path.endsWith(BUSY_TOKEN)) answer(503, "ServiceUnavailable");
      else answer(200);
    });
  });
  const port = await freePort();
  await new Promise<void>((ready) => server.listen(port, "127.0.0.1", ready));
  return {
    origin: `http://127.0.0.1:${port}`,
    pushes,
    connections: () => connections,
    dropConnections: () => {
      for (const session of sessions) session.destroy();
    },
    close: () => {
      for (const session of sessions) session.destroy();
      server.close();
    },
  };
}

async function start(environment: Record<string, string>): Promise<AccountService> {
  const port = await freePort();
  const service = await startAccountService({ port, provider: null, clientId: "", clientSecret: "", environment });
  services.push(service);
  return service;
}

async function hostOf(service: AccountService) {
  const signedUp = await api(service.origin, "/v1/auth/password/sign-up", {
    body: { email: "owner@example.com", password: "e2e-own-password-7c1d" },
  });
  const token = textField(signedUp.body, "sessionToken");
  return { ...(await registerHost(service.origin, token, "Studio")), token };
}

function activity(token: string, environment: "development" | "production" = "development") {
  const timestamp = Math.floor(Date.now() / 1000);
  return {
    token,
    environment,
    event: "update",
    sealed: "c2VhbGVk",
    timestamp,
    staleAt: timestamp + 900,
    priority: 10,
    alert: null,
  };
}

async function phoneInvitations(service: AccountService, apple: Awaited<ReturnType<typeof startAppleMock>>) {
  const account = async (name: string, device: DynamicRecord = {}) => {
    const email = `${name}@example.com`;
    const body = { email, password: "e2e-own-password-7c1d", ...device };
    const answer = await api(service.origin, "/v1/auth/password/sign-up", { body });
    const database = new Database(join(service.dataDir, "account.sqlite"));
    database.query("INSERT INTO account_confirmed_emails SELECT id, email, 1 FROM users WHERE email = ?").run(email);
    database.close();
    return { email, body, token: textField(answer.body, "sessionToken") };
  };
  const phone = () => ({ deviceId: crypto.randomUUID(), deviceName: "Phone", platform: "ios" });
  const inviter = await account("inviter");
  const host = await registerHost(service.origin, inviter.token, "Studio");
  const guest = await account("guest", phone());
  const device = (token: string, body: DynamicRecord | null) =>
    api(service.origin, "/v2/me/push-device", { token, ...(body ? { method: "PUT", body } : { method: "DELETE" }) });
  const invite = async (email: string, chatKey = "chat") => {
    const before = apple.pushes.length;
    const answer = await api(service.origin, `/v2/remote/hosts/${host.hostId}/chat-invitations`, {
      token: inviter.token,
      body: { chatKey, chatName: "Secret chat name", email },
    });
    await new Promise((done) => setTimeout(done, 400));
    return { answer, pushes: apple.pushes.slice(before) };
  };

  const none = await invite(guest.email);
  checks.add("invitation push: no phone, no push", none.answer.status === 201 && none.pushes.length === 0, none);
  const good = { token: TOKEN, environment: "production" };
  const desktop = await device(inviter.token, good);
  checks.add("push device: only a phone session", desktop.status === 403, desktop);
  const bad = [
    await device(guest.token, { token: "not-hex", environment: "production" }),
    await device(guest.token, { token: TOKEN, environment: "other" }),
    await device(guest.token, { token: `${TOKEN}/../x`, environment: "production" }),
  ];
  checks.add(
    "push device: a bad body is 400",
    bad.every((answer) => answer.status === 400),
    bad,
  );
  checks.add("push device: no sign-in is 401", (await device("wrong", good)).status === 401);
  const saved = [await device(guest.token, good), await device(guest.token, good)];
  checks.add(
    "push device: saved, also the second time",
    saved.every((answer) => answer.status === 204),
    saved,
  );

  const { answer, pushes } = await invite(guest.email);
  const [push] = pushes;
  const inviteId = textField(answer.body, "inviteId");
  checks.add(
    "invitation push: one push to the app, on the production address",
    pushes.length === 1 &&
      push?.path === `/production/3/device/${TOKEN}` &&
      push.headers["apns-topic"] === "run.codebot.mobile" &&
      push.headers["apns-push-type"] === "alert",
    pushes,
  );
  const data = { kind: "chat-invitation", inviteId };
  checks.add(
    "invitation push: the text has no name, email or chat, and the data has the ID",
    JSON.stringify(push?.body) ===
      JSON.stringify({
        aps: { alert: { title: "CodeBot", body: "You have an invitation to a chat" } },
        data,
        body: data,
      }),
    push?.body,
  );
  const unknown = await invite("nobody@example.com");
  checks.add("invitation push: an email with no account sends nothing", unknown.pushes.length === 0);

  const again = await api(service.origin, "/v1/auth/password/sign-in", { body: { ...guest.body, ...phone() } });
  const secondToken = textField(again.body, "sessionToken");
  await device(secondToken, good);
  checks.add("push device: one phone has one row", (await invite(guest.email)).pushes.length === 1);
  await device(guest.token, { token: GONE_TOKEN, environment: "production" });
  const twoPhones = await invite(guest.email);
  const afterGone = await invite(guest.email);
  checks.add(
    "invitation push: each phone gets it, and an ended phone is forgotten",
    twoPhones.pushes.length === 2 && afterGone.pushes.length === 1,
    { two: twoPhones.pushes.length, after: afterGone.pushes.length },
  );
  await device(guest.token, { token: REFUSED_TOKEN, environment: "production" });
  const refused = await invite(guest.email);
  checks.add(
    "invitation push: an error of Apple changes nothing for the inviter",
    refused.answer.status === 201 && refused.pushes.length === 2,
    refused,
  );
  const sixth = await invite(guest.email);
  const seventh = await invite(guest.email);
  checks.add(
    "invitation push: at most 6 in 15 minutes for a person",
    sixth.pushes.length === 2 && seventh.answer.status === 201 && seventh.pushes.length === 0,
    { sixth: sixth.pushes.length, seventh: seventh.pushes.length },
  );

  const unconfirmed = await account("unconfirmed", phone());
  await device(unconfirmed.token, { ...good, token: "78".repeat(32) });
  const database = new Database(join(service.dataDir, "account.sqlite"));
  database
    .query("DELETE FROM account_confirmed_emails WHERE user_id = (SELECT id FROM users WHERE email = ?)")
    .run(unconfirmed.email);
  database.close();
  checks.add(
    "invitation push: none for a typed email that is not confirmed",
    (await invite(unconfirmed.email)).pushes.length === 0,
  );

  const taker = await account("taker", phone());
  await device(taker.token, good);
  checks.add(
    "invitation push: another account with the same phone gets no new limit",
    (await invite(taker.email)).pushes.length === 0,
  );

  const otherPhone = { ...good, token: OTHER_TOKEN };
  const other = await account("other", phone());
  await device(other.token, otherPhone);
  checks.add("push device: a saved phone gets a push", (await invite(other.email)).pushes.length === 1);
  await device(other.token, null);
  checks.add("push device: after DELETE no push", (await invite(other.email)).pushes.length === 0);
  await device(other.token, otherPhone);
  await api(service.origin, "/v1/mobile-auth/session", { token: other.token, method: "DELETE" });
  checks.add("push device: after sign-out no push", (await invite(other.email)).pushes.length === 0);

  const blocker = await account("blocker", phone());
  await device(blocker.token, { ...good, token: BLOCKER_TOKEN });
  const first = await invite(blocker.email);
  const declined = await api(
    service.origin,
    `/v2/chat-invitations/${textField(first.answer.body, "inviteId")}/decline`,
    { token: blocker.token, body: { block: true } },
  );
  const blocked = await invite(blocker.email, "other-chat");
  checks.add(
    "invitation push: none from a blocked person",
    first.pushes.length === 1 && declined.status === 204 && blocked.pushes.length === 0,
    { first: first.pushes.length, declined, blocked: blocked.pushes.length },
  );
}

async function serverInvitationPushes(service: AccountService, apple: Awaited<ReturnType<typeof startAppleMock>>) {
  const signUp = async (name: string, device: DynamicRecord = {}) => {
    const email = `${name}@example.com`;
    const answer = await api(service.origin, "/v1/auth/password/sign-up", {
      body: { email, password: "e2e-own-password-7c1d", ...device },
    });
    const database = new Database(join(service.dataDir, "account.sqlite"));
    database.query("INSERT INTO account_confirmed_emails SELECT id, email, 1 FROM users WHERE email = ?").run(email);
    database.close();
    return { email, token: textField(answer.body, "sessionToken") };
  };
  const phone = { deviceId: crypto.randomUUID(), deviceName: "Phone", platform: "ios" };
  const inviter = await signUp("server-inviter");
  const host = await registerHost(service.origin, inviter.token, "Secret server name");
  const guest = await signUp("server-guest", phone);
  const device = (body: DynamicRecord) =>
    api(service.origin, "/v2/me/push-device", { token: guest.token, method: "PUT", body });
  const invite = async (kind: "chat" | "server") => {
    const before = apple.pushes.length;
    const answer = await api(service.origin, `/v2/remote/hosts/${host.hostId}/${kind}-invitations`, {
      token: inviter.token,
      body: { email: guest.email, ...(kind === "server" ? { role: "member" } : { chatKey: "chat", chatName: "Chat" }) },
    });
    await new Promise((done) => setTimeout(done, 400));
    return { answer, pushes: apple.pushes.slice(before) };
  };
  const old = { token: "9a".repeat(32), environment: "production" };
  const badKinds = [
    await device({ ...old, kinds: "server" }),
    await device({ ...old, kinds: [1] }),
    await device({ ...old, kinds: Array.from({ length: 11 }, () => "chat") }),
  ];
  checks.add(
    "push device: bad kinds are 400",
    badKinds.every((answer) => answer.status === 400),
    badKinds,
  );
  await device(old);
  const toOld = await invite("server");
  checks.add(
    "server invitation push: a phone that does not say it supports servers gets none",
    toOld.answer.status === 201 && toOld.pushes.length === 0,
    toOld,
  );
  checks.add("server invitation push: the old phone still gets chats", (await invite("chat")).pushes.length === 1);
  await device({ ...old, kinds: ["chat", "server", "later"] });
  const { answer, pushes } = await invite("server");
  const data = { kind: "server-invitation", inviteId: textField(answer.body, "inviteId") };
  checks.add(
    "server invitation push: a new phone gets one, with no name in the text",
    pushes.length === 1 &&
      JSON.stringify(pushes[0]?.body) ===
        JSON.stringify({
          aps: { alert: { title: "CodeBot", body: "You have an invitation to a server" } },
          data,
          body: data,
        }),
    pushes,
  );
  checks.add("server invitation push: the new phone also gets chats", (await invite("chat")).pushes.length === 1);
  await device(old);
  checks.add(
    "server invitation push: none after the phone goes back to an old app",
    (await invite("server")).pushes.length === 0,
  );
}

async function run(): Promise<void> {
  const keys = generateKeyPairSync("ec", { namedCurve: "P-256" });
  const pem = String(keys.privateKey.export({ type: "pkcs8", format: "pem" })).trim();
  const apple = await startAppleMock();
  const settings = {
    APNS_PRIVATE_KEY: pem.replaceAll("\n", "\\n"),
    APNS_KEY_ID: KEY_ID,
    APNS_TEAM_ID: TEAM_ID,
    APNS_ORIGIN: apple.origin,
  };
  try {
    const service = await start(settings);
    const host = await hostOf(service);
    const send = (route: string, push: object) =>
      api(service.origin, `/v2/remote/hosts/${host.hostId}/${route}`, {
        body: { ...push, machineToken: host.machineToken },
      });

    const sent = await send("live-activity", activity(TOKEN));
    const push = apple.pushes.at(-1);
    checks.add("live activity: the service sends it and answers 204", sent.status === 204, sent);
    checks.add("live activity: a development token goes to the sandbox", push?.path === `/sandbox/3/device/${TOKEN}`);
    checks.add(
      "live activity: the topic and the type are the ones of a Live Activity",
      push?.headers["apns-topic"] === "run.codebot.mobile.push-type.liveactivity" &&
        push.headers["apns-push-type"] === "liveactivity" &&
        push.headers["apns-priority"] === "10",
      push?.headers,
    );
    const bearer = String(push?.headers.authorization ?? "").replace(/^bearer /u, "");
    const verified = await jwtVerify(bearer, keys.publicKey, { issuer: TEAM_ID });
    checks.add("live activity: the token is signed with the key", verified.protectedHeader.kid === KEY_ID);
    const aps = isDynamicRecord(push?.body) && isDynamicRecord(push.body.aps) ? push.body.aps : {};
    checks.add("live activity: the payload has the stale date", typeof aps["stale-date"] === "number", push?.body);

    await send("live-activity", activity(TOKEN, "production"));
    checks.add(
      "live activity: a production token goes to the production address",
      apple.pushes.at(-1)?.path === `/production/3/device/${TOKEN}`,
    );
    checks.add("connection: two pushes use one connection", apple.connections() === 1, apple.connections());

    const gone = await send("live-activity", activity(GONE_TOKEN));
    checks.add(
      "answer: an ended activity is 410",
      gone.status === 410 && errorCode(gone) === "live_activity_gone",
      gone,
    );
    const refused = await send("live-activity", activity(REFUSED_TOKEN));
    checks.add("answer: a refused push is 400", refused.status === 400, refused);
    const busy = await send("live-activity", activity(BUSY_TOKEN));
    checks.add("answer: a busy Apple is 503", busy.status === 503, busy);

    apple.dropConnections();
    await new Promise((done) => setTimeout(done, 200));
    const again = await send("live-activity", activity(TOKEN));
    checks.add("connection: a closed connection is made again", again.status === 204, again);

    const notification = await send("notification", {
      token: TOKEN,
      environment: "development",
      sessionId: await startRemoteSession(service.origin, host.token, host.hostId),
      sealed: "c2VhbGVk",
      sound: null,
      timestamp: Math.floor(Date.now() / 1000),
    });
    checks.add(
      "notification: the topic is the app",
      notification.status === 204 && apple.pushes.at(-1)?.headers["apns-topic"] === "run.codebot.mobile",
      notification,
    );

    await phoneInvitations(service, apple);
    await serverInvitationPushes(service, apple);

    const logs = service.logs.join("\n");
    checks.add("log: the reason of Apple is there", logs.includes("InvalidProviderToken"));
    checks.add(
      "log: no key, provider token or phone token",
      !logs.includes(pem.split("\n")[1] ?? pem) && !logs.includes(bearer) && !logs.includes(REFUSED_TOKEN),
    );

    const off = await start({});
    const offHost = await hostOf(off);
    const none = await api(off.origin, `/v2/remote/hosts/${offHost.hostId}/live-activity`, {
      body: { ...activity(TOKEN), machineToken: offHost.machineToken },
    });
    checks.add(
      "no key: 503 live_activity_unavailable",
      none.status === 503 && errorCode(none) === "live_activity_unavailable",
    );

    const wrong = await start({ ...settings, APNS_PRIVATE_KEY: "not a key", APNS_TEAM_ID: "" });
    const ready = await api(wrong.origin, "/health/ready");
    const text = wrong.logs.join("\n");
    checks.add(
      "wrong key: the service still runs and names each problem",
      ready.status === 200 && text.includes("APNS_PRIVATE_KEY is not") && text.includes("APNS_TEAM_ID must"),
      text,
    );
  } finally {
    apple.close();
  }
}

await checks.scenario("account push", run);
await closeAll({ services });
process.exit((await checks.writeReport("account-push-e2e")) ? 0 : 1);
