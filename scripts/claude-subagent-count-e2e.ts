import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { AGENT_PROVIDERS, type ConversationSubagent, defaultProviderModel } from "@codebot/contracts/ipc";
import { Effect } from "effect";
import type { AgentBrowserHost } from "../src/backend/agent/turn-lifecycle";
import type { AgentClient, DiagnosticOrigin } from "../src/backend/agent-client";
import type { ClaudeCliInfo } from "../src/backend/cli";
import type { AppServerNotification, AppServerRequest, RequestId, ResponseDecoder } from "../src/backend/protocol";
import { providerSync } from "../src/backend/provider-client-effects";
import type { ReadProviderHistory } from "../src/backend/provider-history";
import { standInPath, writeStandInScript } from "./stand-in-program";
import { removeTestFolder } from "./test-folder";

const OUT = resolve(import.meta.dirname, "../.codebot-build/claude-subagent-count-e2e");
const root = await mkdtemp(join(tmpdir(), "codebot-claude-subagent-count-"));
const userData = join(root, "user-data");
const home = join(root, "home");
const processLog = join(root, "claude-processes.jsonl");
const claudeExecutable = standInPath(join(root, "claude"));
const CLAUDE_MODEL = defaultProviderModel("claude");

process.env.HOME = home;
process.env.USERPROFILE = home;
process.env.CODEBOT_CLAUDE_PATH = claudeExecutable;
mkdirSync(home, { recursive: true });

const { AgentService } = await import("../src/backend/agent-service");
const { AgentStore } = await import("../src/backend/agent-store");
const { ClaudeAgentClient } = await import("../src/backend/claude-client");
const { runCauseEffect } = await import("../src/backend/effect-boundary");
const { runningSubagentCounts } = await import("../src/renderer/src/features/agents/running-subagents");
const { MailboxStore } = await import("../src/backend/mailbox-store");
const { CodeBotDatabase } = await import("../src/backend/codebot-database");

