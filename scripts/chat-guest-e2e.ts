import { type ChildProcess, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { closeSync, existsSync, mkdirSync, openSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ChannelGuests, ChannelSummary } from "@codebot/contracts/ipc";
import type { RemoteTeamCommandResult } from "@codebot/team-client/remote-peer";
import { build } from "esbuild";
import { chromium, type Page } from "playwright-core";
import { makeFolders, writeCodexLauncher, writeProviderFakes } from "../e2e/harness/environment";
import { REPO } from "../e2e/harness/paths";
import { SHELL_BINARY } from "../e2e/harness/shell";
import { StepServer } from "../e2e/harness/step-server";
import { api, Checks, freePort, startAccountService, textField } from "./account-e2e-support";
import { type SignalProcess, startSignal, stopSignal } from "./signal-e2e-support";

const SHELL = process.env.CODEBOT_E2E_SHELL_BIN ?? SHELL_BINARY;
const PASSWORD = "chat-guest-password-1";
const SECRET = "SECRET-OF-THE-OWNER";
const checks = new Checks();
const say = (text: string) => process.stdout.write(`${text}\n`);
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const refused = (error: unknown): RemoteTeamCommandResult => ({ commandId: "", ok: false, error: String(error) });
const secret = () => randomBytes(48).toString("hex");

async function until<T>(label: string, read: () => Promise<T>, ok: (value: T) => boolean, ms = 90_000): Promise<T> {
  const end = Date.now() + ms;
  let last = "";
  let shown = "";
  while (Date.now() < end) {
    try {
      const value = await read();
      if (ok(value)) return value;
      last = JSON.stringify(value).slice(0, 500);
    } catch (error) {
      last = error instanceof Error ? error.message : String(error);
    }
    if (last.replace(/"commandId":"[^"]*"/u, "") !== shown) say(`  ${label}: ${last.slice(0, 300)}`);
    shown = last.replace(/"commandId":"[^"]*"/u, "");
    await sleep(500);
  }
  throw new Error(`timeout: ${label}; last: ${last}`);
}

async function startOwner(root: string, account: string) {
  const folders = await makeFolders(root);
  const userData = join(root, "user-data");
  mkdirSync(join(userData, "provider-runtimes"), { recursive: true });
  writeFileSync(join(userData, "provider-runtimes", ".downloads"), "e2e: no runtime downloads\n");
  const setup = { version: 2, preferredProvider: "claude", completedAt: new Date().toISOString() };
  writeFileSync(join(userData, "codebot-setup-v2.json"), `${JSON.stringify(setup)}\n`);
  const steps = await StepServer.start();
  const script = join(root, "page.js");
  writeFileSync(
    script,
    readFileSync(join(REPO, "e2e", "fixtures", "shell-steps.js"), "utf8")
      .replace("__E2E_STEP_ORIGIN__", steps.origin)
      .replace("__E2E_STEP_TOKEN__", steps.token),
  );
  const codex = await writeCodexLauncher(folders);
  const providers = await writeProviderFakes(folders, {
    claude: join(root, "claude.jsonl"),
    acp: join(root, "acp.jsonl"),
  });
  const log = join(root, "shell.log");
  const fd = openSync(log, "w");
  const child = spawn(SHELL, [], {
    cwd: folders.workspace,
    stdio: ["ignore", fd, fd],
    detached: true,
    env: {
      PATH: `${folders.bin}:/usr/bin:/bin:/usr/sbin:/sbin`,
      HOME: folders.home,
      TMPDIR: process.env.TMPDIR,
      USER: process.env.USER,
      LOGNAME: process.env.LOGNAME,
      LANG: "en_US.UTF-8",
      CODEBOT_SHELL_TEST: "1",
      CODEBOT_RUST_TEAM_WEBRTC: "1",
      CODEBOT_SHELL_TEST_DROP_WEB_DATA: "1",
      CODEBOT_SHELL_TEST_RENDER: "1",
      CODEBOT_SHELL_LOG: "info",
      CODEBOT_SAFE_STORAGE_TEST_PASSWORD: "e2e-owner-store",
      CODEBOT_AUTH_API_URL: account,
      SPIKE_MODE: "app",
      SPIKE_EVAL_FILE: script,
      SPIKE_REPORT_DIR: join(root, "reports"),
      CODEBOT_TAURI_FOLDERS: folders.workspace,
      CODEBOT_USER_DATA: userData,
      CODEBOT_CODEX_PATH: codex,
      CODEX_HOME: folders.codexHome,
      CODEBOT_CLAUDE_PATH: providers.claude,
      CLAUDE_SECURESTORAGE_CONFIG_DIR: join(folders.home, ".claude"),
      CODEBOT_KIMI_PATH: providers.kimi,
      CODEBOT_CHROME_DOWNLOAD: "0",
      CODEBOT_BROWSER_SYSTEM: "0",
      RUST_BACKTRACE: "1",
    },
  });
  closeSync(fd);
  say(`owner app: pid ${child.pid}, log ${log}`);
  return { child, steps, log };
}

async function guestPage(page: Page, origin: string, token: string, pageUrl: string): Promise<void> {
  await page.exposeFunction("guestBootstrap", async (hostId: string, key: string, existing: string | null) => {
    let sessionId = existing;
    if (!sessionId) {
      const started = await api(origin, "/v2/remote/sessions", { token, body: { hostId } });
      sessionId = textField(started.body, "sessionId");
      if (!sessionId) throw new Error(`no session: ${started.status} ${JSON.stringify(started.body)}`);
    }
    const path = `/v2/remote/sessions/${encodeURIComponent(sessionId)}/ticket`;
    const ticket = await api(origin, path, { token, body: { clientPublicKey: key } });
    const signalUrl = textField(ticket.body, "signalUrl");
    if (!signalUrl) throw new Error(`no ticket: ${ticket.status} ${JSON.stringify(ticket.body)}`);
    return JSON.stringify({ sessionId, signalUrl, ticket: textField(ticket.body, "ticket") });
  });
  await page.goto(pageUrl);
  await page.waitForFunction(() => Boolean(window.guest));
}

const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "chat-guest-"));
say(`run folder ${runDir}`);
const closers: Array<() => Promise<unknown> | unknown> = [];
const running: { owner?: ChildProcess; signal?: SignalProcess } = {};

