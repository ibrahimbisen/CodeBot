import assert from "node:assert/strict";
import { type ChildProcess, execFileSync, spawn } from "node:child_process";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createServer, type Server } from "node:http";
import { connect, createServer as createTcpServer, type Socket, type Server as TcpServer } from "node:net";
import { homedir, tmpdir } from "node:os";
import { extname, join, resolve } from "node:path";
import { translateFor } from "@codebot/i18n";
import { type Browser, chromium, type Page } from "playwright-core";

/**
 * T-UI and T-RECON of project sharing, against the Rust app.
 *
 * What runs: the real Rust channel groups of the app (`crates/core/examples/ui_e2e_core.rs`, the in-process core of the
 * Tauri shell without the shell) and the real renderer page of the shell (`crates/tauri-shell/web`, `?mode=app`) in a
 * test browser. Three data folders, all new and temporary: the owner computer (own server), the server of the joined
 * case, and the computer of a person who joined that server. No sign-in, no account, no network: the core gets a dead
 * proxy for everything but localhost. The installed CodeBot app and its data folder are never touched.
 *
 * Run: `bun run test:project-sharing-ui` (builds the test core and the page first; `--no-build` skips that,
 * `--only=own` or `--only=joined` runs one case). Screenshots go to `PROJECT_SHARING_UI_SCREENS`.
 * `PROJECT_SHARING_UI_TRACE=1` prints the refused calls of the page.
 */

const REPO = resolve(import.meta.dirname, "..");
const OUT = process.env.PROJECT_SHARING_UI_SCREENS ?? resolve(REPO, ".codebot-build/project-sharing-ui-e2e");
const PAGE_DIST = resolve(REPO, "crates/tauri-shell/web/dist");
const TARGET = process.env.CARGO_TARGET_DIR ?? resolve(REPO, "target");
const CORE_BIN = join(TARGET, "debug/examples/ui_e2e_core");
const WAIT_MS = 30_000;
const CALL_MS = 90_000;
const text = translateFor("en");
const skipBuild = process.argv.includes("--no-build");
const only = process.argv.find((arg) => arg.startsWith("--only="))?.slice("--only=".length);

type Json = ReturnType<typeof JSON.parse>;
type CoreEvent = { event: string; payload: Json };

function portOf(server: { address(): unknown }): number {
  const address = server.address();
  return typeof address === "object" && address !== null && "port" in address && typeof address.port === "number"
    ? address.port
    : 0;
}

function say(line: string): void {
  process.stdout.write(`${line}\n`);
}

const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));

async function until<T>(what: string, read: () => T | Promise<T>, ms = WAIT_MS): Promise<T> {
  const deadline = Date.now() + ms;
  let last: unknown;
  for (;;) {
    try {
      const value = await read();
      if (value) return value;
    } catch (error) {
      last = error;
    }
    if (Date.now() > deadline) throw new Error(`Timed out: ${what}${last ? ` (${String(last)})` : ""}`);
    await sleep(150);
  }
}

/** A launcher of the fake provider that the repository's own tests use: a chat starts and answers without a model. */
function fakeCodex(root: string): string {
  const launcher = join(root, "codex");
  if (!existsSync(launcher)) {
    const node =
      process.env.PROJECT_SHARING_UI_NODE ??
      ["/opt/homebrew/bin/node", "/usr/local/bin/node"].find(existsSync) ??
      "node";
    writeFileSync(launcher, `#!/bin/sh\nexec "${node}" "${join(REPO, "e2e/fixtures/fake-codex.cjs")}" "$@"\n`);
    chmodSync(launcher, 0o755);
  }
  return launcher;
}

class CoreError extends Error {
  constructor(
    message: string,
    readonly code: number,
  ) {
    super(message);
  }
}

class Core {
  readonly events: CoreEvent[] = [];
  readonly dataDir: string;
  readonly #child: ChildProcess;
  readonly #pending = new Map<number, { resolve: (value: Json) => void; reject: (error: Error) => void }>();
  readonly #listeners = new Set<(event: CoreEvent) => void>();
  #next = 1;
  #buffer = "";