const STAND_IN_CLAUDE = `#!${process.execPath}
const fs = require("node:fs");
const { randomUUID } = require("node:crypto");
const args = process.argv.slice(2);
if (args.includes("--version")) {
  process.stdout.write("2.1.336 (Claude Code)\\n");
  process.exit(0);
}
const option = (name) => {
  const index = args.findIndex((arg) => arg === name || arg.startsWith(name + "="));
  if (index < 0) return null;
  return args[index] === name ? (args[index + 1] ?? null) : args[index].slice(name.length + 1);
};
const root = ${JSON.stringify(root)};
const resume = option("--resume");
const sessionId = resume ?? option("--session-id") ?? randomUUID();
const log = (entry) => fs.appendFileSync(${JSON.stringify(processLog)}, JSON.stringify({ pid: process.pid, ...entry }) + "\\n");
log({ event: "start", resume, sessionId });
const exit = () => {
  log({ event: "exit" });
  process.exit(0);
};
process.on("SIGTERM", exit);
const write = (message) => process.stdout.write(JSON.stringify({ ...message, session_id: sessionId, uuid: randomUUID() }) + "\\n");
const assistant = (content, parent = null) =>
  write({ type: "assistant", parent_tool_use_id: parent, message: { id: "msg_" + randomUUID(), type: "message",
    role: "assistant", model: ${JSON.stringify(CLAUDE_MODEL)}, content, stop_reason: null,
    usage: { input_tokens: 1, output_tokens: 1 } } });
const toolResult = (id, details, text) =>
  write({ type: "user", parent_tool_use_id: null, tool_use_result: details,
    message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: [{ type: "text", text }] }] } });
const result = (text) =>
  write({ type: "result", subtype: "success", is_error: false, result: text, duration_ms: 1, duration_api_ms: 1,
    num_turns: 1, total_cost_usd: 0, usage: { input_tokens: 1, output_tokens: 1 }, permission_denials: [] });
const tools = (name) => "toolu_" + sessionId.slice(0, 8) + "_" + name;
const taskOf = (name) => "a" + sessionId.slice(0, 8) + name.toLowerCase();
const live = new Map();
let clock = Date.now();
const runId = () => String(++clock);
const roster = () =>
  write({ type: "system", subtype: "background_tasks_changed", tasks: [...live].map(([name, task]) => ({
    task_id: taskOf(name), run_id: task.run, task_type: "local_agent", description: "Work " + name })) });
const started = (name, toolUseId, background) => {
  live.set(name, { run: runId(), toolUseId });
  if (background) roster();
  write({ type: "system", subtype: "task_started", task_id: taskOf(name), run_id: live.get(name).run,
    tool_use_id: toolUseId, description: "Work " + name, subagent_type: "general-purpose",
    is_backgrounded: background, spawn_depth: 1, task_type: "local_agent", prompt: "Go" });
};
const ended = (name, status, silent) => {
  const task = live.get(name);
  live.delete(name);
  const patch = { type: "system", subtype: "task_updated", task_id: taskOf(name), run_id: task.run,
    patch: { status: status === "stopped" ? "killed" : status } };
  const note = { type: "system", subtype: "task_notification", task_id: taskOf(name), run_id: task.run,
    tool_use_id: task.toolUseId, status, output_file: "", summary: "Report of " + name };
  if (!silent) {
    write(patch);
    write(note);
  }
  roster();
  return note;
};
const late = new Map();
const calls = {
  spawn: (name) => {
    assistant([{ type: "tool_use", id: tools(name), name: "Agent",
      input: { description: "Work " + name, prompt: "Go", subagent_type: "general-purpose", run_in_background: true } }]);
    started(name, tools(name), true);
    toolResult(tools(name), { isAsync: true, status: "async_launched", agentId: taskOf(name) }, "Launched.");
  },
  foreground: (name) => {
    assistant([{ type: "tool_use", id: tools(name), name: "Agent",
      input: { description: "Work " + name, prompt: "Go", subagent_type: "general-purpose" } }]);
    started(name, tools(name), false);
    const task = live.get(name);
    live.delete(name);
    write({ type: "system", subtype: "task_notification", task_id: taskOf(name), run_id: task.run,
      tool_use_id: task.toolUseId, status: "completed", output_file: "", summary: "Report of " + name });
    toolResult(tools(name), { status: "completed", agentId: taskOf(name), content: [{ type: "text", text: "Done." }] }, "Done.");
  },
  stop: (name) => {
    const id = "toolu_stop_" + randomUUID();
    assistant([{ type: "tool_use", id, name: "TaskStop", input: { task_id: taskOf(name) } }]);
    late.set(name, ended(name, "stopped"));
    toolResult(id, { message: "Stopped.", task_id: taskOf(name), task_type: "local_agent" }, "Stopped.");
  },
  resume: (name) => {
    const id = "toolu_send_" + randomUUID();
    assistant([{ type: "tool_use", id, name: "SendMessage", input: { to: taskOf(name), message: "Go on" } }]);
    started(name, id, true);
    toolResult(id, { success: true, message: "Resuming agent", resumedAgentId: taskOf(name) }, "Resuming agent");
  },
  nested: (name) =>
    write({ type: "system", subtype: "task_started", task_id: taskOf(name), run_id: runId(), tool_use_id: tools(name),
      description: "Work " + name, is_backgrounded: true, spawn_depth: 2, parent_task_id: taskOf("A"),
      task_type: "local_agent" }),
  late: (name) => write(late.get(name)),
  work: (name) => assistant([{ type: "tool_use", id: "toolu_" + randomUUID(), name: "Bash",
    input: { command: "echo again " + name } }], tools(name)),
  complete: (name) => ended(name, "completed"),
  fail: (name) => ended(name, "failed"),
  vanish: (name) => ended(name, "stopped", true),
  compact: () => write({ type: "system", subtype: "compact_boundary", compact_metadata: { trigger: "auto", pre_tokens: 1 } }),
};
const run = (line) => {
  for (const [, name, list] of line.matchAll(/(\\w+)=([A-Z,]+)/g)) for (const one of list.split(",")) calls[name]?.(one);
};
const turn = (text) => {
  log({ event: "turn", line: text });
  run(text);
  assistant([{ type: "text", text: "Done." }]);
  result("Done.");
};
const queue = root + "/outside-turn-" + process.pid;
setInterval(() => {
  if (!fs.existsSync(queue)) return;
  const line = fs.readFileSync(queue, "utf8");
  fs.unlinkSync(queue);
  if (line === "crash") process.exit(1);
  run(line);
  log({ event: "ran", line });
}, 25).unref();
let buffer = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => {
  buffer += chunk;
  let newline = buffer.indexOf("\\n");
  while (newline >= 0) {
    const line = buffer.slice(0, newline).trim();
    buffer = buffer.slice(newline + 1);
    newline = buffer.indexOf("\\n");
    if (!line) continue;
    const message = JSON.parse(line);
    if (message.type === "control_request")
      write({ type: "control_response", response: { subtype: "success", request_id: message.request_id, response: {} } });
    else if (message.type === "user") turn([...line.matchAll(/RUN:([^:]*):END/g)].at(-1)?.[1] ?? "");
  }
});
process.stdin.on("end", exit);
`;

