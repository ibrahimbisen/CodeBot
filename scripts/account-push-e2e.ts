// The iPhone push relay of the account service (Live Activities and notifications), with a mock of Apple's HTTP/2
// service: the headers, the two Apple addresses, the answers, the settings that are missing or wrong.
import { generateKeyPairSync } from "node:crypto";
import { createServer, type Http2Server, type IncomingHttpHeaders, type ServerHttp2Session } from "node:http2";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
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