  constructor(
    readonly name: string,
    root: string,
  ) {
    this.dataDir = join(root, name);
    mkdirSync(this.dataDir, { recursive: true });
    const dead = "http://127.0.0.1:9";
    const home = join(root, `${name}-home`);
    mkdirSync(home, { recursive: true });
    this.#child = spawn(CORE_BIN, [this.dataDir], {
      stdio: ["pipe", "pipe", "ignore"],
      env: {
        PATH: process.env.PATH ?? "",
        HOME: home,
        CODEBOT_CODEX_PATH: fakeCodex(root),
        CODEX_HOME: join(home, ".codex"),
        HTTP_PROXY: dead,
        HTTPS_PROXY: dead,
        ALL_PROXY: dead,
        http_proxy: dead,
        https_proxy: dead,
        NO_PROXY: "localhost,127.0.0.1",
        no_proxy: "localhost,127.0.0.1",
      },
    });
    this.#child.stdout?.on("data", (chunk: Buffer) => this.#read(chunk.toString()));
  }

  #read(chunk: string): void {
    this.#buffer += chunk;
    for (;;) {
      const end = this.#buffer.indexOf("\n");
      if (end < 0) return;
      const line = this.#buffer.slice(0, end);
      this.#buffer = this.#buffer.slice(end + 1);
      const message = JSON.parse(line);
      if (message.event !== undefined) {
        this.events.push(message);
        for (const listener of this.#listeners) listener(message);
      } else if (message.id !== undefined) {
        const waiting = this.#pending.get(message.id);
        this.#pending.delete(message.id);
        if (message.error) waiting?.reject(new CoreError(message.error.message, message.error.code));
        else waiting?.resolve(message.result);
      }
    }
  }

  call(method: string, params: unknown = null, limit = CALL_MS): Promise<Json> {
    return new Promise((resolveCall, reject) => {
      const id = this.#next++;
      const timer = setTimeout(() => {
        this.#pending.delete(id);
        reject(new Error(`No answer to ${method} in ${limit} ms`));
      }, limit);
      this.#pending.set(id, {
        resolve: (value) => {
          clearTimeout(timer);
          resolveCall(value);
        },
        reject: (error) => {
          clearTimeout(timer);
          reject(error);
        },
      });
      this.#child.stdin?.write(`${JSON.stringify({ id, method, params })}\n`);
    });
  }

  scoped(method: string, serverId: string, payload: unknown = null): Promise<Json> {
    return this.call(method, { serverId, payload });
  }

  onEvent(listener: (event: CoreEvent) => void): () => void {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  }

  async stop(): Promise<void> {
    const exited = new Promise<void>((done) => this.#child.once("exit", () => done()));
    this.#child.stdin?.end();
    await Promise.race([exited, sleep(8_000)]);
    this.#child.kill();
  }
}

/** A TCP relay in front of a server, to cut and restore the connection of one computer (T-RECON). */
class Relay {
  readonly #server: TcpServer;
  readonly #sockets = new Set<Socket>();
  #open = true;
  port = 0;