interface ClientEvents {
  notification: [notification: AppServerNotification];
  request: [request: AppServerRequest];
  exit: [error: Error];
  diagnostic: [message: string, origin?: DiagnosticOrigin];
}

class ClaudeStandIn extends EventEmitter<ClientEvents> implements AgentClient {
  readonly provider = "claude";
  readonly contextCompaction = "native";
  readonly #real: InstanceType<typeof ClaudeAgentClient>;
  readonly readHistory: ReadProviderHistory;

  constructor(cli: ClaudeCliInfo) {
    super();
    this.#real = new ClaudeAgentClient(cli);
    this.readHistory = this.#real.readHistory;
    this.#real.on("notification", (notification) => this.emit("notification", notification));
    this.#real.on("request", (request) => this.emit("request", request));
    this.#real.on("diagnostic", (message) => this.emit("diagnostic", message));
    this.#real.on("exit", (error) => this.emit("exit", error));
  }

  get running(): boolean {
    return this.#real.running;
  }

  start(): void {
    this.#real.start();
  }

  stop() {
    return this.#real.stop();
  }

  canReleaseProcess = () => this.#real.canReleaseProcess();

  holdsBackgroundWork(threadId: string) {
    return this.#real.holdsBackgroundWork(threadId);
  }

  releaseThread(externalThreadId: string) {
    return this.#real.releaseThread(externalThreadId);
  }

  releaseIdleThreads() {
    return this.#real.releaseIdleThreads();
  }

  releaseQuietBackgroundThreads() {
    return this.#real.releaseQuietBackgroundThreads();
  }

  request<T>(method: string, params: unknown, decoder: ResponseDecoder<T>, timeoutMs?: number) {
    if (!this.#real.running) return this.#real.request(method, params, decoder, timeoutMs);
    switch (method) {
      case "account/read":
        return providerSync(() => decoder({ account: { type: "claude", email: "claude@example.com" } }));
      case "account/rateLimits/read":
        return providerSync(() => decoder({ rateLimits: null, rateLimitsByLimitId: null }));
      case "model/list":
        return providerSync(() => decoder({ data: [{ model: CLAUDE_MODEL, displayName: "Claude" }] }));
      default:
        return this.#real.request(method, params, decoder, timeoutMs);
    }
  }

  notify(): void {
    this.#real.notify();
  }

  respond(id: RequestId, result: unknown): void {
    this.#real.respond(id, result);
  }

  respondError(id: RequestId, error: Parameters<AgentClient["respondError"]>[1]): void {
    this.#real.respondError(id, error);
  }
}

const unused = () => Effect.die(new Error("Not used by this check."));
const browser: AgentBrowserHost = {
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

async function waitFor<T>(
  label: string,
  read: () => T | null | undefined | false | Promise<T | null | undefined | false>,
  timeoutMs = 20_000,
): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const value = await read();
    if (value) return value;
    if (Date.now() > deadline) throw new Error(`Timed out waiting for ${label}.`);
    await new Promise((done) => setTimeout(done, 25));
  }
}

interface ProcessEntry {
  pid: number;
  event: "start" | "exit" | "ran" | "turn";
  resume?: string | null;
  sessionId?: string;
  line?: string;
}
function entries(): ProcessEntry[] {
  try {
    return readFileSync(processLog, "utf8")
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line));
  } catch {
    return [];
  }
}

