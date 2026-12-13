import assert from "node:assert/strict";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, relative, resolve } from "node:path";
import { AGENT_PROVIDERS, DEFAULT_PROJECT_SCAFFOLD, type ProjectDetail } from "@codebot/contracts/ipc";
import { plugin } from "bun";
import { Effect } from "effect";
import type { AgentBrowserHost } from "../src/backend/agent/turn-lifecycle";

plugin({
  name: "project-scaffold-e2e-electron-boundary",
  setup(build) {
    class Inert {}
    build.module("electron", () => ({
      loader: "object",
      exports: {
        app: { getPath: () => tmpdir(), getVersion: () => "0.0.0-e2e", isPackaged: false, on: () => undefined },
        BrowserWindow: Object.assign(class extends Inert {}, { getAllWindows: () => [] }),
        MessageChannelMain: class extends Inert {},
        Notification: Object.assign(class extends Inert {}, { isSupported: () => false }),
        clipboard: {},
        dialog: {},
        ipcMain: { handle: () => undefined, removeHandler: () => undefined, on: () => undefined },
        nativeImage: {},
        net: {},
        powerMonitor: { on: () => undefined },
        safeStorage: { isEncryptionAvailable: () => false },
        screen: {},
        session: {},
        shell: { openExternal: async () => undefined },
        systemPreferences: {},
        webContents: { getAllWebContents: () => [] },
      },
    }));
  },
});

const REPO = resolve(import.meta.dirname, "..");
const TEMPLATE = join(REPO, "resources", "project-template");
const OUT = join(REPO, ".codebot-build", "project-scaffold-e2e");
const LEFT_OUT_SKILLS = ["prompt-improver", "ste", "theme-factory", "ui-ux-pro-max"];
const root = await mkdtemp(join(tmpdir(), "codebot-project-scaffold-"));
const userData = join(root, "user-data");
const home = join(root, "home");
const repos = join(root, "repos");
const bin = join(root, "bin");
const fakeLog = join(root, "codex.jsonl");

process.env.HOME = home;
process.env.USERPROFILE = home;
process.env.CODEX_HOME = join(home, ".codex");
for (const folder of [home, repos, bin]) mkdirSync(folder, { recursive: true });

const FAKE_CODEX = `
const { appendFileSync } = require("node:fs");
if (process.argv.includes("--version")) {
  process.stdout.write("codex-cli 0.160.1\\n");
  process.exit(0);
}
const LOG = ${JSON.stringify(fakeLog)};
const config = { config: { mcp_servers: {} }, layers: [{ name: { type: "user", file: "/fake/.codex/config.toml", profile: null }, version: "1", config: { mcp_servers: {} } }] };
let buffer = "";
let threads = 0;
let turns = 0;
process.stdout.on("error", (error) => {
  if (error.code === "EPIPE") process.exit(0);
  throw error;
});
const log = (entry) => appendFileSync(LOG, JSON.stringify(entry) + "\\n");
const write = (message) => process.stdout.write(JSON.stringify(message) + "\\n");
const answer = (message) => {
  const params = message.params || {};
  switch (message.method) {
    case "initialize": return write({ id: message.id, result: {} });
    case "account/read": return write({ id: message.id, result: { account: { type: "chatgpt", email: "codex@example.com" } } });
    case "account/rateLimits/read": return write({ id: message.id, result: { rateLimits: { limitId: "codex", primary: null, secondary: null }, rateLimitsByLimitId: null } });
    case "model/list": return write({ id: message.id, result: { data: [{ model: "gpt-6-luna", displayName: "GPT-6 Luna" }] } });
    case "plugin/list": return write({ id: message.id, result: { marketplaces: [] } });
    case "config/read": return write({ id: message.id, result: config });
    case "config/batchWrite": return write({ id: message.id, result: {} });
    case "thread/start":
      log({ method: "thread/start", params });
      return write({ id: message.id, result: { thread: { id: "thread-" + process.pid + "-" + (++threads), turns: [] } } });
    case "thread/resume":
      return write({ id: message.id, result: { thread: { id: params.threadId, turns: [] } } });
    case "thread/unsubscribe": return write({ id: message.id, result: { status: "Unsubscribed" } });
    case "thread/name/set": return write({ id: message.id, result: {} });
    case "thread/turns/list":
    case "thread/items/list": return write({ id: message.id, result: { data: [], nextCursor: null } });
    case "thread/read": return write({ id: message.id, result: { thread: { id: params.threadId, turns: [] } } });
    case "turn/start": {
      const turnId = "turn-" + process.pid + "-" + (++turns);
      const text = (params.input || []).map((item) => item.text || "").join("\\n");
      log({ method: "turn/start", turnId, text, params });
      write({ id: message.id, result: { turn: { id: turnId, status: "inProgress", items: [] } } });
      write({ method: "turn/started", params: { threadId: params.threadId, turn: { id: turnId } } });
      return setTimeout(() => {
        const item = { type: "agentMessage", id: "message-" + turnId, text: "Done.", phase: "final_answer" };
        write({ method: "item/completed", params: { threadId: params.threadId, turnId, item } });
        write({ method: "turn/completed", params: { threadId: params.threadId, turn: { id: turnId, status: "completed" } } });
      }, 20);
    }
    case "turn/interrupt": {
      write({ id: message.id, result: {} });
      return write({ method: "turn/completed", params: { threadId: params.threadId, turn: { id: params.turnId, status: "interrupted" } } });
    }
    default:
      return write({ id: message.id, error: { code: -32601, message: "Method not found: " + message.method } });
  }
};
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => {
  buffer += chunk;
  let newline = buffer.indexOf("\\n");
  while (newline >= 0) {
    const line = buffer.slice(0, newline);
    buffer = buffer.slice(newline + 1);
    if (line) {
      const message = JSON.parse(line);
      if (message.method && message.id !== undefined) answer(message);
    }
    newline = buffer.indexOf("\\n");
  }
});
`;