  constructor(readonly target: number) {
    this.#server = createTcpServer((client) => {
      if (!this.#open) {
        client.destroy();
        return;
      }
      const upstream = connect(this.target, "127.0.0.1");
      this.#sockets.add(client);
      this.#sockets.add(upstream);
      client.pipe(upstream);
      upstream.pipe(client);
      const drop = () => {
        client.destroy();
        upstream.destroy();
        this.#sockets.delete(client);
        this.#sockets.delete(upstream);
      };
      client.on("error", drop).on("close", drop);
      upstream.on("error", drop).on("close", drop);
    });
  }

  async start(): Promise<number> {
    await new Promise<void>((done) => this.#server.listen(0, "127.0.0.1", done));
    this.port = portOf(this.#server);
    return this.port;
  }

  cut(): void {
    this.#open = false;
    for (const socket of this.#sockets) socket.destroy();
  }

  restore(): void {
    this.#open = true;
  }

  stop(): void {
    this.cut();
    this.#server.close();
  }
}

const MIME: Record<string, string> = {
  ".html": "text/html",
  ".js": "text/javascript",
  ".css": "text/css",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".woff2": "font/woff2",
  ".json": "application/json",
  ".wasm": "application/wasm",
};

function pageServer(): Promise<{ server: Server; port: number }> {
  const server = createServer((request, response) => {
    const url = new URL(request.url ?? "/", "http://localhost");
    const file = join(PAGE_DIST, url.pathname === "/" ? "index.html" : url.pathname);
    if (!file.startsWith(PAGE_DIST) || !existsSync(file)) {
      response.statusCode = 404;
      response.end();
      return;
    }
    response.setHeader("content-type", MIME[extname(file)] ?? "application/octet-stream");
    response.end(readFileSync(file));
  });
  return new Promise((done) => server.listen(0, "127.0.0.1", () => done({ server, port: portOf(server) })));
}

function browserPath(): string {
  if (process.env.PROJECT_SHARING_UI_BROWSER) return process.env.PROJECT_SHARING_UI_BROWSER;
  const base = join(homedir(), "Library/Caches/ms-playwright");
  const folders = existsSync(base)
    ? readdirSync(base)
        .filter((name) => /^chromium-\d+$/.test(name))
        .sort()
        .reverse()
    : [];
  for (const folder of folders) {
    const app = join(
      base,
      folder,
      "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    );
    if (existsSync(app)) return app;
  }
  throw new Error("No test browser found. Set PROJECT_SHARING_UI_BROWSER to a Chromium executable.");
}

/** The answers of the shell (`crates/tauri-shell`) that the core does not give: the page runs without a shell. */
const SHELL_ANSWERS = new Map<string, Json>([
  ["app:get-info", { name: "CodeBot", version: "0.80.326", platform: "darwin", variant: "release" }],
]);

const INIT_SCRIPT = `
  (() => {
    const listeners = [];
    window.__e2eEmit = (payload) => {
      for (const listener of listeners) listener({ payload });
    };
    window.__TAURI_INTERNALS__ = { metadata: { currentWebview: { label: "main" }, currentWindow: { label: "main" } } };
    window.__TAURI__ = {
      core: {
        invoke: async (command, args) => {
          const answer = JSON.parse(await window.__e2eInvoke(command, JSON.stringify(args ?? null)));
          if (answer && typeof answer === "object" && "err" in answer) throw answer.err;
          return answer && typeof answer === "object" && "ok" in answer ? answer.ok : answer;
        },
      },
      event: {
        listen: async (_name, callback) => {
          listeners.push(callback);
          return () => undefined;
        },
      },
    };
  })();
`;

interface Screen {
  page: Page;
  core: Core;
  errors: string[];
  sharingEvents: Json[];
  close: () => Promise<void>;
}

async function openScreen(
  browser: Browser,
  core: Core,
  port: number,
  label: string,
  overrides = new Map<string, () => Promise<Json>>(),
): Promise<Screen> {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(String(error)));
  await page.exposeFunction("__e2eInvoke", async (command: string, argsJson: string) => {
    if (command !== "ipc_invoke") return JSON.stringify({ ok: null });
    const { channel, args } = JSON.parse(argsJson);
    if (SHELL_ANSWERS.has(channel)) return JSON.stringify({ ok: SHELL_ANSWERS.get(channel) });
    const override = overrides.get(channel);
    if (override) return JSON.stringify({ ok: await override() });
    try {
      return JSON.stringify({ ok: (await core.call(channel, args?.[0] ?? null)) ?? null });
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      if (error instanceof CoreError && error.code === -32601) return JSON.stringify({ ok: null });
      if (process.env.PROJECT_SHARING_UI_TRACE)
        say(`refused ${channel} ${JSON.stringify(args?.[0] ?? null).slice(0, 160)}: ${message}`);
      return JSON.stringify({ err: process.env.PROJECT_SHARING_UI_TRACE ? `${message} [${channel}]` : message });
    }
  });
  await page.addInitScript(INIT_SCRIPT);
  const sharingEvents: Json[] = [];
  const stop = core.onEvent((event) => {
    if (event.event === "projects:sharing-changed") sharingEvents.push(event.payload);
    void page
      .evaluate(`window.__e2eEmit(${JSON.stringify({ channel: event.event, value: event.payload })})`)
      .catch(() => undefined);
  });
  await page.goto(`http://127.0.0.1:${port}/index.html?mode=app`);
  await page.waitForLoadState("domcontentloaded");
  void label;
  return {
    page,
    core,
    errors,
    sharingEvents,
    close: async () => {
      stop();
      await context.close();
    },
  };
}

async function finishFirstRun(screen: Screen): Promise<void> {
  await screen.core.call("app:save-setup", { preferredProvider: "codex", preferredModel: "gpt-5.5" });
  const ways = [screen.page.getByText("Open Own Server"), screen.page.getByText("Continue without an account")];
  await until("the first screen", async () => {
    for (const way of ways)
      if (await way.isVisible()) {
        await way.click({ timeout: 2_000 }).catch(() => undefined);
        return false;
      }
    return (await screen.page.locator("aside, nav").count()) > 0;
  });
}

async function shot(screen: Screen, name: string): Promise<string> {
  mkdirSync(OUT, { recursive: true });
  const path = join(OUT, `${name}.png`);
  await screen.page.screenshot({ path });
  return path;
}

function errorToasts(screen: Screen): Promise<number> {
  return screen.page.locator('[data-sonner-toast][data-type="error"]').count();
}

const PASSWORD = "correct horse battery";
const MEMBER_PASSWORD = "alice password long";

interface Host {
  core: Core;
  up: Json;
  projectId: string;
  atlasId: string;
  scoutId: string;
  openTask: string;
  closedTask: string;
  alice: Json;
}

async function startHost(startCore: (name: string) => Core, name: string): Promise<Host> {
  let core = startCore(name);
  let up: Json;
  for (let attempt = 1; ; attempt += 1) {
    try {
      up = await core.call("e2e:host-up", { serverName: "Own Server", ownerName: "owner", password: PASSWORD }, 30_000);
      break;
    } catch (error) {
      if (attempt === 3) throw error;
      await core.stop();
      rmSync(core.dataDir, { recursive: true, force: true });
      core = startCore(name);
    }
  }
  const work = mkdtempSync(join(tmpdir(), "codebot-sharing-work-"));
  const detail = await core.scoped("projects:create", "local", {
    name: "Atlas Project",
    mainFolder: work,
    agents: [
      { name: "Atlas", role: "dev" },
      { name: "Scout", role: "qa" },
    ],
  });
  const projectId = detail.project.id;
  const atlasId = detail.agents.find((agent: Json) => agent.name === "Atlas").id;
  const scoutId = detail.agents.find((agent: Json) => agent.name === "Scout").id;
  const open = await core.scoped("projects:start-chat", "local", { projectId, agentId: atlasId, text: "hello open" });
  const closed = await core.scoped("projects:start-chat", "local", {
    projectId,
    agentId: atlasId,
    text: "closed chat",
  });
  const alice = await core.call("e2e:host-member", { username: "alice", password: MEMBER_PASSWORD });
  return { core, up, projectId, atlasId, scoutId, openTask: open.taskId, closedTask: closed.taskId, alice };
}

function ownMembers(host: Host): () => Promise<Json> {
  return () => host.core.call("e2e:host-members");
}

/** The test makes the team in the store, so the host of the core does not know that it is set up. The page shows
 * the People tab of an own project only on a computer whose server is set up. */
function ownStatus(host: Host): () => Promise<Json> {
  return async () => ({ ...(await host.core.call("host:get-status")), configured: true });
}

async function readSharing(core: Core, serverId: string, projectId: string): Promise<Json> {
  return core.scoped("projects:get-sharing", serverId, projectId);
}

async function shareViaCore(
  core: Core,
  host: Host,
  member: string,
  taskIds: string[],
  level: "view" | "chat" = "chat",
): Promise<void> {
  const current = await readSharing(core, "local", host.projectId);
  await core.scoped("projects:set-sharing", "local", {
    projectId: host.projectId,
    revision: current.revision,
    everyone: current.everyone,
    members: [
      ...current.members.filter((entry: Json) => entry.memberId !== member),
      { memberId: member, level, chats: { all: false, main: [], tasks: taskIds } },
    ],
  });
}

async function unshareViaCore(core: Core, host: Host): Promise<void> {
  const current = await readSharing(core, "local", host.projectId);
  await core.scoped("projects:set-sharing", "local", {
    projectId: host.projectId,
    revision: current.revision,
    everyone: null,
    members: [],
  });
}

async function openPeople(screen: Screen, projectName: string): Promise<void> {
  const { page } = screen;
  await page.getByText(projectName).first().click({ button: "right" });
  await page.getByText(text("project.settings.title"), { exact: true }).click();
  await page.getByRole("tab", { name: text("project.sharing.tab") }).click({ timeout: 5000 });
}

async function waitForEvent(screen: Screen, projectId: string, before: number): Promise<void> {
  await until("the sharing event in the page", () =>
    screen.sharingEvents.slice(before).some((event) => event.projectId === projectId),
  );
}

async function ownServerCase(browser: Browser, port: number, startCore: (name: string) => Core): Promise<void> {
  const host = await startHost(startCore, "own");
  const screen = await openScreen(
    browser,
    host.core,
    port,
    "own",
    new Map([
      ["host:list-members", ownMembers(host)],
      ["host:get-status", ownStatus(host)],
    ]),
  );
  try {
    await finishFirstRun(screen);
    await until("the project in the list", () => screen.page.getByText("Atlas Project").first().isVisible());
    await openPeople(screen, "Atlas Project");
    const { page } = screen;
    await page.getByText(text("project.sharing.empty")).waitFor({ timeout: WAIT_MS });
    await page.getByText(text("project.sharing.add"), { exact: true }).first().click();
    await page.getByText("alice", { exact: true }).first().click();
    await page.getByRole("button", { name: text("project.sharing.add.next") }).click();
    await page.getByText("hello open", { exact: true }).click();
    await shot(screen, "own-1-owner-share-dialog");
    const before = screen.sharingEvents.length;
    await page.getByRole("button", { name: text("project.sharing.pick.share"), exact: true }).click();
    await page.getByText(text("project.sharing.saved")).waitFor({ timeout: WAIT_MS });
    await waitForEvent(screen, host.projectId, before);
    const saved = await readSharing(host.core, "local", host.projectId);
    assert.equal(saved.members.length, 1, "one person has a share");
    assert.deepEqual(saved.members[0].chats.tasks, [host.openTask], "only the picked chat is shared");
    assert.equal(saved.members[0].chats.all, false);
    await sleep(800);
    await shot(screen, "own-2-after-save");
    assert.equal(await errorToasts(screen), 0, "no error toast on the own server");

    const dialogSave = page.getByRole("alertdialog").getByRole("button", { name: text("project.sharing.save") });
    const save = async () => {
      const before = screen.sharingEvents.length;
      await page
        .getByRole("button", { name: text("project.sharing.save"), exact: true })
        .last()
        .click();
      await sleep(600);
      if (await dialogSave.isVisible()) {
        await shot(screen, "own-4-confirm");
        await dialogSave.click();
      }
      await waitForEvent(screen, host.projectId, before);
      await page.getByText(text("project.sharing.saved")).waitFor({ timeout: WAIT_MS });
    };
    await page.getByLabel(`alice: ${text("project.sharing.level.view")}`).selectOption("chat");
    await sleep(400);
    await shot(screen, "own-3-change-level");
    await save();
    assert.equal((await readSharing(host.core, "local", host.projectId)).members[0].level, "chat");
    await page.getByRole("button", { name: text("project.sharing.changeChats") }).click();
    await page.getByText("closed chat", { exact: true }).click();
    await shot(screen, "own-5-change-chats");
    await page.getByRole("button", { name: text("project.sharing.pick.saveChats"), exact: true }).click();
    await save();
    const changed = (await readSharing(host.core, "local", host.projectId)).members[0].chats.tasks;
    assert.deepEqual([...changed].sort(), [host.openTask, host.closedTask].sort(), "both chats are shared now");

    await page.getByRole("button", { name: text("project.sharing.removeName", { name: "alice" }) }).click();
    await sleep(400);
    await shot(screen, "own-6-stop-sharing");
    await page.getByRole("button", { name: text("project.sharing.remove.confirm"), exact: true }).click();
    await save();
    await shot(screen, "own-7-not-shared");
    assert.equal((await readSharing(host.core, "local", host.projectId)).members.length, 0);
    assert.deepEqual(screen.errors, [], "no script error in the page");
  } finally {
    await screen.close();
  }
}

const failures: string[] = [];

async function check(name: string, run: () => Promise<void> | void): Promise<void> {
  try {
    await run();
    say(`ok     ${name}`);
  } catch (error) {
    failures.push(name);
    say(`FAILED ${name}: ${error instanceof Error ? error.message.split("\n")[0] : String(error)}`);
  }
}

async function everyoneViaCore(core: Core, host: Host, taskIds: string[]): Promise<void> {
  const current = await readSharing(core, "local", host.projectId);
  await core.scoped("projects:set-sharing", "local", {
    projectId: host.projectId,
    revision: current.revision,
    everyone: { level: "chat", chats: { all: false, main: [], tasks: taskIds } },
    members: [],
  });
}

async function projectMenu(screen: Screen): Promise<{ leave: boolean; close: () => Promise<void> }> {
  const { page } = screen;
  await page.getByText("Atlas Project").first().click({ button: "right" });
  const leave = page.getByText(text("project.sharing.leave.action"), { exact: true });
  await sleep(600);
  return { leave: await leave.isVisible(), close: () => page.keyboard.press("Escape") };
}

async function joinedCase(browser: Browser, port: number, startCore: (name: string) => Core): Promise<void> {
  const host = await startHost(startCore, "host");
  const relay = new Relay(Number(new URL(host.up.apiUrl).port));
  const relayPort = await relay.start();
  const seeding = startCore("member");
  await seeding.call("e2e:seed-server", {
    serverId: host.up.serverId,
    serverName: host.up.serverName,
    apiUrl: `http://localhost:${relayPort}`,
    fingerprint: host.up.fingerprint,
    publicKey: host.up.publicKey,
    username: "alice",
    token: host.alice.token,
    role: "member",
  });
  await seeding.stop();
  const member = startCore("member");
  await shareViaCore(host.core, host, host.alice.id, [host.openTask]);
  const screen = await openScreen(browser, member, port, "joined");
  const project = () => screen.page.getByText("Atlas Project").first();
  const gone = () => until("the project leaves the list", async () => !(await project().isVisible()), 60_000);
  const seen = (before: number) =>
    until("the sharing event of the joined server", () =>
      screen.sharingEvents
        .slice(before)
        .some((event) => event.serverId === host.up.serverId && event.projectId === host.projectId),
    );
  try {
    await finishFirstRun(screen);
    await check("a shared project shows on the joined server with its mark", async () => {
      await until("the shared project", () => project().isVisible());
      await screen.page.getByText(text("project.sharing.mark.picked"), { exact: true }).waitFor({ timeout: WAIT_MS });
    });
    await check("the host gives the member the own entry, so Leave shows", async () => {
      const menu = await projectMenu(screen);
      await menu.close();
      assert.equal(menu.leave, true);
    });
    await check("a scoped agent opens without an error toast (B-28)", async () => {
      await screen.page.getByText("Atlas", { exact: true }).first().click();
      await sleep(2500);
      await shot(screen, "joined-1-limited-member");
      assert.equal(await errorToasts(screen), 0);
    });
    await check("only the picked chat is readable by the member", async () => {
      const page = await member.scoped("projects:list-chats", host.up.serverId, {
        projectId: host.projectId,
        archived: "exclude",
      });
      const titles = JSON.stringify(page);
      assert.ok(titles.includes("hello open"), "the picked chat reaches the member");
      assert.ok(!titles.includes("closed chat"), "the closed chat does not reach the member");
    });

    await check("the member opens the picked chat and reads it", async () => {
      await screen.page.getByText("hello open").first().click();
      await sleep(2500);
      await shot(screen, "joined-4-picked-chat");
      assert.equal(await errorToasts(screen), 0);
    });
    let before = screen.sharingEvents.length;
    await shareViaCore(host.core, host, host.alice.id, [host.openTask], "view");
    await seen(before);
    await check("with Can view the member has no box to write", async () => {
      await screen.page
        .getByText(text("project.sharing.viewOnly.note", { owner: text("project.sharing.ownerHost") }))
        .first()
        .waitFor({ timeout: WAIT_MS });
      await shot(screen, "joined-5-view-only");
    });
    before = screen.sharingEvents.length;
    await everyoneViaCore(host.core, host, [host.openTask]);
    await seen(before);
    await check("with a share for everyone only, Leave does not show (canLeave false)", async () => {
      await sleep(800);
      const menu = await projectMenu(screen);
      await menu.close();
      assert.equal(menu.leave, false);
    });

    before = screen.sharingEvents.length;
    await unshareViaCore(host.core, host);
    await seen(before);
    await check("an unshare on the host removes the project from the page live", async () => {
      await gone();
      await shot(screen, "joined-2-after-unshare");
    });

    await shareViaCore(host.core, host, host.alice.id, [host.openTask]);
    await check("a share comes back live", async () => {
      await until("the shared project", () => project().isVisible(), 60_000);
    });

    await check("after a cut connection the page shows the state of the host (T-RECON)", async () => {
      relay.cut();
      await sleep(1500);
      await unshareViaCore(host.core, host);
      await sleep(1500);
      relay.restore();
      await gone();
      await shot(screen, "joined-3-after-reconnect");
    });
    await check("no script error in the page", () => assert.deepEqual(screen.errors, []));
  } finally {
    await screen.close();
    relay.stop();
  }
}

function build(): void {
  const options = {
    cwd: REPO,
    stdio: ["ignore", process.stderr, process.stderr],
    env: { ...process.env, CARGO_TARGET_DIR: TARGET },
  } satisfies Parameters<typeof execFileSync>[2];
  execFileSync("cargo", ["build", "-p", "codebot-core", "--example", "ui_e2e_core", "-j", "6"], options);
  execFileSync("bun", ["x", "vite", "build", "--config", "crates/tauri-shell/web/vite.config.ts"], options);
}

async function main(): Promise<void> {
  if (!skipBuild) build();
  const root = mkdtempSync(join(tmpdir(), "codebot-sharing-ui-"));
  const cores: Core[] = [];
  const startCore = (name: string) => {
    const core = new Core(name, root);
    cores.push(core);
    return core;
  };
  const { server, port } = await pageServer();
  const browser = await chromium.launch({
    executablePath: browserPath(),
    args: ["--use-mock-keychain", "--mute-audio"],
  });
  try {
    if (!only || only === "own") await ownServerCase(browser, port, startCore);
    if (!only || only === "joined") await joinedCase(browser, port, startCore);
    say(
      failures.length === 0
        ? "project sharing UI test: all checks passed"
        : `project sharing UI test: ${failures.length} check(s) failed`,
    );
    if (failures.length > 0) process.exitCode = 1;
  } finally {
    await browser.close();
    server.close();
    for (const core of cores) await core.stop();
    rmSync(root, { recursive: true, force: true });
  }
}

await main();
process.exit(process.exitCode ?? 0);