async function main(): Promise<boolean> {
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

  const bundle = await build({
    entryPoints: [join(REPO, "scripts", "chat-guest-e2e", "guest-page.ts")],
    bundle: true,
    write: false,
    format: "iife",
    platform: "browser",
    target: "es2022",
  });
  const script = bundle.outputFiles[0]?.text ?? "";
  const web = createServer((request, response) => {
    const code = request.url === "/page.js";
    response.setHeader("Content-Type", code ? "text/javascript" : "text/html");
    response.end(code ? script : '<!doctype html><meta charset="utf-8"><script src="/page.js"></script>');
  });
  const webPort = await freePort();
  await new Promise<void>((resolve) => web.listen(webPort, "127.0.0.1", resolve));
  closers.push(() => web.close());

  const app = await startOwner(join(runDir, "owner"), service.origin.replace("127.0.0.1", "localhost"));
  running.owner = app.child;
  closers.push(() => app.steps.stop());
  if (!(await app.steps.waitForHello(120_000))) throw new Error(`The page did not start. See ${app.log}.`);
  const call = <R>(source: string, arg?: unknown) => app.steps.run<R>(source, arg ?? null, 60_000);
  await call(
    `async ({ email, password }) => window.codebot.auth.passwordSignIn({ email, password, name: "Ada Owner", createAccount: true })`,
    { email: "owner@example.com", password: PASSWORD },
  );
  const save = (channelId: string, name: string, people: boolean) =>
    call(
      `async ({ channelId, name, people }) => window.codebot.agent.channelCommand({ type: "save", operationId: "save-" + channelId, channelId, draft: { name, title: "", instructions: "", members: [], leadAgentId: null, ...(people ? { people: [], talk: "people" } : {}) } }, "local")`,
      { channelId, name, people },
    );
  const write = (channelId: string, text: string) =>
    call(
      `async ({ channelId, text }) => { await window.codebot.agent.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId, text, recipientAgentId: null, replyToMessageId: null, attachmentDraftIds: [] }, "local"); return true; }`,
      { channelId, text },
    );
  const guests = (input: object) =>
    call<ChannelGuests>(`async (input) => window.codebot.agent.channelGuests(input, "local")`, input);
  await until(
    "the owner is signed in",
    () => call<{ status: string }>(`async () => window.codebot.auth.getState()`),
    (state) => state.status === "signed_in",
  );
  await save("trip", "Weekend trip", true);
  await save("money", "Money", true);
  await write("money", SECRET);
  await write("trip", "before the guest");

  const published = await call<{ phase: string }>(`async () => window.codebot.host.getStatus()`);
  const made = await until(
    "the invitation",
    () => guests({ channelId: "trip", action: "invite", email: "ann@example.com", showEarlier: false }),
    (value) => value.invites.length === 1,
  );
  const link = new URL(made.invites[0]?.inviteUrl ?? "");
  checks.add("the owner gets a link for one chat", link.searchParams.has("invite"), `server phase ${published.phase}`);

  const signUp = async (email: string, name: string) => {
    const answer = await api(service.origin, "/v1/auth/password/sign-up", {
      body: { email, password: PASSWORD, name },
    });
    const token = /"(?:accessToken|token|sessionToken)":"([^"]+)"/u.exec(JSON.stringify(answer.body))?.[1] ?? "";
    if (!token) throw new Error(`sign-up: ${answer.status} ${Object.keys(answer.body ?? {}).join(",")}`);
    return token;
  };
  const annToken = await signUp("ann@example.com", "Ann Guest");
  const bobToken = await signUp("bob@example.com", "Bob Outsider");
  const inviteToken = link.searchParams.get("invite") ?? "";
  const stolen = await api(service.origin, "/v2/remote/invites/accept", {
    token: bobToken,
    body: { token: inviteToken },
  });
  checks.add("another account cannot use the link", stolen.status >= 400, `${stolen.status}`);
  const joined = await api(service.origin, "/v2/remote/invites/accept", {
    token: annToken,
    body: { token: inviteToken },
  });
  const doorId = textField(joined.body, "hostId");
  checks.add(
    "the guest joins the address of the chat",
    joined.status === 200 && doorId !== "",
    JSON.stringify(joined.body),
  );
  const hosts = await api(service.origin, "/v2/remote/hosts", { token: annToken });
  const listed = JSON.stringify(hosts.body);
  checks.add(
    "the guest's account lists one address, named after the chat",
    listed.includes("Chat: Weekend trip") && (listed.match(/"hostId"/gu) ?? []).length === 1,
    listed.slice(0, 600),
  );
  const key = (/"devicePublicKey":"([^"]+)"/u.exec(listed)?.[1] ?? "").replaceAll("\\n", "\n");

  const browser = await chromium.launch({ channel: "chrome", headless: true });
  closers.push(() => browser.close());
  const page = await browser.newPage();
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await guestPage(page, service.origin, annToken, `http://127.0.0.1:${webPort}/`);
  const connected = await page.evaluate(
    ([id, hostKey]) => window.guest.connect(id ?? "", hostKey ?? ""),
    [doorId, key],
  );
  await until(
    "the guest is online",
    () => page.evaluate(() => window.guest.states),
    (states) => states.at(-1) === "online",
    60_000,
  );
  checks.add("the guest connects over WebRTC to the real app", true, JSON.stringify(connected));
  const ask = (method: string, path: string, body: unknown = null): Promise<RemoteTeamCommandResult> =>
    page.evaluate(([m, p, b]) => window.guest.request(String(m), String(p), JSON.parse(String(b))), [
      method,
      path,
      JSON.stringify(body),
    ] as const);

  const early = await ask("POST", "/v1/channels/guest-view", {});
  checks.add("an app that names no guest support gets nothing", early.reference?.includes("426") ?? false);
  const compatibility = await ask("GET", "/v1/compatibility");
  const answerText = JSON.stringify(compatibility.body);
  say(`compatibility ${answerText.slice(0, 900)}`);
  checks.add(
    "the address names only the abilities of a guest",
    compatibility.status === 200 && !answerText.includes("project") && !answerText.includes("browser"),
    answerText.slice(0, 500),
  );

  const view = await until(
    "the guest is in the chat",
    () => ask("POST", "/v1/channels/guest-view", {}),
    (answer) => answer.status === 200,
  );
  checks.add(
    "the guest view names the chat and the host",
    JSON.stringify(view.body).includes("Weekend trip") && JSON.stringify(view.body).includes("Ada Owner"),
    JSON.stringify(view.body),
  );
  const list = await ask("GET", "/v1/channels");
  const listText = JSON.stringify(list.body);
  checks.add(
    "the guest lists one chat",
    listText.includes("trip") && !listText.includes("money") && !listText.includes("Money"),
    listText.slice(0, 400),
  );
  const send = (text: string) =>
    ask("POST", "/v1/channels/commands", {
      type: "send",
      operationId: crypto.randomUUID(),
      channelId: "trip",
      text,
      recipientAgentId: null,
      replyToMessageId: null,
      attachmentDraftIds: [],
    });
  checks.add("the guest writes", (await send("hello from the guest")).status === 200);
  const ownerPage = await call<string>(
    `async () => JSON.stringify(await window.codebot.agent.readChannel({ channelId: "trip" }, "local"))`,
  );
  checks.add("the owner reads it", ownerPage.includes("hello from the guest"));
  await write("trip", "hello from the owner");
  await until(
    "a live event",
    () => page.evaluate(() => window.guest.events.map((event) => event.type)),
    (types) => types.includes("channels-changed"),
  );
  const read = await ask("POST", "/v1/channels/read", { channelId: "trip" });
  const readText = JSON.stringify(read.body);
  checks.add(
    "the guest reads from the join only",
    readText.includes("hello from the owner") && !readText.includes("before the guest"),
    readText.slice(0, 200),
  );

  const closed: string[] = [];
  const open: string[] = [];
  const decisions = JSON.parse(readFileSync(join(REPO, "crates/host/tests/fixtures/guest-decisions.json"), "utf8"));
  for (const [path, word] of Object.entries(decisions.routes)) {
    if (word !== "closed") continue;
    const target = path.replaceAll(":p", "x");
    const answer = await ask("GET", target).catch(refused);
    if (answer.ok && (answer.status ?? 500) < 400) open.push(`${target} ${answer.status}`);
    else closed.push(target);
    if (JSON.stringify(answer).includes(SECRET)) open.push(`${target} leaked`);
  }
  checks.add(
    "each closed route is closed over the real connection",
    open.length === 0 && closed.length > 600,
    `${closed.length} closed; ${open.join(", ")}`,
  );
  const other = await ask("POST", "/v1/channels/read", { channelId: "money" });
  checks.add(
    "a guessed chat is closed",
    !JSON.stringify(other).includes(SECRET) && other.status !== 200,
    JSON.stringify(other).slice(0, 200),
  );
  await write("money", SECRET);
  await sleep(1_000);
  const seen = JSON.stringify(await page.evaluate(() => window.guest.events));
  checks.add("no event of another chat arrives", !seen.includes("money") && !seen.includes(SECRET), seen.slice(0, 300));

  const servers = JSON.stringify(
    await call(
      `async () => { await window.codebot.auth.refreshServers().catch(() => null); return window.codebot.servers.list(); }`,
    ),
  );
  checks.add(
    "the owner's app does not list the address of the chat",
    !servers.includes("Chat: ") && !servers.includes(doorId),
    servers.slice(0, 300),
  );

  const guestId =
    made.guests[0]?.memberId ?? (await guests({ channelId: "trip", action: "list" })).guests[0]?.memberId ?? "";
  const removedAt = Date.now();
  await guests({ channelId: "trip", action: "remove", memberId: guestId });
  const after = await ask("POST", "/v1/channels/read", { channelId: "trip" }).catch(refused);
  checks.add(
    "a removed guest reads nothing at once",
    after.status !== 200,
    `${Date.now() - removedAt} ms ${JSON.stringify(after).slice(0, 200)}`,
  );
  await until(
    "the connection of the removed guest closes",
    () => page.evaluate(() => window.guest.states),
    (states) => !states.at(-1)?.startsWith("online"),
    30_000,
  );
  const again = await api(service.origin, "/v2/remote/sessions", { token: annToken, body: { hostId: doorId } });
  checks.add("the account service starts no new session", again.status >= 400, `${again.status}`);
  await until(
    "the address is gone",
    async () => JSON.stringify((await api(service.origin, "/v2/remote/hosts", { token: annToken })).body),
    (text) => !text.includes(doorId),
    30_000,
  );
  const channels = await call<ChannelSummary[]>(`async () => window.codebot.agent.listChannels("local")`);
  checks.add(
    "the owner's chats are unchanged",
    channels.length >= 2,
    channels.map((channel) => channel.name).join(", "),
  );
  checks.add("the guest's page had no error", errors.length === 0, errors.join("\n"));
  return true;
}

let code = 1;
try {
  await main();
  code = (await checks.writeReport("chat-guest-e2e")) ? 0 : 1;
} catch (error) {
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