async function installFakeCodex(): Promise<string> {
  await writeFile(join(bin, "stand-in.cjs"), FAKE_CODEX);
  if (process.platform === "win32") {
    const wrapper = join(bin, "codex.cmd");
    await writeFile(wrapper, `@"${process.execPath}" "%~dp0stand-in.cjs" %*\r\n`);
    return wrapper;
  }
  const wrapper = join(bin, "codex");
  await writeFile(wrapper, `#!/bin/sh\nexec "${process.execPath}" "${join(bin, "stand-in.cjs")}" "$@"\n`, {
    mode: 0o755,
  });
  return wrapper;
}

process.env.CODEBOT_CODEX_PATH = await installFakeCodex();

const { AgentService } = await import("../src/backend/agent-service");
const { AgentStore } = await import("../src/backend/agent-store");
const { runCauseEffect } = await import("../src/backend/effect-boundary");
const { MailboxStore } = await import("../src/backend/mailbox-store");
const { CodeBotDatabase } = await import("../src/backend/codebot-database");
const { SidebarLayoutStore } = await import("../src/backend/sidebar-layout-store");
const { ProjectService } = await import("../src/backend/projects/project-service");
const { copyProjectTemplate, setProjectScaffoldSource } = await import("../src/backend/projects/project-scaffold");
const { createProjectScaffoldPreferenceStore, PROJECT_SCAFFOLD_PREFERENCE_FILE, projectScaffoldControl } = await import(
  "../src/main/project-scaffold-preference-store"
);

interface Check {
  name: string;
  passed: boolean;
  detail?: string;
}

const report: { passed: boolean; checks: Check[]; unverified: string[]; error?: string } = {
  passed: false,
  checks: [],
  unverified: [
    "A real provider. A stand-in Codex app-server answers each turn.",
    "The settings screen. This check drives the engine, the project service and the setting store.",
    "The packaged app. The check reads the template from resources/project-template.",
  ],
};

function pass(name: string, condition: boolean, detail?: unknown) {
  const text = detail === undefined ? undefined : typeof detail === "string" ? detail : JSON.stringify(detail);
  report.checks.push({ name, passed: condition, ...(text === undefined ? {} : { detail: text.slice(0, 600) }) });
  assert.ok(condition, text ? `${name}: ${text}` : name);
}

