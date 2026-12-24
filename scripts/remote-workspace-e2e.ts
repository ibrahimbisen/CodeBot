import { type ChildProcess, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { closeSync, copyFileSync, existsSync, mkdirSync, openSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { makeFolders, writeCodexLauncher, writeProviderFakes } from "../e2e/harness/environment";
import { REPO } from "../e2e/harness/paths";
import { SHELL_BINARY } from "../e2e/harness/shell";
import { StepServer } from "../e2e/harness/step-server";
import { Checks, freePort, startAccountService } from "./account-e2e-support";
import { waitForTurn } from "./server-connection-e2e/world";

const SIGNAL_DIR =
  process.env.CODEBOT_REMOTE_API_DIR ?? join(REPO, "..", "..", "OBC-Finish", "servers", "remote", "api");
const SHELL = process.env.CODEBOT_E2E_SHELL_BIN ?? SHELL_BINARY;
const STEP_MS = 60_000;
const PASSWORD = "remote-workspace-password-1";

const checks = new Checks();
const children: ChildProcess[] = [];
const say = (text: string) => process.stdout.write(`${text}\n`);
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

interface Shell {
  name: string;
  steps: StepServer;
  log: string;
  call<R>(source: string, arg?: unknown): Promise<R>;
}

function secret(): string {
  return randomBytes(48).toString("hex");
}

async function startSignal(port: number, healthPort: number, account: string, publicJwks: string, hook: string) {
  const turnPort = await freePort();
  const log = join(runDir, "signal.log");
  const fd = openSync(log, "w");
  const child = spawn("bun", ["src/index.ts"], {
    cwd: SIGNAL_DIR,
    stdio: ["ignore", fd, fd],
    env: {
      PATH: process.env.PATH,
      HOME: process.env.HOME,
      TMPDIR: process.env.TMPDIR,
      REMOTE_TLS_DISABLED: "true",
      REMOTE_SIGNAL_HOST: "127.0.0.1",
      REMOTE_SIGNAL_PORT: String(port),
      REMOTE_HEALTH_HOST: "127.0.0.1",
      REMOTE_HEALTH_PORT: String(healthPort),
      REMOTE_TICKET_PUBLIC_JWKS: publicJwks,
      REMOTE_CONTROL_PLANE_URL: account,
      REMOTE_SESSION_SECRET: secret(),
      REMOTE_AUTH_WEBHOOK_SECRET: hook,
      TURN_SHARED_SECRET: secret(),
      TURN_HOST: "127.0.0.1",
      TURN_TLS_DISABLED: "true",
      TURN_PORT: String(turnPort),
    },
  });
  closeSync(fd);
  children.push(child);
  for (let attempt = 0; attempt < 100; attempt += 1) {
    try {
      const response = await fetch(`http://127.0.0.1:${healthPort}/health/live`);
      if (response.status < 500) return;
    } catch {}
    await sleep(200);
  }
  throw new Error(`The signal service did not start. See ${log}.`);
}

async function startShell(name: string, account: string, setupDone = false): Promise<Shell> {
  await waitForTurn(1);
  const root = join(runDir, name);
  const folders = await makeFolders(root);
  const userData = join(root, "user-data");
  mkdirSync(join(userData, "provider-runtimes"), { recursive: true });
  writeFileSync(join(userData, "provider-runtimes", ".downloads"), "e2e: no runtime downloads\n");
  const seed = name === "b" ? process.env.REMOTE_E2E_B_SEED : undefined;
  if (seed) {
    // A copy of real app data (codebot.db, …) for B: a host with many real agents and chats.
    for (const file of ["codebot.db", "turn-step-details.db"]) {
      if (existsSync(join(seed, file))) copyFileSync(join(seed, file), join(userData, file));
    }
  }
  if (setupDone) {
    // The first run is done (`codebot-setup-v2.json`), so A opens its own workspace and switches like a set-up app.
    const setup = { version: 2, preferredProvider: "claude", completedAt: new Date().toISOString() };
    writeFileSync(join(userData, "codebot-setup-v2.json"), `${JSON.stringify(setup)}\n`);
  }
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
  writeFileSync(providers.claudeLog, "");
  writeFileSync(providers.acpLog, "");
  const log = join(root, "shell.log");
  const fd = openSync(log, "w");
  // `REMOTE_E2E_B_SHELL`: another app build for B (an older host).
  const shell = (name === "b" ? process.env.REMOTE_E2E_B_SHELL : undefined) ?? SHELL;
  const child = spawn(shell, [], {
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
      CODEBOT_TAURI_PROTOCOLS: "1",
      CODEBOT_TAURI_LIVE_PAGES: "1",
      CODEBOT_SHELL_TEST_DROP_WEB_DATA: "1",
      CODEBOT_SHELL_TEST_RENDER: "1",
      CODEBOT_SHELL_LOG: "info",
      CODEBOT_SAFE_STORAGE_TEST_PASSWORD: `e2e-${name}-store`,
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
  children.push(child);
  say(`${name}: started (pid ${child.pid}, log ${log})`);
  const hello = await steps.waitForHello(120_000);
  if (!hello) throw new Error(`${name}: the page did not start. See ${log}.`);
  return {
    name,
    steps,
    log,
    call: <R>(source: string, arg?: unknown) => steps.run<R>(source, arg ?? null, STEP_MS),
  };
}

async function until<T>(label: string, read: () => Promise<T>, ok: (value: T) => boolean, ms = 120_000): Promise<T> {
  const end = Date.now() + ms;
  let last: T | undefined;
  let error: unknown = null;
  while (Date.now() < end) {
    try {
      last = await read();
      error = null;
      if (ok(last)) return last;
    } catch (caught) {
      error = caught;
    }
    await sleep(1_000);
  }
  const detail = error instanceof Error ? error.message : JSON.stringify(last)?.slice(0, 600);
  throw new Error(`timeout: ${label}; last=${detail}`);
}

async function check<T>(id: string, run: () => Promise<T>): Promise<T | null> {
  try {
    const value = await run();
    const detail = JSON.stringify(value ?? null).slice(0, 400);
    checks.add(id, true, detail);
    return value;
  } catch (error) {
    const detail = error instanceof Error ? error.message.slice(0, 1200) : String(error);
    checks.add(id, false, detail);
    say(`      ${detail}`);
    return null;
  }
}

const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "remote-workspace-"));
say(`run folder ${runDir}`);

async function main(): Promise<0 | 1> {
  if (!existsSync(SHELL)) throw new Error(`No shell binary at ${SHELL}.`);
  if (!existsSync(join(SIGNAL_DIR, "src", "index.ts"))) throw new Error(`No signal service at ${SIGNAL_DIR}.`);
  const accountPort = await freePort();
  const signalPort = await freePort();
  const healthPort = await freePort();
  const hook = secret();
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
      REMOTE_AUTH_WEBHOOK_SECRET: hook,
    },
  });
  say(`account ${service.origin}`);
  await startSignal(signalPort, healthPort, service.origin, service.keys.publicJwks, hook);
  say(`signal ws://127.0.0.1:${signalPort}/v1/signal`);

  const email = `remote-${Date.now()}@example.com`;
  const signInSource = `async ({ email, password, create }) =>
    window.codebot.auth.passwordSignIn({ email, password, name: "Remote E2E", ...(create ? { createAccount: true } : {}) })`;
  const hostStatus = `async () => window.codebot.host.getStatus()`;

  const b = await startShell("b", service.origin);
  await check("B signs in (new account)", () => b.call(signInSource, { email, password: PASSWORD, create: true }));
  const bStatus = await check("B is published", () =>
    until(
      "B published",
      () => b.call<{ phase: string; serverId: string | null }>(hostStatus),
      (status) => status.phase === "online" && Boolean(status.serverId),
    ),
  );
  const bId = bStatus?.serverId ?? "";
  if (!bId) throw new Error("B has no server ID, so A cannot open it.");

  await check("B makes an agent 'Ada' (fake Claude)", () =>
    b.call(
      `async () => window.codebot.agent.createAgent({ name: "Ada", description: "Remote test agent", avatarSeed: "ada", avatarHue: null, initialMessage: "Hello Ada.", provider: "claude", model: "claude-haiku-5-5" }, "local")`,
    ),
  );

  const extraAgents = Number(process.env.REMOTE_E2E_AGENTS ?? "0");
  for (let index = 0; index < extraAgents; index += 1) {
    await b.call(
      `async (index) => window.codebot.agent.createAgent({ name: "Helper " + index, description: "Load test agent " + index, avatarSeed: "h" + index, avatarHue: null, initialMessage: "Hello helper " + index + ".", provider: "claude", model: "claude-haiku-5-5" }, "local")`,
      index,
    );
  }
  if (extraAgents > 0) say(`B made ${extraAgents} more agents`);

  const a = await startShell("a", service.origin, true);
  await check("A signs in (same account)", () => a.call(signInSource, { email, password: PASSWORD, create: false }));
  await check("A lists B online", () =>
    until(
      "A lists B",
      async () => {
        await a.call(`async () => window.codebot.auth.refreshServers().catch(() => null)`);
        return a.call<Array<{ id: string; state: string; kind: string }>>(`async () => window.codebot.servers.list()`);
      },
      (servers) => servers.some((server) => server.id === bId && server.state === "online"),
      180_000,
    ),
  );

  if (process.env.REMOTE_E2E_CROSS === "1") {
    const aStatus = await check("A is published", () =>
      until(
        "A published",
        () => a.call<{ phase: string; serverId: string | null }>(hostStatus),
        (status) => status.phase === "online" && Boolean(status.serverId),
      ),
    );
    const aId = aStatus?.serverId ?? "";
    await check("B lists A online", () =>
      until(
        "B lists A",
        async () => {
          await b.call(`async () => window.codebot.auth.refreshServers().catch(() => null)`);
          return b.call<Array<{ id: string; state: string }>>(`async () => window.codebot.servers.list()`);
        },
        (servers) => servers.some((server) => server.id === aId && server.state === "online"),
        180_000,
      ),
    );
    await check("B selects A (both windows show the other computer)", () =>
      b.call(`async (id) => window.codebot.servers.select(id)`, aId),
    );
    await sleep(3_000);
  }
  const selectedAt = Date.now();
  await check("A selects B", () => a.call(`async (id) => window.codebot.servers.select(id)`, bId));
  await check("A's window shows the workspace of B (the loading screen goes away)", async () => {
    const screen = await until(
      "workspace of B on screen",
      () =>
        a.call<{ loading: boolean; card: string | null; text: string }>(
          `async () => ({ loading: Boolean(document.querySelector('.app-loading[aria-busy="true"]')), card: document.querySelector(".server-connection-card")?.innerText ?? null, text: document.body.innerText.slice(0, 400) })`,
        ),
      (value) => !value.loading && value.card === null && !value.text.includes("Loading "),
      90_000,
    );
    return { seconds: Math.round((Date.now() - selectedAt) / 1000), text: screen.text.slice(0, 120) };
  });
  const agents = await check("A lists the agents of B", () =>
    until(
      "agents of B",
      () => a.call<Array<{ id: string; name: string }>>(`async (id) => window.codebot.agent.listAgents(id)`, bId),
      (list) => Array.isArray(list) && list.some((agent) => agent.name === "Ada"),
    ),
  );
  const ada = agents?.find((agent) => agent.name === "Ada")?.id ?? "";
  const localAgents = await a.call<Array<{ name: string }>>(`async () => window.codebot.agent.listAgents("local")`);
  checks.add(
    "A's own agent list does not show B's agents",
    !localAgents.some((agent) => agent.name === "Ada"),
    JSON.stringify(localAgents.map((agent) => agent.name)),
  );

  await check("A reads the status of B", () => a.call(`async (id) => window.codebot.agent.getStatus(id)`, bId));
  await check("A reads the models of B", () =>
    a.call(`async (id) => (await window.codebot.agent.listModels(id)).length`, bId),
  );
  await check("A reads the sidebar layout of B", () =>
    a.call(`async (id) => window.codebot.agent.getSidebarLayout(id)`, bId),
  );
  await check("A reads the conversation of Ada on B", () =>
    a.call(`async ({ id, agent }) => (await window.codebot.agent.readConversation(agent, id)).messages.length`, {
      id: bId,
      agent: ada,
    }),
  );
  await a.call(
    `async () => { window.__remoteEvents = []; window.codebot.agent.onEvent((event) => window.__remoteEvents.push(event)); return true; }`,
  );
  await check("A sends a message to Ada on B", () =>
    a.call(
      `async ({ id, agent }) => window.codebot.agent.sendMessage({ agentId: agent, text: "what is two plus two" }, id)`,
      { id: bId, agent: ada },
    ),
  );
  await check("A gets the answer of Ada from B", () =>
    until(
      "answer from B",
      () =>
        a.call<Array<{ author: string; text: string }>>(
          `async ({ id, agent }) => (await window.codebot.agent.readConversation(agent, id)).messages.map((m) => ({ author: m.author, text: String(m.text).slice(0, 120) }))`,
          { id: bId, agent: ada },
        ),
      (messages) =>
        messages.some(
          (message) =>
            message.author !== "user" && message.author !== "system" && message.text.includes("E2E claude reply:"),
        ),
    ),
  );
  await check("A gets live events of B (agent:event)", () =>
    until(
      "remote events",
      () => a.call<string[]>(`async () => window.__remoteEvents.map((event) => event.type)`),
      (types) => types.length > 0,
      30_000,
    ),
  );
  await check("a chat window of Ada gets her messages while the main window shows this computer", async () => {
    await a.call(
      `async ({ id, agent }) => {
        window.__scopedEvents = [];
        window.codebot.agent.onScopedEvent((scoped) => window.__scopedEvents.push(scoped));
        await window.codebot.openChatWindow({ serverId: id, agentId: agent });
        await window.codebot.servers.select("local");
        return true;
      }`,
      { id: bId, agent: ada },
    );
    await sleep(2_000);
    await a.call(`async () => { window.__scopedEvents.length = 0; return true; }`);
    await b.call(
      `async (agent) => window.codebot.agent.sendMessage({ agentId: agent, text: "what is three plus three" }, "local")`,
      ada,
    );
    const messages = await until(
      "messages of Ada in the chat window",
      () =>
        a.call<number>(
          `async (id) => window.__scopedEvents.filter((scoped) => scoped.serverId === id && scoped.event.type === "conversation").length`,
          bId,
        ),
      (count) => count > 0,
      30_000,
    );
    await a.call(`async (id) => { await window.codebot.servers.select(id); return true; }`, bId);
    return messages;
  });
  await check("A's stop request reaches B", async () => {
    try {
      await a.call(
        `async ({ id, agent }) => window.codebot.agent.interrupt({ agentId: agent, turnId: "turn-none" }, id)`,
        {
          id: bId,
          agent: ada,
        },
      );
      return "stopped";
    } catch (error) {
      const text = error instanceof Error ? error.message : String(error);
      if (text.includes("Remote server not found")) throw error;
      return `answered by B: ${text.slice(0, 120)}`;
    }
  });
  await check("A lists the threads of Ada on B", () =>
    a.call(`async ({ id, agent }) => window.codebot.agent.listTasks(agent, id)`, { id: bId, agent: ada }),
  );
  await check("A reads the queue of Ada on B", () =>
    a.call(`async ({ id, agent }) => window.codebot.agent.listQueue(agent, id)`, { id: bId, agent: ada }),
  );
  await check("A lists the routines of Ada on B", () =>
    a.call(`async ({ id, agent }) => window.codebot.agent.listRoutines(agent, id)`, { id: bId, agent: ada }),
  );
  await check("A lists the memories of Ada on B", () =>
    a.call(`async ({ id, agent }) => window.codebot.agent.listMemories(agent, id)`, { id: bId, agent: ada }),
  );
  await check("A reads the vault of B", () => a.call(`async (id) => window.codebot.vault.hostList(id)`, bId));
  await check("A lists the workflows of B", () => a.call(`async (id) => window.codebot.workflows.list(id)`, bId));
  await check("A lists the projects of B", () => a.call(`async (id) => window.codebot.projects.list(id)`, bId));
  await check("A reads the reply rule of B", () => a.call(`async (id) => window.codebot.replies.getRule(id)`, bId));
  await check("A reads the working style of B", () =>
    a.call(`async (id) => window.codebot.replies.getWorkingStyle(id)`, bId),
  );
  await check("A reads the instructions of Ada on B", () =>
    a.call(`async ({ id, agent }) => window.codebot.agent.readAgentInstructions(agent, id)`, { id: bId, agent: ada }),
  );
  await check("A reads the agent settings of Ada on B", () =>
    a.call(`async ({ id, agent }) => window.codebot.agent.getAgentAdminSettings(agent, id)`, { id: bId, agent: ada }),
  );
  await check("A starts a thread on Ada (B)", () =>
    a.call(
      `async ({ id, agent }) => window.codebot.agent.startTask({ agentId: agent, text: "side thread hello" }, id)`,
      { id: bId, agent: ada },
    ),
  );
  await check("A sees the thread of B", () =>
    until(
      "threads of B",
      () =>
        a.call<{ tasks: unknown[] }>(`async ({ id, agent }) => window.codebot.agent.listTasks(agent, id)`, {
          id: bId,
          agent: ada,
        }),
      (snapshot) => Array.isArray(snapshot.tasks) && snapshot.tasks.length > 0,
      60_000,
    ),
  );
  await sleep(3_000);
  const aLog = readFileSync(a.log, "utf8");
  const refused = aLog.split("\n").filter((line) => line.includes("Remote server not found"));
  checks.add("A's page got no 'Remote server not found' answer", refused.length === 0, refused.slice(0, 10).join("\n"));
  const passed = await checks.writeReport("remote-workspace-e2e");
  await a.steps.stop();
  await b.steps.stop();
  await service.stop();
  return passed ? 0 : 1;
}

let code = 1;
try {
  code = await main();
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  for (const child of children) {
    try {
      if (child.pid) process.kill(-child.pid, "SIGTERM");
    } catch {
      try {
        child.kill("SIGTERM");
      } catch {}
    }
  }
}
say(`RESULT: ${code === 0 ? "PASS" : "FAIL"} (${runDir})`);
process.exit(code);