interface Step {
  name: string;
  expected: number;
  shown: number;
  cards: string[];
  passed: boolean;
}
const report: { steps: Step[]; passed: boolean; error?: string } = { steps: [], passed: false };

function openApp() {
  const database = new CodeBotDatabase(userData);
  const store = new AgentStore(userData, home, database);
  const mailbox = new MailboxStore(userData, store.sharedRoot, store.database);
  const agents = new AgentService({
    store,
    mailbox,
    browser,
    preferredProvider: "claude",
    offProviders: AGENT_PROVIDERS.filter((provider) => provider !== "claude"),
    clientFactory: (_provider, cli) => new ClaudeStandIn(cli),
  });
  const close = async (edit?: (database: InstanceType<typeof CodeBotDatabase>) => void) => {
    await runCauseEffect(agents.stop()).catch(() => {});
    edit?.(database);
    database.close();
  };
  return { agents, database, mailbox, close };
}

await writeStandInScript(claudeExecutable, STAND_IN_CLAUDE);
let app = openApp();
let agentId = "";

async function cards(): Promise<ConversationSubagent[][]> {
  const { messages } = await runCauseEffect(app.agents.readConversation(agentId));
  return messages.flatMap((message) => (message.subagents ? [message.subagents] : []));
}

function shownCount(lists: ConversationSubagent[][]): number {
  const turns = app.agents.getRuntimeSnapshot().subagentTurns ?? [];
  return (
    runningSubagentCounts(
      {
        subagentTurns: Object.fromEntries(turns.map((turn) => [turn.agentId, turn.turnId])),
        reported: Object.fromEntries(
          turns.flatMap(({ agentId: id, running }) => (running === undefined ? [] : [[id, running]])),
        ),
        reportedThreads: {},
        activeTurns: {},
        backgroundWork: {},
        lists: () => lists,
        tasks: () => [],
      },
      [agentId],
    )[agentId] ?? 0
  );
}

const idle = (id = agentId) =>
  !app.agents.listQueue(id).deliveries.some((delivery) => ["queued", "starting", "running"].includes(delivery.status));

async function send(line: string): Promise<void> {
  await runCauseEffect(app.agents.sendMessage({ agentId, text: `RUN:${line}:END` }));
  await waitFor(`the turn "${line}" to end`, () => idle());
  findProcess();
}

let standInPid = 0;
function findProcess(): void {
  standInPid = entries().findLast((entry) => entry.event === "turn")?.pid ?? 0;
}

async function outsideTurn(line: string): Promise<void> {
  const before = entries().filter((entry) => entry.event === "ran").length;
  writeFileSync(join(root, `outside-turn-${standInPid}`), line);
  await waitFor(`"${line}" to run`, () => entries().filter((entry) => entry.event === "ran").length > before);
}

async function step(name: string, expected: number, check: (lists: ConversationSubagent[][]) => boolean = () => true) {
  let lists = await cards();
  const matches = () => shownCount(lists) === expected && check(lists);
  await waitFor(
    name,
    async () => {
      lists = await cards();
      return matches();
    },
    4_000,
  ).catch(() => {});
  report.steps.push({
    name,
    expected,
    shown: shownCount(lists),
    cards: lists.map((list) => list.map(({ title, status }) => `${title} ${status}`).join(", ")),
    passed: matches(),
  });
}

const status = (lists: ConversationSubagent[][], title: string) =>
  lists.flat().filter((subagent) => subagent.title === `Work ${title}`);
const only = (lists: ConversationSubagent[][], title: string, expected: string) =>
  status(lists, title)
    .map((subagent) => subagent.status)
    .join() === expected;