async function waitFor(label: string, ready: () => boolean, timeoutMs = 30_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!ready()) {
    if (Date.now() > deadline) throw new Error(`Timed out waiting for ${label}.`);
    await new Promise((done) => setTimeout(done, 25));
  }
}

function filesIn(folder: string): string[] {
  if (!existsSync(folder)) return [];
  return readdirSync(folder, { recursive: true, withFileTypes: true })
    .filter((entry) => entry.isFile())
    .map((entry) => relative(folder, join(entry.parentPath, entry.name)))
    .sort();
}

function sameFiles(from: string, to: string, files: readonly string[]): boolean {
  return files.every((file) => readFileSync(join(from, file)).equals(readFileSync(join(to, file))));
}

interface TurnEntry {
  method: string;
  text?: string;
  params: { cwd?: string };
}

function turns(): TurnEntry[] {
  if (!existsSync(fakeLog)) return [];
  return readFileSync(fakeLog, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line): TurnEntry => JSON.parse(line))
    .filter((entry) => entry.method === "turn/start");
}

const unused = () => Effect.die(new Error("Not used by this check."));
const agentBrowser: AgentBrowserHost = {
  listTabs: () => [],
  toolCanUseTab: () => false,
  beginTakeover: unused,
  endTakeover: () => {},
  userControlTabFor: () => null,
  awaitUserControlRelease: unused,
  resolveUploadTarget: unused,
  handleDynamicTool: unused,
  onChanged: () => () => {},
  onControlChanged: () => () => {},
  onDocumentChanged: () => () => {},
  clearControls: () => {},
  endControl: () => {},
  close: () => Effect.void,
  clearAgentSession: () => Effect.void,
  shareTab: () => undefined,
  unshareThread: () => undefined,
  agentTab: () => null,
};

async function makeRepo(name: string, files: Record<string, string> = {}): Promise<string> {
  const path = join(repos, name);
  mkdirSync(path, { recursive: true });
  writeFileSync(join(path, "README.md"), `# ${name}\n`);
  for (const [file, text] of Object.entries(files)) {
    mkdirSync(join(path, file, ".."), { recursive: true });
    writeFileSync(join(path, file), text);
  }
  return realpath(path);
}

const database = new CodeBotDatabase(userData);
const store = new AgentStore(userData, home, database);
const mailbox = new MailboxStore(userData, store.sharedRoot, store.database);
const sidebar = new SidebarLayoutStore(join(userData, "sidebar-layout.json"));
const agents = new AgentService({
  store,
  mailbox,
  browser: agentBrowser,
  sidebarLayout: sidebar,
  preferredProvider: "codex",
  offProviders: AGENT_PROVIDERS.filter((provider) => provider !== "codex"),
  timezone: () => "UTC",
});
const sender = { id: "e2e-reader", name: "Reader" };
let projects!: InstanceType<typeof ProjectService>;
const run = <A>(effect: Effect.Effect<A, { readonly cause: unknown }>) => runCauseEffect(effect);
const settle = (folder: string, target: "project" | "agent-folder" = "project") =>
  Effect.runPromise(copyProjectTemplate(folder, target));

async function createProject(name: string, mainFolder: string): Promise<ProjectDetail> {
  const detail = await run(
    projects.create({ name, mainFolder, agents: [{ name: `${name} agent`, role: "Builder" }] }, "owner-1"),
  );
  await settle(mainFolder);
  return detail;
}

async function chatOnce(detail: ProjectDetail, text: string): Promise<TurnEntry> {
  const agent = detail.agents[0];
  assert.ok(agent, "The project has no agent.");
  const before = turns().length;
  const chat = await run(projects.startChat({ projectId: detail.project.id, agentId: agent.id, text }, sender));
  await waitFor(`the chat "${text}" to end`, () => {
    const state = projects.getChat({ agentId: chat.agentId, taskId: chat.taskId }).state;
    return turns().length > before && state === "idle";
  });
  const turn = turns().find((entry, index) => index >= before && entry.text?.includes(text));
  assert.ok(turn, `No turn for "${text}".`);
  return turn;
}

