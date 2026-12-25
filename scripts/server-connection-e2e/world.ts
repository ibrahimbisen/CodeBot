// The world of the server connection test: a local account service, a local Signal, a hidden host app (the "Mac Mini"),
// a hidden client app (the "MacBook", the Mac as a client of the host), and a browser page with Team API peers (one for each
// person and role). Nothing here touches a real account, a real host or the installed app.
import { type ChildProcess, execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { closeSync, existsSync, openSync, rmSync, writeSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { createServer, type Server } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import type { TeamProtocolV2Json } from "@codebot/contracts/team-protocol/v2";
import type { RemoteTeamCommandResult } from "@codebot/team-client/remote-peer";
import { build, type Plugin } from "esbuild";
import { type Browser, chromium, type Page } from "playwright-core";
import { generateAccountKeys } from "../../apps/auth-api/src/bun/keys";
import { REPO } from "../../e2e/harness/paths";
import { type AccountService, api, freePort, startAccountService, textField } from "../account-e2e-support";
import { endApp, SHELL, say, sleep, startOwner, until } from "../chat-e2e-support";
import { type SignalProcess, startSignal, stopSignal } from "../signal-e2e-support";

export const PASSWORD = "server-connection-password-1";
export { say, sleep, until };

/** What {@link World.readAgents} gives when no answer came. */
export const NO_ANSWER = "no answer in 8 seconds";

const secret = () => randomBytes(48).toString("hex");

/** How many hidden copies of the app run now (the installed app does not count). A Windows test machine has no other. */
export function hiddenCopies(): number {
  if (process.platform === "win32") return 0;
  const rows = execFileSync("ps", ["-axo", "comm="], { encoding: "utf8" }).split("\n");
  return rows.filter((row) => row.endsWith("/codebot-tauri-shell") && !row.includes("/Applications/CodeBot.app"))
    .length;
}

/** How long the test waits for other hidden copies to stop: `SC_TURN_MINUTES`, default 60. */
const turnLimitMs = () => Number(process.env.SC_TURN_MINUTES ?? "60") * 60_000;

/** At most 2 hidden copies of the app over all agents: wait until there is a place for `needed` more. */
export async function waitForTurn(needed: number, limitMs = turnLimitMs()): Promise<void> {
  const end = Date.now() + limitMs;
  let told = 0;
  while (hiddenCopies() + needed > 2) {
    if (Date.now() > end) throw new Error("Other hidden copies of the app run and did not stop.");
    if (Date.now() >= told) {
      say(`waiting: ${hiddenCopies()} hidden copies of the app run`);
      told = Date.now() + 60_000;
    }
    // A short wait: another test series leaves only a moment between two of its tests.
    await sleep(200);
  }
}

export interface Person {
  name: string;
  email: string;
  id: string;
  token: string;
}

export interface AppHandle {
  child: ChildProcess;
  log: string;
  call<R>(source: string, arg?: unknown): Promise<R>;
  stop(): Promise<void>;
  waitForHello(ms: number): Promise<boolean>;
  quit(): Promise<void>;
  freeze(on: boolean): void;
  dir: string;
}

export interface WorldOptions {
  hostShell?: string;
  clientShell?: string;
  /** The team client of the page (an older release): a folder with `remote-peer.ts`. */
  teamClientSource?: string | undefined;
  /** Start no client app (only the host and the page). */
  noClientApp?: boolean;
  /** Start no Signal: the test needs one computer only. */
  noSignal?: boolean;
  signalIdleSeconds?: number;
  accountEnvironment?: Record<string, string>;
  appEnvironment?: (name: string) => Record<string, string>;
}

export class World {
  runDir = "";
  accountPort = 0;
  signalPort = 0;
  healthPort = 0;
  turnPort = 0;
  webhookSecret = secret();
  service!: AccountService;
  signal!: SignalProcess;
  signalInput!: Parameters<typeof startSignal>[0];
  host!: AppHandle;
  client: AppHandle | null = null;
  browser!: Browser;
  browserPid = 0;
  page!: Page;
  web!: Server;
  hostId = "";
  hostKey = "";
  owner!: Person;
  people = new Map<string, Person>();
  /** A person who joins another host (a chat guest joins the host of one chat). */
  targets = new Map<string, { hostId: string; hostKey: string }>();
  closers: Array<() => Promise<unknown> | unknown> = [];
  options: WorldOptions;

  constructor(options: WorldOptions = {}) {
    this.options = options;
  }

  get origin(): string {
    return this.service.origin.replace("127.0.0.1", "localhost");
  }

  api = (path: string, token: string, body?: unknown) =>
    api(this.service.origin, path, { token, ...(body === undefined ? {} : { body }) });

  async signUp(name: string, email: string): Promise<Person> {
    const answer = await api(this.service.origin, "/v1/auth/password/sign-up", {
      body: { email, password: PASSWORD, name },
    });
    const id = /"user":\{[^}]*"id":"([^"]+)"/u.exec(JSON.stringify(answer.body))?.[1] ?? "";
    const person = { name, email, id, token: textField(answer.body, "sessionToken") };
    this.people.set(name, person);
    return person;
  }

  keys: Awaited<ReturnType<typeof generateAccountKeys>> | null = null;

  async startAccount(): Promise<void> {
    this.keys ??= await generateAccountKeys();
    this.service = await startAccountService({
      port: this.accountPort,
      provider: null,
      clientId: "",
      clientSecret: "",
      dataDir: join(this.runDir, "account"),
      keys: this.keys,
      environment: {
        ACCOUNT_SIGN_UP: "true",
        REMOTE_SIGNAL_URL: `ws://127.0.0.1:${this.signalPort}/v1/signal`,
        REMOTE_AUTH_WEBHOOK_URL: `http://127.0.0.1:${this.signalPort}/internal/auth-events`,
        REMOTE_AUTH_WEBHOOK_SECRET: this.webhookSecret,
        ...this.options.accountEnvironment,
      },
    });
  }

  async stopAccount(): Promise<void> {
    await this.service.stop();
  }

  async startSignalServer(): Promise<void> {
    this.signal = await startSignal(this.signalInput);
  }

  async stopSignalServer(): Promise<void> {
    await stopSignal(this.signal);
  }

  /**
   * Starts one app and keeps the limit of 2 hidden copies over all agents. It waits for a free place first. When
   * another test started at the same moment and more than 2 copies run, this app stops, waits and tries again.
   */
  private async app(name: string, shell: string, environment: Record<string, string>): Promise<AppHandle> {
    const end = Date.now() + turnLimitMs();
    for (;;) {
      let told = 0;
      while (hiddenCopies() >= 2) {
        if (Date.now() > end) throw new Error("Other hidden copies of the app run and did not stop.");
        if (Date.now() >= told) say(`waiting to start ${name}: ${hiddenCopies()} hidden copies of the app run`);
        told = Date.now() + 60_000;
        await sleep(200);
      }
      const handle = await this.startApp(name, shell, environment);
      if (hiddenCopies() <= 2) return handle;
      say(`more than 2 hidden copies of the app run: ${name} stops and waits`);
      await handle.quit();
      await sleep(10_000 + Math.random() * 20_000);
    }
  }

  private async startApp(name: string, shell: string, environment: Record<string, string>): Promise<AppHandle> {
    const dir = join(this.runDir, name);
    const app = await startOwner(dir, this.origin, shell, { ...environment, ...this.options.appEnvironment?.(name) });
    const handle: AppHandle = {
      child: app.child,
      log: app.log,
      dir,
      call: <R>(source: string, arg?: unknown) => app.steps.run<R>(source, arg ?? null, 60_000),
      stop: async () => {
        await app.steps.stop();
      },
      waitForHello: async (ms) => (await app.steps.waitForHello(ms)) !== null,
      quit: async () => {
        const gone = new Promise((done) => app.child.once("exit", done));
        endApp(app.child);
        await Promise.race([gone, sleep(15_000)]);
      },
      freeze: (on) => {
        if (app.child.pid) process.kill(-app.child.pid, on ? "SIGSTOP" : "SIGCONT");
      },
    };
    this.closers.push(async () => {
      await handle.stop().catch(() => undefined);
      endApp(app.child, true);
    });
    if (!(await handle.waitForHello(120_000))) throw new Error(`The page of ${name} did not start. See ${app.log}.`);
    return handle;
  }

  async startHostApp(): Promise<AppHandle> {
    this.host = await this.app("host", this.options.hostShell ?? SHELL, {});
    return this.host;
  }

  async startClientApp(): Promise<AppHandle> {
    this.client = await this.app("client", this.options.clientShell ?? SHELL, { CODEBOT_DEV_REMOTE_ROLE: "client" });
    return this.client;
  }

  async signInApp(app: AppHandle, person: Person, create: boolean): Promise<void> {
    await app.call(
      `async ({ email, password, name, create }) => window.codebot.auth.passwordSignIn({ email, password, name, createAccount: create })`,
      { email: person.email, password: PASSWORD, name: person.name, create },
    );
    await until(
      `${person.name} is signed in`,
      () => app.call<{ status: string }>(`async () => window.codebot.auth.getState()`),
      (state) => state.status === "signed_in",
    );
  }

  async start(): Promise<void> {
    this.runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "server-connection-"));
    say(`run folder ${this.runDir}`);
    [this.accountPort, this.signalPort, this.healthPort, this.turnPort] = [
      await freePort(),
      await freePort(),
      await freePort(),
      await freePort(),
    ];
    process.env.REMOTE_SIGNAL_IDLE_SECONDS = String(this.options.signalIdleSeconds ?? 40);
    await this.startAccount();
    this.closers.push(() => this.service.stop());
    this.signalInput = {
      port: this.signalPort,
      healthPort: this.healthPort,
      jwksUrl: `${this.service.origin}/.well-known/jwks.json`,
      controlPlaneUrl: this.service.origin,
      sessionSecret: secret(),
      webhookSecret: this.webhookSecret,
      turnSecret: secret(),
      turnHost: "127.0.0.1",
      turnPort: this.turnPort,
    };
    if (!this.options.noSignal) {
      await this.startSignalServer();
      this.closers.push(() => stopSignal(this.signal));
    }
    this.owner = await this.signUp("Ada Owner", "ada@example.com");
  }

  /** Start the host app signed in as the owner, and wait until the account lists it. */
  async startHost(): Promise<void> {
    await this.startHostApp();
    await this.host.call(
      `async ({ email, password }) => window.codebot.auth.passwordSignIn({ email, password, name: "Ada Owner", createAccount: false })`,
      { email: this.owner.email, password: PASSWORD },
    );
    await until(
      "the owner is signed in",
      () => this.host.call<{ status: string }>(`async () => window.codebot.auth.getState()`),
      (state) => state.status === "signed_in",
    );
    await this.host
      .call(`async () => { await window.codebot.host.start(); return true; }`)
      .catch((error) => say(String(error)));
    const listed = await until(
      "the host is in the account",
      async () => JSON.stringify((await this.api("/v2/remote/hosts", this.owner.token)).body),
      (text) => text.includes('"hostId"') && text.includes('"devicePublicKey"'),
    );
    this.hostId = /"hostId":"([^"]+)"/u.exec(listed)?.[1] ?? "";
    this.hostKey = (/"devicePublicKey":"([^"]+)"/u.exec(listed)?.[1] ?? "").replaceAll("\\n", "\n");
  }

  /** A second server on the computer of an app. It is a process of its own, so it takes the other test place. */
  async secondServer(app: AppHandle, name: string): Promise<string> {
    await waitForTurn(1);
    const { id } = await app.call<{ id: string }>(`async (name) => window.codebot.localServers.create(name)`, name);
    await until(
      `${name} is online`,
      () => app.call<Array<{ id: string; state: string }>>(`async () => window.codebot.servers.list()`),
      (servers) => servers.some((server) => server.id === id && server.state === "online"),
    );
    return id;
  }

  /** A person of the account who joins the host with a role. */
  async addMember(name: string, email: string, role: "member" | "admin"): Promise<Person> {
    const person = await this.signUp(name, email);
    const created = await this.api(`/v2/remote/hosts/${this.hostId}/invites`, this.owner.token, {
      role: "member",
      permanent: false,
    });
    const token = textField(created.body, "token");
    const accepted = await this.api("/v2/remote/invites/accept", person.token, { token });
    if (accepted.status !== 200 && accepted.status !== 204) throw new Error(`accept failed: ${accepted.status}`);
    if (role === "admin") {
      const members = await this.api(`/v2/remote/hosts/${this.hostId}/members`, this.owner.token);
      const list = isDynamicRecord(members.body) && Array.isArray(members.body.members) ? members.body.members : [];
      const entry = list.find((item) => isDynamicRecord(item) && item.email === email);
      const membership = isDynamicRecord(entry) ? textField(entry, "membershipId") : "";
      const changed = await api(this.service.origin, `/v2/remote/hosts/${this.hostId}/members/${membership}`, {
        method: "PATCH",
        token: this.owner.token,
        body: { role: "admin" },
      });
      if (changed.status !== 204) throw new Error(`promote failed: ${changed.status}`);
    }
    return person;
  }

  /** The host of the chat of a guest: the account lists it for the guest only. */
  async useGuestChatHost(name: string): Promise<boolean> {
    const person = this.people.get(name);
    if (!person) return false;
    const listed = await this.api("/v2/remote/hosts", person.token);
    const hosts = isDynamicRecord(listed.body) && Array.isArray(listed.body.hosts) ? listed.body.hosts : [];
    const entry = hosts.find((item) => isDynamicRecord(item) && item.hostId !== this.hostId);
    if (!isDynamicRecord(entry)) return false;
    this.targets.set(name, {
      hostId: textField(entry, "hostId"),
      hostKey: textField(entry, "devicePublicKey"),
    });
    return true;
  }

  /** The same account on another computer: it signs in again and has its own token, so its own sessions. */
  async newDevice(name: string, of: Person): Promise<Person> {
    const answer = await api(this.service.origin, "/v1/auth/password/sign-in", {
      body: { email: of.email, password: PASSWORD },
    });
    const device = { ...of, name, token: textField(answer.body, "sessionToken") };
    this.people.set(name, device);
    return device;
  }

  async startPage(): Promise<void> {
    const teamClient = this.options.teamClientSource ?? process.env.CODEBOT_TEAM_CLIENT_SOURCE;
    const otherTeamClient: Plugin = {
      name: "other-team-client",
      setup(builder) {
        if (!teamClient) return;
        builder.onResolve({ filter: /^@codebot\/team-client\/remote-peer$/ }, () => ({
          path: resolve(teamClient, "remote-peer.ts"),
        }));
      },
    };
    const bundle = await build({
      entryPoints: [join(REPO, "scripts", "server-connection-e2e", "page.ts")],
      bundle: true,
      write: false,
      format: "iife",
      platform: "browser",
      target: "es2022",
      plugins: [otherTeamClient],
    });
    const script = bundle.outputFiles[0]?.text ?? "";
    this.web = createServer((request, response) => {
      const code = request.url === "/page.js";
      response.setHeader("Content-Type", code ? "text/javascript" : "text/html");
      response.end(code ? script : '<!doctype html><meta charset="utf-8"><script src="/page.js"></script>');
    });
    const port = await freePort();
    await new Promise<void>((ready) => this.web.listen(port, "127.0.0.1", ready));
    this.closers.push(() => this.web.close());
    const server = await chromium.launchServer({ channel: "chrome", headless: true });
    this.browserPid = server.process().pid ?? 0;
    this.closers.push(() => server.close());
    this.browser = await chromium.connect(server.wsEndpoint());
    this.page = await this.browser.newPage();
    await this.page.exposeFunction(
      "scBootstrap",
      async (name: string, id: string, key: string, existing: string | null) => {
        const person = this.people.get(name) ?? this.owner;
        const started = existing
          ? null
          : await api(this.service.origin, "/v2/remote/sessions", { token: person.token, body: { hostId: id } });
        const sessionId = existing ?? textField(started?.body ?? null, "sessionId");
        if (!sessionId) throw new Error(`no session: ${started?.status}`);
        const path = `/v2/remote/sessions/${encodeURIComponent(sessionId)}/ticket`;
        const ticket = await api(this.service.origin, path, { token: person.token, body: { clientPublicKey: key } });
        const signalUrl = textField(ticket.body, "signalUrl");
        if (!signalUrl) throw new Error(`no ticket: ${ticket.status}`);
        return JSON.stringify({ sessionId, signalUrl, ticket: textField(ticket.body, "ticket") });
      },
    );
    await this.page.goto(`http://127.0.0.1:${port}/`);
    await this.page.waitForFunction(() => Boolean(window.sc));
  }

  addPeer(name: string): Promise<void> {
    return this.page.evaluate((peer) => window.sc.add(peer), name);
  }

  connect(name: string): Promise<RemoteTeamCommandResult> {
    const target = this.targets.get(name) ?? { hostId: this.hostId, hostKey: this.hostKey };
    return this.page.evaluate(
      ([who, id, key]) => window.sc.connect(who ?? "", id ?? "", key ?? ""),
      [name, target.hostId, target.hostKey],
    );
  }

  ask(name: string, method: string, path: string, body: TeamProtocolV2Json = null): Promise<RemoteTeamCommandResult> {
    return this.page.evaluate(
      ([who, m, p, b]) => window.sc.request(String(who), String(m), String(p), JSON.parse(String(b))),
      [name, method, path, JSON.stringify(body)] as const,
    );
  }

  /** Reads the agents as a person: "" when the list came, else the reason. */
  readAgents(name: string): Promise<string> {
    return Promise.race([
      this.connect(name)
        .then((link) => (link.ok ? this.ask(name, "GET", "/v1/agents") : link))
        .then((answer) => (answer.ok ? "" : (answer.error ?? "refused"))),
      sleep(8_000).then(() => NO_ANSWER),
    ]);
  }

  /** Reads the agents until the answer has `wanted` ("": the list), and gives the last answer. */
  async readsAgents(name: string, wanted: string, ms: number): Promise<{ ok: boolean; last: string }> {
    let last = "";
    const read = async () => {
      last = await this.readAgents(name);
      return last;
    };
    const right = (found: string) => (wanted ? found.includes(wanted) : found === "");
    const ok = await until(`${name} reads the agents`, read, right, ms).then(
      () => true,
      () => false,
    );
    return { ok, last };
  }

  /**
   * The next new agent of the server with this data folder makes all its agents stand still (a file that never answers).
   * The function that comes back ends it.
   */
  standStill(userData: string): () => void {
    const pipe = join(userData, "codebot-memory-review-v1.json");
    rmSync(pipe, { force: true });
    execFileSync("mkfifo", [pipe]);
    return () => {
      const writer = openSync(pipe, "r+");
      rmSync(pipe);
      writeSync(writer, "{}");
      closeSync(writer);
    };
  }

  states(name: string): Promise<string[]> {
    return this.page.evaluate((who) => window.sc.states(who), name);
  }

  /** Connect a peer and wait until a request works. */
  online(name: string, ms = 60_000): Promise<RemoteTeamCommandResult> {
    return until(
      `${name} is online`,
      () => this.connect(name),
      (answer) => answer.ok,
      ms,
    ).then(
      () => this.ask(name, "GET", "/v1/compatibility"),
      async (error) => {
        // The last steps of the peer say where the connection stopped (Signal, ICE, channels or sign-in).
        const steps = await this.page.evaluate((who) => window.sc.steps(who), name).catch(() => []);
        for (const step of steps.slice(-30)) say(`    ${name}: ${step}`);
        throw error;
      },
    );
  }

  /** Stop all processes of the page browser (a sleeping phone or computer) for some seconds. */
  async sleepBrowser(seconds: number): Promise<void> {
    const rows = execFileSync("ps", ["-axo", "pid=,ppid="], { encoding: "utf8" })
      .trim()
      .split("\n")
      .map((row) => row.trim().split(/\s+/u).map(Number));
    const pids = [this.browserPid];
    for (const parent of pids) for (const [pid, ppid] of rows) if (ppid === parent && pid) pids.push(pid);
    for (const pid of pids) process.kill(pid, "SIGSTOP");
    try {
      await sleep(seconds * 1_000);
    } finally {
      for (const pid of pids.reverse()) process.kill(pid, "SIGCONT");
    }
  }

  async stop(): Promise<void> {
    for (const close of this.closers.reverse()) await Promise.resolve(close()).catch(() => undefined);
    this.closers = [];
  }

  exists(path: string): boolean {
    return existsSync(path);
  }
}