try {
  await runCauseEffect(app.agents.initialize());
  const agent = await runCauseEffect(
    app.agents.createAgent({
      name: "Subagent count",
      description: "Checks the number of running subagents.",
      avatarSeed: "subagent-count",
      avatarHue: null,
      initialMessage: "RUN:spawn=A,B,C,D foreground=F:END",
      provider: "claude",
      model: CLAUDE_MODEL,
    }),
  );
  agentId = agent.id;
  await waitFor("the first turn to start", () => entries().some((entry) => entry.event === "turn"));
  await waitFor("the first turn to end", () => idle());
  findProcess();
  await step("4 fresh background subagents after their turn, 1 finished in the turn", 4, (lists) =>
    only(lists, "F", "completed"),
  );
  await send("stop=A,B,C,D nested=N");
  await step("all 4 stopped", 0, (lists) => only(lists, "A", "stopped"));
  await send("resume=A,B,C,D spawn=E late=A");
  await step("1 fresh and 4 resumed", 5, (lists) => only(lists, "A", "running") && only(lists, "E", "running"));
  await send("");
  await step("a later user turn", 5);
  await send("compact=X");
  await step("a compaction", 5);
  await outsideTurn("work=A");
  await step("new work shows in the card of the resumed subagent", 5, (lists) =>
    status(lists, "A").some((subagent) => subagent.steps.some((one) => one.text === "echo again A")),
  );
  await outsideTurn("complete=A fail=B");
  await step(
    "1 resumed finished and 1 failed outside a turn",
    3,
    (lists) => only(lists, "A", "completed") && only(lists, "B", "failed"),
  );
  await outsideTurn("vanish=C");
  await step("a subagent that ends with no end message", 2, (lists) => only(lists, "C", "stopped"));
  await send("resume=F,A complete=F");
  await step(
    "a finished subagent runs again",
    3,
    (lists) => only(lists, "A", "running") && only(lists, "F", "completed"),
  );
  const thread = await runCauseEffect(app.agents.startTask({ agentId, text: "RUN:spawn=T,U stop=T resume=T:END" }));
  assert.ok(thread);
  await waitFor("the thread turn", () => entries().some((entry) => entry.line?.startsWith("spawn=T")));
  await step("2 more in a thread", 5);
  const lists = await cards();
  await step("a chat page without the cards", 5, () => shownCount([]) === shownCount(lists));
  const crashed = standInPid;
  writeFileSync(join(root, `outside-turn-${crashed}`), "crash");
  await step("the Claude process of the main chat exits", 2, (now) => only(now, "A", "stopped"));
  await waitFor("the queue to be idle", () => idle());
  await send("resume=A,B");
  assert.notEqual(standInPid, crashed, "The chat still uses the process that exited.");
  await step("resumed in a new Claude process", 4, (now) => only(now, "A", "running"));
  await app.close((database) => {
    const rows = database.connection
      .prepare("SELECT message_id, message_json FROM projection_thread_messages WHERE message_json LIKE ?")
      .all('%"Work D"%');
    for (const row of rows)
      database.connection
        .prepare("UPDATE projection_thread_messages SET message_json = ? WHERE message_id = ?")
        .run(String(row.message_json).replace(/,"taskId":"[^"]*d"/u, ""), String(row.message_id));
  });

  app = openApp();
  await runCauseEffect(app.agents.initialize());
  await step("the app restarts", 0, (now) => only(now, "A", "stopped"));
  const beforeRestart = standInPid;
  await send("resume=A,D spawn=G");
  assert.notEqual(standInPid, beforeRestart, "The chat still uses the process from before the app restart.");
  await step(
    "2 resumed and 1 fresh after the app restart",
    3,
    (now) => only(now, "A", "running") && only(now, "D", "running"),
  );
  await outsideTurn("work=A");
  await step("the card shows the work after the app restart", 3, (now) =>
    status(now, "A").some((subagent) => subagent.steps.filter((one) => one.text === "echo again A").length === 2),
  );
  await outsideTurn("complete=A,D,G");
  await step("all finished", 0, (now) => now.flat().every((subagent) => subagent.status !== "running"));
  report.passed = report.steps.every((entry) => entry.passed);
} catch (error) {
  report.error = error instanceof Error ? (error.stack ?? error.message) : String(error);
} finally {
  await app.close();
  mkdirSync(OUT, { recursive: true });
  writeFileSync(join(OUT, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
  await removeTestFolder(root);
  for (const { name, expected, shown, passed } of report.steps)
    process.stdout.write(`${passed ? "PASS" : "FAIL"} ${name}: expected ${expected}, shown ${shown}\n`);
  process.stdout.write(`${report.passed ? "PASS" : "FAIL"} ${join(OUT, "report.json")}\n`);
  if (report.error) process.stdout.write(`${report.error}\n`);
  if (!report.passed) process.exitCode = 1;
}