try {
  const preferenceFile = join(userData, PROJECT_SCAFFOLD_PREFERENCE_FILE);
  mkdirSync(userData, { recursive: true });
  const scaffoldStore = createProjectScaffoldPreferenceStore(preferenceFile);
  await run(scaffoldStore.load());
  const scaffold = projectScaffoldControl(scaffoldStore);
  pass(
    "A new host has the template copy and the file map on, with the built-in template",
    JSON.stringify(scaffold.get()) === JSON.stringify({ templateCopy: true, templateFolder: "", fileMap: true }) &&
      JSON.stringify(DEFAULT_PROJECT_SCAFFOLD) === JSON.stringify(scaffold.get()) &&
      !existsSync(preferenceFile),
    scaffold.get(),
  );
  setProjectScaffoldSource({ settings: () => scaffold.get(), bundledTemplate: TEMPLATE });

  const templateFiles = filesIn(TEMPLATE);
  const skills = readdirSync(join(TEMPLATE, ".claude", "skills"));
  pass(
    "The built-in template has CLAUDE.md, 33 skills each with a license file, and none of the left-out skills",
    templateFiles.includes("CLAUDE.md") &&
      skills.length === 33 &&
      skills.every((skill) =>
        readdirSync(join(TEMPLATE, ".claude", "skills", skill)).some((file) => /^LICEN[CS]E/i.test(file)),
      ) &&
      LEFT_OUT_SKILLS.every((skill) => !skills.includes(skill)) &&
      LEFT_OUT_SKILLS.every(
        (skill) =>
          !readFileSync(join(TEMPLATE, ".claude", "collected", "inventory.json"), "utf8").includes(
            `.claude/skills/${skill}/`,
          ),
      ),
    { skills: skills.length },
  );

  await run(sidebar.initialize());
  await run(agents.initialize());
  projects = new ProjectService({
    database,
    agents,
    readerId: () => sender.id,
    isProtectedFolder: async () => false,
  });
  await run(projects.start());

  const shop = await makeRepo("shop", {
    "package.json": JSON.stringify({ name: "shop", description: "A small web shop" }),
    "src/cart.ts": "/** Holds the items that a buyer picked. */\nexport function cart() {}\n",
  });
  const shopProject = await createProject("Shop", shop);
  pass(
    "A new project gets the whole template in its main folder, byte for byte",
    sameFiles(TEMPLATE, shop, templateFiles) &&
      filesIn(join(shop, ".claude")).length === templateFiles.filter((file) => file.startsWith(".claude")).length,
    { copied: filesIn(join(shop, ".claude")).length },
  );

  const ownInstructions = await makeRepo("own-instructions", { "CLAUDE.md": "# My own rules\n" });
  await createProject("Own instructions", ownInstructions);
  pass(
    "A folder with its own CLAUDE.md keeps it unchanged and gets no .claude folder",
    readFileSync(join(ownInstructions, "CLAUDE.md"), "utf8") === "# My own rules\n" &&
      !existsSync(join(ownInstructions, ".claude")),
  );

  const userMap = "# My file notes\n\nI wrote this file.\n";
  const ownClaude = await makeRepo("own-claude", {
    ".claude/settings.json": '{ "mine": true }\n',
    ".claude/docs/file-map.md": userMap,
    "src/app.ts": "export const app = 1;\n",
  });
  const ownClaudeProject = await createProject("Own claude", ownClaude);
  pass(
    "A folder with its own .claude folder keeps it unchanged and gets no CLAUDE.md",
    readFileSync(join(ownClaude, ".claude", "settings.json"), "utf8") === '{ "mine": true }\n' &&
      !existsSync(join(ownClaude, "CLAUDE.md")) &&
      filesIn(join(ownClaude, ".claude")).length === 2,
  );

  const ownFile = await makeRepo("own-file", { ".claude": "not a folder\n" });
  await createProject("Own file", ownFile);
  pass(
    "A folder where .claude is a file keeps that file and gets no CLAUDE.md",
    readFileSync(join(ownFile, ".claude"), "utf8") === "not a folder\n" && !existsSync(join(ownFile, "CLAUDE.md")),
  );

  const docs = await makeRepo("shop-docs");
  writeFileSync(join(docs, "index.md"), "# Docs\n");
  await run(projects.addFolder({ projectId: shopProject.project.id, path: docs }));
  await settle(docs);
  pass("A folder added to a project gets the template too", sameFiles(TEMPLATE, docs, templateFiles));

  const firstTurn = await chatOnce(shopProject, "List the cart code");
  const map = readFileSync(join(shop, ".claude", "docs", "file-map.md"), "utf8");
  pass(
    "A chat start writes the file map in the project folder, with the files and their descriptions",
    map.startsWith("# File map\n\nCodeBot writes this file.") &&
      map.includes("`src/`") &&
      map.includes("Holds the items that a buyer picked.") &&
      map.includes("shop: A small web shop"),
    map.slice(0, 400),
  );
  pass(
    "The first turn tells the agent where the file map is",
    firstTurn.text?.includes(
      `A short file map of this folder is in ${join(shop, ".claude", "docs", "file-map.md")}`,
    ) === true,
    firstTurn.text?.slice(0, 600),
  );
  pass(
    "A chat start leaves the copied CLAUDE.md as it was",
    readFileSync(join(shop, "CLAUDE.md")).equals(readFileSync(join(TEMPLATE, "CLAUDE.md"))),
  );

  const ownClaudeTurn = await chatOnce(ownClaudeProject, "Read the app code");
  pass(
    "A file-map.md that the user wrote is never replaced, and the agent gets no file map note for it",
    readFileSync(join(ownClaude, ".claude", "docs", "file-map.md"), "utf8") === userMap &&
      ownClaudeTurn.text?.includes("A short file map of this folder") === false,
    ownClaudeTurn.text?.slice(0, 300),
  );

  const solo = await run(
    agents.createAgent({
      name: "Solo",
      description: "An agent that is not in a project.",
      avatarSeed: "solo",
      avatarHue: null,
      provider: "codex",
      model: "gpt-6-luna",
      initialMessage: "Hello.",
    }),
  );
  await settle(solo.workspacePath, "agent-folder");
  const soloFiles = filesIn(join(solo.workspacePath, ".claude"));
  pass(
    "A new agent that is not in a project gets only the .claude folder in its own folder",
    soloFiles.length === templateFiles.filter((file) => file.startsWith(".claude")).length &&
      !existsSync(join(solo.workspacePath, "CLAUDE.md")),
    { files: soloFiles.length },
  );

  await run(scaffold.set({ templateCopy: false, templateFolder: "", fileMap: false }));
  const off = await makeRepo("switched-off", { "src/main.ts": "export const main = 1;\n" });
  const offProject = await createProject("Switched off", off);
  const offTurn = await chatOnce(offProject, "Look at main");
  pass(
    "With both switches off, a new project gets no template and no file map",
    !existsSync(join(off, "CLAUDE.md")) &&
      !existsSync(join(off, ".claude")) &&
      offTurn.text?.includes("A short file map of this folder") === false,
  );
  const saved = JSON.parse(readFileSync(preferenceFile, "utf8"));
  pass(
    "The host saves the switches in its preference file",
    saved.version === 1 && saved.templateCopy === false && saved.fileMap === false,
    saved,
  );

  const badFolder = await run(
    Effect.result(scaffold.set({ templateCopy: true, templateFolder: home, fileMap: true })).pipe(
      Effect.map((result) => result._tag),
    ),
  );
  pass(
    "The host refuses the home folder as a template folder, so ~/.claude is never copied into a project",
    badFolder === "Failure" && scaffold.get().templateFolder === "",
    badFolder,
  );

  report.passed = true;
} catch (error) {
  report.error = error instanceof Error ? (error.stack ?? error.message) : String(error);
  process.exitCode = 1;
} finally {
  projects?.stop();
  await runCauseEffect(agents.stop()).catch(() => {});
  database.close();
  mkdirSync(OUT, { recursive: true });
  writeFileSync(join(OUT, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
  await rm(root, { recursive: true, force: true }).catch(() => {});
  process.stdout.write(`${report.passed ? "PASS" : "FAIL"} ${join(OUT, "report.json")}\n`);
  if (report.error) process.stdout.write(`${report.error}\n`);
}
