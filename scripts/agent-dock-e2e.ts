import { type ChildProcess, spawn } from "node:child_process";
import { generateKeyPairSync } from "node:crypto";
import { closeSync, copyFileSync, existsSync, mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { makeFolders, writeCodexLauncher, writeProviderFakes } from "../e2e/harness/environment";
import { REPO } from "../e2e/harness/paths";
import { SHELL_BINARY } from "../e2e/harness/shell";
import { StepServer } from "../e2e/harness/step-server";
import { api, freePort, startAccountService } from "./account-e2e-support";

const OUTPUT = join(REPO, ".codebot-build", "agent-dock-e2e");
const PASSWORD = "dock-password-1";
const EMAIL = "owner@example.com";
const NAMES = ["Ada", "Bo", "Cy", "Dee", "Eve"];

interface Check {
  name: string;
  ok: boolean;
  detail: string;
}

interface App {
  child: ChildProcess;
  main: StepServer;
  dock: StepServer;
}

interface DockLook {
  seats: string[];
  panel: string;
  notice: string;
  rows: { own: boolean; text: string }[];
}

const checks: Check[] = [];
const say = (text: string) => process.stdout.write(`${text}\n`);
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const check = (name: string, ok: boolean, detail: unknown = "") => {
  const text = typeof detail === "string" ? detail : JSON.stringify(detail);
  checks.push({ name, ok, detail: text.slice(0, 900) });
  say(`${ok ? "PASS" : "FAIL"} ${name}${ok ? "" : `: ${text.slice(0, 500)}`}`);
};

rmSync(OUTPUT, { recursive: true, force: true });
mkdirSync(OUTPUT, { recursive: true });
const root = await mkdtemp(join(tmpdir(), "agent-dock-"));
const folders = await makeFolders(root);
const userData = join(root, "user-data");
const reports = join(root, "reports");
mkdirSync(join(userData, "provider-runtimes"), { recursive: true });
mkdirSync(reports, { recursive: true });
writeFileSync(join(userData, "provider-runtimes", ".downloads"), "e2e: no runtime downloads\n");
writeFileSync(
  join(userData, "codebot-setup-v2.json"),
  JSON.stringify({ version: 2, preferredProvider: "claude", completedAt: new Date().toISOString() }),
);
const codex = await writeCodexLauncher(folders);
const claudeLog = join(root, "claude.jsonl");
const providers = await writeProviderFakes(folders, { claude: claudeLog, acp: join(root, "acp.jsonl") });
const signalPort = await freePort();
const service = await startAccountService({
  port: await freePort(),
  provider: null,
  clientId: "",
  clientSecret: "",
  dataDir: join(root, "account"),
  environment: {
    ACCOUNT_SIGN_UP: "true",
    REMOTE_SIGNAL_URL: `ws://127.0.0.1:${signalPort}/v1/signal`,
    REMOTE_AUTH_WEBHOOK_URL: `http://127.0.0.1:${signalPort}/internal/auth-events`,
    REMOTE_AUTH_WEBHOOK_SECRET: "x".repeat(64),
  },
});

const pageScript = (steps: StepServer) =>
  readFileSync(join(REPO, "e2e", "fixtures", "shell-steps.js"), "utf8")
    .replace("__E2E_STEP_ORIGIN__", steps.origin)
    .replace("__E2E_STEP_TOKEN__", steps.token);

async function start(hiddenMain: boolean): Promise<App> {
  const main = await StepServer.start();
  const dock = await StepServer.start();
  const script = join(root, "page.js");
  writeFileSync(script, pageScript(main));
  const fd = openSync(join(OUTPUT, "shell.log"), "a");
  const child = spawn(SHELL_BINARY, [], {
    cwd: folders.workspace,
    stdio: ["ignore", fd, fd],
    env: {
      PATH: `${folders.bin}:/usr/bin:/bin:/usr/sbin:/sbin`,
      HOME: folders.home,
      TMPDIR: process.env.TMPDIR,
      USER: process.env.USER,
      LOGNAME: process.env.LOGNAME,
      LANG: "en_US.UTF-8",
      CODEBOT_SHELL_TEST: "1",
      CODEBOT_SHELL_TEST_RENDER: "1",
      ...(hiddenMain ? { CODEBOT_SHELL_TEST_HIDDEN_MAIN: "1" } : {}),
      CODEBOT_SHELL_LOG: "info",
      CODEBOT_AUTH_API_URL: service.origin.replace("127.0.0.1", "localhost"),
      CODEBOT_RUST_TEAM_WEBRTC: "1",
      CODEBOT_SAFE_STORAGE_TEST_PASSWORD: "e2e-dock",
      SPIKE_MODE: "app",
      SPIKE_EVAL_FILE: script,
      SPIKE_REPORT_DIR: reports,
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
  say(`app ${child.pid}`);
  const app = { child, main, dock };
  if (!(await main.waitForHello(90_000))) {
    await stop(app);
    throw new Error("The main page did not start.");
  }
  return app;
}

async function stop(app: App): Promise<void> {
  app.child.kill("SIGTERM");
  for (let wait = 0; wait < 60 && app.child.exitCode === null && app.child.signalCode === null; wait += 1)
    await sleep(250);
  if (app.child.exitCode === null && app.child.signalCode === null) app.child.kill("SIGKILL");
  await app.main.stop();
  await app.dock.stop();
}

const onMain = <R>(app: App, source: string, arg: unknown = null, ms = 30_000) => app.main.run<R>(source, arg, ms);
const onDock = <R>(app: App, source: string, arg: unknown = null, ms = 30_000) => app.dock.run<R>(source, arg, ms);

async function joinDock(app: App): Promise<void> {
  for (let attempt = 0; attempt < 20; attempt += 1) {
    const joined = await onMain<boolean>(
      app,
      `async (script) => window.__TAURI__.core.invoke("ipc_invoke", { channel: "shell:overlays-test-eval", args: [{ label: "dock-1", script }] }).then(() => true, () => false)`,
      pageScript(app.dock),
    );
    if (joined && (await app.dock.waitForHello(3_000))) return;
    await sleep(1_000);
  }
  throw new Error("The dock page did not start.");
}

const look = (app: App) =>
  onDock<DockLook>(
    app,
    `() => ({
      seats: [...document.querySelectorAll('.agent-dock-seat-list [aria-label^="Chat with "]')].map((item) => item.getAttribute("aria-label").slice(10)),
      panel: document.querySelector(".agent-dock-panel[data-open]")?.innerText ?? "",
      notice: document.querySelector(".agent-dock-notice")?.innerText ?? "",
      rows: [...document.querySelectorAll(".agent-dock-panel[data-open] .agent-dock-bubble")].map((item) => ({ own: item.matches('[data-align="end"]') || item.hasAttribute("data-pending"), text: item.innerText })),
    })`,
  );

async function until(app: App, ms: number, done: (value: DockLook) => boolean): Promise<DockLook> {
  const end = Date.now() + ms;
  let value = await look(app);
  while (!done(value) && Date.now() < end) {
    await sleep(200);
    value = await look(app);
  }
  return value;
}

const PRESS = `async (element) => {
  for (const type of ["pointerdown", "mousedown", "pointerup", "mouseup", "click"])
    element.dispatchEvent(new (type.startsWith("pointer") ? PointerEvent : MouseEvent)(type, { bubbles: true, cancelable: true, button: 0, pointerType: "mouse" }));
}`;

const toggleChat = (app: App, name: string) =>
  onDock(
    app,
    `(name) => { document.querySelector('.agent-dock-seat-list [aria-label="Chat with ' + name + '"]').click(); return true; }`,
    name,
  );

const type = (app: App, text: string) =>
  onDock(
    app,
    `async (text) => {
      const field = document.querySelector('.agent-dock-panel[data-open] [contenteditable="true"]');
      field.focus();
      document.execCommand("insertText", false, text);
      await new Promise((done) => setTimeout(done, 200));
      field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", code: "Enter", bubbles: true, cancelable: true }));
      return true;
    }`,
    text,
  );

const openAddMenu = (app: App) =>
  onDock<string[]>(
    app,
    `async () => {
      await (${PRESS})(document.querySelector(".agent-dock-add"));
      await new Promise((done) => setTimeout(done, 900));
      return [...document.querySelectorAll('[role="menuitem"]')].map((item) => item.innerText);
    }`,
  );

const pickInMenu = (app: App, name: string) =>
  onDock(
    app,
    `async (name) => {
      const item = [...document.querySelectorAll('[role="menuitem"]')].find((entry) => entry.innerText.trim() === name);
      if (!item) return false;
      await (${PRESS})(item);
      return true;
    }`,
    name,
  );

async function snapshot(app: App, name: string): Promise<void> {
  await sleep(1_200);
  const saved = await onDock<{ file: string }>(
    app,
    `(name) => window.__TAURI__.core.invoke("shell_test_snapshot", { name })`,
    name,
  ).catch((error: Error) => {
    say(`no snapshot ${name}: ${error.message}`);
    return null;
  });
  if (saved && existsSync(saved.file)) copyFileSync(saved.file, join(OUTPUT, `${name}.png`));
}

const appearance = async (app: App, value: "light" | "dark") => {
  await onMain(
    app,
    `async (appearance) => { await window.codebot.setAppAppearancePreference({ appearance }); return true; }`,
    value,
  );
  await sleep(700);
};

const blockMain = async (app: App, ms: number) => {
  await onMain(
    app,
    `(ms) => { setTimeout(() => { const end = Date.now() + ms; while (Date.now() < end); }, 50); return true; }`,
    ms,
  );
  await sleep(400);
};

const received = (text: string) => existsSync(claudeLog) && readFileSync(claudeLog, "utf8").includes(text);
const has = (text: string) => (value: DockLook) => value.panel.includes(text);

async function createAgents(app: App): Promise<string[]> {
  const ids = await onMain<string[]>(
    app,
    `async (names) => {
      const ids = [];
      for (const name of names)
        ids.push((await window.codebot.agent.createAgent({ name, description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello from " + name }, "local")).id);
      return ids;
    }`,
    NAMES,
    60_000,
  );
  await sleep(5_000);
  return ids;
}

async function withTheMainPage(app: App): Promise<void> {
  await toggleChat(app, "Eve");
  let value = await until(app, 8_000, has("from Eve"));
  check("the panel shows the history", has("from Eve")(value), value);
  await snapshot(app, "history-dark");
  await type(app, "[claude slow] one two three");
  value = await until(app, 2_000, has("one two three"));
  check("the sent message shows at once", has("one two three")(value), value);
  await snapshot(app, "answering-dark");
  value = await until(app, 15_000, has("one two three [done"));
  check("the answer shows in the same chat", has("one two three [done")(value), value);
  const inMain = await onMain<string>(
    app,
    `async (name) => { const agent = (await window.codebot.agent.listAgents("local")).find((item) => item.name === name); return JSON.stringify((await window.codebot.agent.readConversationPage({ agentId: agent.id }, "local")).messages.map((item) => item.text)); }`,
    "Eve",
  );
  check("the message is in the main chat of the agent", inMain.includes("one two three"), inMain);
  await toggleChat(app, "Eve");
  await sleep(600);
}

async function withABusyMainPage(app: App): Promise<void> {
  await blockMain(app, 45_000);
  await toggleChat(app, "Dee");
  let value = await until(app, 8_000, has("from Dee"));
  check("busy main page: the panel shows the history", has("from Dee")(value), value);
  await type(app, "four five six");
  value = await until(app, 12_000, has("four five six [done"));
  check("busy main page: the agent got the message", received("four five six"));
  check("busy main page: the answer shows", has("four five six [done")(value), value);
  check(
    "busy main page: the message shows once",
    value.rows.filter((row) => row.text.trim() === "four five six").length === 1,
    value.rows,
  );
  await toggleChat(app, "Dee");
  await sleep(600);
  const menu = await openAddMenu(app);
  check("the plus menu lists the other agents", menu.includes("Bo") && menu.includes("Ada"), menu);
  await pickInMenu(app, "Bo");
  value = await until(app, 3_000, (shown) => shown.seats.includes("Bo"));
  check("busy main page: plus adds the agent", value.seats.includes("Bo"), value.seats);
  await sleep(1_500);
  await snapshot(app, "added-dark");
}

async function afterARestart(app: App): Promise<void> {
  const value = await until(app, 8_000, (shown) => shown.seats.includes("Bo"));
  check("after a restart the added agent is on the dock", value.seats.join() === "Eve,Dee,Cy,Bo", value.seats);
}

async function savedByTheMainPage(app: App): Promise<void> {
  await sleep(4_000);
  const saved = await onMain<string | null>(
    app,
    `() => localStorage.getItem("codebot:agent-dock:local")`,
    null,
    60_000,
  );
  check("the main page saves the added agents", saved?.split(",").length === 5, saved);
}

async function withAHiddenMainWindow(app: App): Promise<void> {
  await sleep(20_000);
  await toggleChat(app, "Bo");
  let value = await until(app, 8_000, has("from Bo"));
  check("hidden main window: the panel shows the history", has("from Bo")(value), value);
  await type(app, "seven eight nine");
  value = await until(app, 12_000, has("seven eight nine [done"));
  check("hidden main window: the answer shows", has("seven eight nine [done")(value), value);
  await toggleChat(app, "Bo");
  await sleep(600);
  await openAddMenu(app);
  await pickInMenu(app, "Ada");
  value = await until(app, 3_000, (shown) => shown.seats.includes("Ada"));
  check("hidden main window: plus adds the agent", value.seats.includes("Ada"), value.seats);
}

async function aFailedAdd(app: App): Promise<void> {
  await onDock(
    app,
    `() => {
      const dock = window.codebot.agentDock;
      const perform = dock.performAction;
      window.codebot.agentDock = { ...dock, performAction: (action) => perform(action.type === "add" ? { ...action, seat: { kind: "agent", id: "gone" } } : action) };
      return true;
    }`,
  );
  await openAddMenu(app);
  await pickInMenu(app, "Mini Ada");
  const value = await until(app, 3_000, (shown) => shown.notice.length > 0);
  check("a failed add shows a short message", value.notice.includes("not available"), value);
  check("a failed add keeps the other seats", value.seats.includes("Mini Bo"), value.seats);
  await snapshot(app, "failed-add-light");
}

async function selectUnreachableServer(app: App): Promise<void> {
  const signed = await api(service.origin, "/v1/auth/password/sign-up", {
    body: { email: EMAIL, password: PASSWORD, name: "Ada Owner" },
  });
  const token = /"(?:accessToken|token|sessionToken)":"([^"]+)"/u.exec(JSON.stringify(signed.body))?.[1] ?? "";
  const hostId = crypto.randomUUID();
  const registered = await api(service.origin, "/v2/remote/hosts/register", {
    token,
    body: {
      hostId,
      name: "Studio Mac",
      ownerMembershipId: crypto.randomUUID(),
      devicePublicKey: generateKeyPairSync("ed25519").publicKey.export({ type: "spki", format: "pem" }),
    },
  });
  if (registered.status !== 201) throw new Error(`The host was not registered: ${registered.status}`);
  await onMain(
    app,
    `async (input) => { await window.codebot.auth.passwordSignIn({ ...input, createAccount: false }); return true; }`,
    { email: EMAIL, password: PASSWORD },
    60_000,
  );
  for (let wait = 0; wait < 40; wait += 1) {
    const servers = await onMain<string>(app, `async () => JSON.stringify(await window.codebot.servers.list())`);
    if (servers.includes(hostId)) break;
    await sleep(1_000);
  }
  await onMain(
    app,
    `async (id) => {
      const account = (await window.codebot.auth.getState()).user.id;
      const agents = (await window.codebot.agent.listAgents("local")).map((agent, index) => ({ ...agent, id: "mini-" + index, name: "Mini " + agent.name, preview: "" }));
      localStorage.setItem("codebot:remote-frame:v1:" + encodeURIComponent(account) + ":" + encodeURIComponent(id), JSON.stringify({ savedAt: Date.now(), agents, models: [], sidebarLayout: null, hiddenAgents: [], channels: [], selectedAgentId: null, recentAgentIds: [], unreadCounts: {} }));
      await window.codebot.servers.select(id);
      return true;
    }`,
    hostId,
    60_000,
  );
}

async function withAnUnreachableServer(app: App): Promise<void> {
  await selectUnreachableServer(app);
  await until(app, 20_000, (shown) => shown.seats.includes("Mini Eve"));
  await onMain(
    app,
    `() => { setTimeout(() => { const url = new URL(location.href); url.searchParams.set("restarted", "1"); location.href = url.href; }, 100); return true; }`,
  );
  await sleep(8_000);
  await appearance(app, "light");
  await toggleChat(app, "Mini Eve");
  let value = await until(app, 5_000, has("Studio Mac is not connected"));
  check("unreachable server: the panel says why", has("Studio Mac is not connected")(value), value);
  check("unreachable server: the panel does not claim an empty chat", !value.panel.includes("No messages yet"), value);
  await snapshot(app, "unreachable-light");
  await type(app, "ten eleven");
  value = await until(
    app,
    25_000,
    (shown) => /cannot reach|did not answer|not connected/u.test(shown.panel) && shown.rows.length === 0,
  );
  check(
    "unreachable server: a message that did not go comes back",
    value.rows.length === 0 && has("ten eleven")(value),
    value,
  );
  await toggleChat(app, "Mini Eve");
  await sleep(600);
  await openAddMenu(app);
  await pickInMenu(app, "Mini Bo");
  value = await until(app, 3_000, (shown) => shown.seats.includes("Mini Bo"));
  check("unreachable server: plus adds the agent", value.seats.includes("Mini Bo"), value.seats);
  await sleep(3_000);
  value = await look(app);
  check("unreachable server: the agent stays on the dock", value.seats.includes("Mini Bo"), value.seats);
}

async function aPastedPicture(app: App): Promise<void> {
  const sent = await onDock<string>(
    app,
    `async () => {
      const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
      const bytes = Uint8Array.from(atob(png), (part) => part.charCodeAt(0));
      const [file] = await window.codebot.agent.importAttachmentData([{ name: "dot.png", mimeType: "image/png", bytes }], "local");
      const shown = await window.codebot.agentDock.getPresentation();
      const id = shown.seats.find((seat) => seat.agent?.name === "Eve").agent.id;
      return window.codebot.agentDock.performAction({ type: "send", serverId: "local", seat: { kind: "agent", id }, text: "a picture", attachmentDraftIds: [file.id], clientMessageId: crypto.randomUUID() }).then(() => "sent", (error) => String(error));
    }`,
  );
  check("a pasted picture goes to the agent", sent === "sent", sent);
}

async function theWholeHistory(app: App): Promise<void> {
  await toggleChat(app, "Eve");
  const value = await until(app, 8_000, (shown) => shown.rows.length >= 3);
  check(
    "after a restart the panel shows the whole history",
    has("from Eve")(value) && has("one two three [done")(value) && value.rows.some((row) => row.own),
    value.rows,
  );
  await snapshot(app, "history-light");
  await toggleChat(app, "Eve");
  await sleep(600);
}

async function section(name: string, app: App, run: (app: App) => Promise<void>): Promise<void> {
  try {
    await run(app);
  } catch (error) {
    check(`${name} ran to its end`, false, error instanceof Error ? error.message : String(error));
  }
}

let failure: string | null = null;
let app: App | null = null;
try {
  app = await start(false);
  await createAgents(app);
  await appearance(app, "dark");
  await joinDock(app);
  await section("with the main page", app, withTheMainPage);
  await section("with a busy main page", app, withABusyMainPage);
  await stop(app);
  app = null;
  app = await start(true);
  await joinDock(app);
  await section("after a restart", app, afterARestart);
  await section("with a hidden main window", app, withAHiddenMainWindow);
  await stop(app);
  app = null;
  app = await start(false);
  await joinDock(app);
  await section("saved by the main page", app, savedByTheMainPage);
  await appearance(app, "light");
  await section("the whole history", app, theWholeHistory);
  await section("a pasted picture", app, aPastedPicture);
  await section("an unreachable server", app, withAnUnreachableServer);
  await section("a failed add", app, aFailedAdd);
} catch (error) {
  failure = error instanceof Error ? (error.stack ?? error.message) : String(error);
  say(failure);
} finally {
  if (app) await stop(app);
  await service.stop();
  rmSync(root, { recursive: true, force: true });
}

const stopped = readFileSync(join(OUTPUT, "shell.log"), "utf8")
  .split("\n")
  .filter((line) => line.includes("The page rule stopped"));
check("the page rule stops nothing in the overlay windows", stopped.length === 0, stopped);
const failed = checks.filter((item) => !item.ok).length;
writeFileSync(join(OUTPUT, "report.json"), `${JSON.stringify({ shell: SHELL_BINARY, checks, failure }, null, 2)}\n`);
say(`${checks.length - failed} of ${checks.length} checks passed. Report: ${OUTPUT}`);
process.exit(failed > 0 || failure ? 1 : 0);
