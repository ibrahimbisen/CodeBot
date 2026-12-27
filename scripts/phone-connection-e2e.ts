import { execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import type { TeamProtocolV2Json } from "@codebot/contracts/team-protocol/v2";
import type { RemoteTeamCommandResult } from "@codebot/team-client/remote-peer";
import { build, type Plugin } from "esbuild";
import { chromium } from "playwright-core";
import { REPO } from "../e2e/harness/paths";
import { api, Checks, freePort, startAccountService, textField } from "./account-e2e-support";
import { SHELL, say, sleep, startOwner, until } from "./chat-e2e-support";
import { startSignal, stopSignal } from "./signal-e2e-support";

const PASSWORD = "phone-connection-password-1";
const EMAIL = "owner@example.com";
const OUT = "phone-connection-e2e";
const background = process.env.CODEBOT_E2E_BACKGROUND === "1";
const soakMinutes = Number(process.env.SOAK_MINUTES ?? "0");
const teamClient = process.env.CODEBOT_TEAM_CLIENT_SOURCE;
const checks = new Checks();
const secret = () => randomBytes(48).toString("hex");
const closers: Array<() => Promise<unknown> | unknown> = [];

const otherTeamClient: Plugin = {
  name: "other-team-client",
  setup(builder) {
    if (!teamClient) return;
    builder.onResolve({ filter: /^@codebot\/team-client\/remote-peer$/ }, () => ({
      path: resolve(teamClient, "remote-peer.ts"),
    }));
  },
};

async function servePage(): Promise<string> {
  const bundle = await build({
    entryPoints: [join(REPO, "scripts", "phone-connection-e2e", "phone-page.ts")],
    bundle: true,
    write: false,
    format: "iife",
    platform: "browser",
    target: "es2022",
    plugins: [otherTeamClient],
  });
  const script = bundle.outputFiles[0]?.text ?? "";
  const web = createServer((request, response) => {
    const code = request.url === "/page.js";
    response.setHeader("Content-Type", code ? "text/javascript" : "text/html");
    response.end(code ? script : '<!doctype html><meta charset="utf-8"><script src="/page.js"></script>');
  });
  const port = await freePort();
  await new Promise<void>((ready) => web.listen(port, "127.0.0.1", ready));
  closers.push(() => web.close());
  return `http://127.0.0.1:${port}/`;
}

function processTree(root: number): number[] {
  const rows = execFileSync("ps", ["-axo", "pid=,ppid="], { encoding: "utf8" })
    .trim()
    .split("\n")
    .map((row) => row.trim().split(/\s+/u).map(Number));
  const found = [root];
  for (const parent of found) for (const [pid, ppid] of rows) if (ppid === parent && pid) found.push(pid);
  return found;
}

async function main(): Promise<void> {
  if (!existsSync(SHELL)) throw new Error(`No shell binary at ${SHELL}.`);
  const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "phone-connection-"));
  say(`run folder ${runDir}, team client ${teamClient ?? "of this checkout"}`);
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
  process.env.REMOTE_SIGNAL_IDLE_SECONDS = "40";
  const signalInput = {
    port: signalPort,
    healthPort,
    jwksUrl: `${service.origin}/.well-known/jwks.json`,
    controlPlaneUrl: service.origin,
    sessionSecret: secret(),
    webhookSecret,
    turnSecret: secret(),
    turnHost: "127.0.0.1",
    turnPort,
  };
  let signal = await startSignal(signalInput);
  closers.push(() => stopSignal(signal));

  const app = await startOwner(
    join(runDir, "owner"),
    service.origin.replace("127.0.0.1", "localhost"),
    SHELL,
    background ? { CODEBOT_SHELL_TEST_BACKGROUND: "phone.test" } : {},
  );
  closers.push(() => app.steps.stop());
  closers.push(() => {
    if (app.child.pid && app.child.signalCode === null) process.kill(-app.child.pid, "SIGTERM");
  });
  if (!(await app.steps.waitForHello(120_000))) throw new Error(`The page did not start. See ${app.log}.`);
  const call = <R>(source: string, arg?: unknown) => app.steps.run<R>(source, arg ?? null, 60_000);
  await call(
    `async ({ email, password }) => window.codebot.auth.passwordSignIn({ email, password, name: "Ada Owner", createAccount: true })`,
    { email: EMAIL, password: PASSWORD },
  );
  await until(
    "the owner is signed in",
    () => call<{ status: string }>(`async () => window.codebot.auth.getState()`),
    (state) => state.status === "signed_in",
  );
  await call(
    `async () => window.codebot.agent.channelCommand({ type: "save", operationId: "save-notes", channelId: "notes", draft: { name: "Notes", title: "", instructions: "", members: [], leadAgentId: null, people: [], talk: "people" } }, "local")`,
  );
  await call(`async () => { await window.codebot.host.start(); return true; }`).catch((error) => say(String(error)));
  const signedIn = await api(service.origin, "/v1/auth/password/sign-in", {
    body: { email: EMAIL, password: PASSWORD },
  });
  const token = /"(?:accessToken|token|sessionToken)":"([^"]+)"/u.exec(JSON.stringify(signedIn.body))?.[1] ?? "";
  const listed = await until(
    "the host is in the account",
    async () => JSON.stringify((await api(service.origin, "/v2/remote/hosts", { token })).body),
    (text) => text.includes('"hostId"') && text.includes('"devicePublicKey"'),
  );
  const hostId = /"hostId":"([^"]+)"/u.exec(listed)?.[1] ?? "";
  const hostKey = (/"devicePublicKey":"([^"]+)"/u.exec(listed)?.[1] ?? "").replaceAll("\\n", "\n");

  const server = await chromium.launchServer({ channel: "chrome", headless: true });
  const browserPid = server.process().pid ?? 0;
  closers.push(() => server.close());
  const browser = await chromium.connect(server.wsEndpoint());
  const page = await browser.newPage();
  await page.exposeFunction("phoneBootstrap", async (id: string, key: string, existing: string | null) => {
    const started = existing ? null : await api(service.origin, "/v2/remote/sessions", { token, body: { hostId: id } });
    const sessionId = existing ?? textField(started?.body ?? null, "sessionId");
    if (!sessionId) throw new Error(`no session: ${started?.status}`);
    const path = `/v2/remote/sessions/${encodeURIComponent(sessionId)}/ticket`;
    const ticket = await api(service.origin, path, { token, body: { clientPublicKey: key } });
    const signalUrl = textField(ticket.body, "signalUrl");
    if (!signalUrl) throw new Error(`no ticket: ${ticket.status}`);
    return JSON.stringify({ sessionId, signalUrl, ticket: textField(ticket.body, "ticket") });
  });
  await page.goto(await servePage());
  await page.waitForFunction(() => Boolean(window.phone));

  const connect = () => page.evaluate(([id, key]) => window.phone.connect(id ?? "", key ?? ""), [hostId, hostKey]);
  const ask = (method: string, path: string, body: TeamProtocolV2Json = null): Promise<RemoteTeamCommandResult> =>
    page.evaluate(([m, p, b]) => window.phone.request(String(m), String(p), JSON.parse(String(b))), [
      method,
      path,
      JSON.stringify(body),
    ] as const);
  const states = () => page.evaluate(() => window.phone.states.map((line) => line.state));
  const online = () =>
    until("the phone is online", connect, (answer) => answer.ok, 60_000).then(() => ask("GET", "/v1/compatibility"));
  const send = (operationId: string, text: string) =>
    ask("POST", "/v1/channels/commands", {
      type: "send",
      operationId,
      channelId: "notes",
      text,
      recipientAgentId: null,
      replyToMessageId: null,
      attachmentDraftIds: [],
    });
  const staysUp = async (name: string, act: () => Promise<string>) => {
    await online();
    const before = (await states()).length;
    const detail = await act();
    const after = await ask("GET", "/v1/channels");
    const lost = (await states()).slice(before).filter((state) => !state.startsWith("online"));
    checks.add(name, lost.length === 0 && after.status === 200, `${detail}; ${lost.join(", ") || "no drop"}`);
  };

  const first = await online();
  checks.add("the phone connects to the hidden computer", first.status === 200);

  await staysUp("one answer that cannot be read fails alone", async () => {
    await page.evaluate(() => {
      window.phone.spoil.answerOf = "/v1/channels";
    });
    const bad = await ask("GET", "/v1/channels");
    checks.add("the request with the bad answer fails", !bad.ok, bad.error);
    return bad.reference ?? "no reference";
  });

  await staysUp("one event that cannot be read is left out", async () => {
    await page.evaluate(() => {
      window.phone.spoil.events = 1;
      window.phone.events.length = 0;
    });
    await send(crypto.randomUUID(), "this event is spoiled");
    await sleep(1_000);
    await send(crypto.randomUUID(), "the next event arrives");
    await until(
      "the next event",
      () => page.evaluate(() => window.phone.events.length),
      (count) => count > 0,
      10_000,
    ).catch(() => 0);
    const left = await page.evaluate(() => [window.phone.spoil.events, window.phone.events.length]);
    checks.add("the event after it arrives", left[0] === 0 && (left[1] ?? 0) > 0, JSON.stringify(left));
    return "";
  });

  await staysUp("an event that the screen cannot use does not end the connection", async () => {
    await page.evaluate(() => window.phone.eventsFailed());
    await sleep(1_500);
    return "";
  });

  await staysUp("a network change keeps the connection", async () => {
    const sessions = await page.evaluate(() => window.phone.sessions.length);
    for (let change = 0; change < 3; change += 1) {
      await page.evaluate(() => window.phone.networkMoved());
      await sleep(2_500);
    }
    await sleep(6_000);
    return `${(await page.evaluate(() => window.phone.sessions.length)) - sessions} new connections`;
  });

  await staysUp("a large message that pauses for 35 s goes on", async () => {
    const text = "x".repeat(30_000);
    for (let count = 0; count < 12; count += 1) await send(crypto.randomUUID(), `${count} ${text}`);
    await page.evaluate(() => {
      window.phone.spoil.pauseMs = 35_000;
    });
    const read = await ask("POST", "/v1/channels/read", { channelId: "notes" });
    const paused = await page.evaluate(() => window.phone.spoil.pauseMs === 0);
    checks.add(
      "the large message was in parts and arrives whole",
      paused && read.status === 200,
      `${read.error ?? ""}`,
    );
    return `${JSON.stringify(read.body ?? null).length} characters`;
  });

  await staysUp("a restart of Signal does not end the connection", async () => {
    await stopSignal(signal);
    await sleep(3_000);
    signal = await startSignal(signalInput);
    await sleep(8_000);
    return "";
  });

  const sleepAndReturn = async (seconds: number, networkChanged: boolean) => {
    await online();
    const before = (await states()).length;
    await page.evaluate(() => window.phone.setActive(false));
    const pids = processTree(browserPid);
    for (const pid of pids) process.kill(pid, "SIGSTOP");
    try {
      await sleep(seconds * 1_000);
    } finally {
      for (const pid of pids.reverse()) process.kill(pid, "SIGCONT");
    }
    const returned = Date.now();
    await page.evaluate(() => window.phone.setActive(true));
    if (networkChanged) {
      await until(
        "the path is back",
        () => ask("GET", "/v1/channels"),
        (answer) => answer.status === 200,
      );
      await page.evaluate(() => window.phone.networkMoved());
    }
    await online();
    const ms = Date.now() - returned;
    await sleep(networkChanged ? 16_000 : 0);
    const lost = (await states()).slice(before).filter((state) => !state.startsWith("online"));
    checks.add(
      `the phone keeps its connection after ${seconds} s asleep${networkChanged ? " and a network change" : ""}`,
      ms < 5_000 && lost.length === 0,
      `${ms} ms; ${lost.join(", ") || "no drop"}`,
    );
  };
  await sleepAndReturn(20, false);
  await sleepAndReturn(60, false);
  await sleepAndReturn(60, true);

  await online();
  const operationId = crypto.randomUUID();
  const text = `sent once ${operationId}`;
  const cut = send(operationId, text);
  await page.evaluate(() => window.phone.setActive(false));
  await cut.catch(() => null);
  await page.evaluate(() => window.phone.setActive(true));
  await online();
  const again = await send(operationId, text);
  await send(operationId, text);
  const notes = JSON.stringify(
    await call(`async () => window.codebot.agent.readChannel({ channelId: "notes" }, "local")`),
  );
  checks.add(
    "a message that is sent again after a drop is in the chat once",
    again.ok && notes.split(text).length === 2,
    `${again.status}, ${notes.split(text).length - 1} copies`,
  );

  if (background) {
    await call(`async () => window.codebot.setAppBehaviorPreference({ backgroundEngine: true })`);
    await staysUp("closing the window with Command+Q keeps the phone connected", async () => {
      await call(`async () => window.__TAURI__.core.invoke("shell_test_menu", { id: "app-quit" })`);
      await sleep(20_000);
      const sent = await send(crypto.randomUUID(), "sent while the window is closed");
      return `send ${sent.status}`;
    });
    const waitingCopy = app.again(["--codebot-background"]);
    closers.push(() => {
      if (waitingCopy.pid) process.kill(-waitingCopy.pid, "SIGTERM");
    });
    await sleep(5_000);
    const killed = Date.now();
    if (app.child.pid) process.kill(app.child.pid, "SIGKILL");
    await sleep(2_000);
    await page.evaluate(() => window.phone.networkMoved());
    await until(
      "the waiting copy serves the phone",
      async () => {
        const connected = await connect();
        return connected.ok ? ask("GET", "/v1/channels") : connected;
      },
      (answer) => answer.status === 200,
      120_000,
    );
    checks.add(
      "the phone reaches the computer again after the app was killed",
      true,
      `${Math.round((Date.now() - killed) / 1000)} s`,
    );
  }

  if (soakMinutes > 0) {
    await online();
    const before = (await states()).length;
    const end = Date.now() + soakMinutes * 60_000;
    let asked = 0;
    let failed = 0;
    const half = Date.now() + (soakMinutes * 60_000) / 2;
    while (Date.now() < end) {
      const busy = Date.now() > half;
      await sleep(busy ? 2_000 : 60_000);
      if (!busy) continue;
      const answer = await (asked % 5 === 0 ? send(crypto.randomUUID(), `traffic ${asked}`) : ask("GET", "/v1/agents"));
      asked += 1;
      if (answer.status !== 200) failed += 1;
    }
    const last = await ask("GET", "/v1/channels");
    const lost = (await states()).slice(before).filter((state) => !state.startsWith("online"));
    checks.add(
      `${soakMinutes} minutes, half idle and half with traffic, without a drop`,
      lost.length === 0 && failed === 0 && last.status === 200,
      `${asked} requests, ${failed} failed; ${lost.join(", ") || "no drop"}`,
    );
  }
  say((await page.evaluate(() => window.phone.steps)).slice(-400).join("\n"));
}

let passed = false;
try {
  await main();
  passed = await checks.writeReport(OUT);
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  for (const close of closers.reverse()) await Promise.resolve(close()).catch(() => undefined);
}
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);
