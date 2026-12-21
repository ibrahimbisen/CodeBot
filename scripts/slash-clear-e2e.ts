import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { agentProviderDescriptor } from "@codebot/contracts/agent-providers";
import {
  AGENT_PROVIDERS,
  type ConversationMessage,
  defaultProviderModel,
  isContextResetMarker,
} from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { Effect } from "effect";
import type { AgentBrowserHost } from "../src/backend/agent/turn-lifecycle";
import type { AgentClient, DiagnosticOrigin } from "../src/backend/agent-client";
import type { ClaudeCliInfo } from "../src/backend/cli";
import type { AppServerNotification, AppServerRequest, RequestId, ResponseDecoder } from "../src/backend/protocol";
import { providerSync } from "../src/backend/provider-client-effects";
import type { ReadProviderHistory } from "../src/backend/provider-history";
import { standInPath, writeStandInScript } from "./stand-in-program";
import { removeTestFolder } from "./test-folder";

const OUT = resolve(import.meta.dirname, "../.codebot-build/slash-clear-e2e");
const root = await mkdtemp(join(tmpdir(), "codebot-slash-clear-"));
const home = join(root, "home");
const messageLog = join(root, "claude-messages.jsonl");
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
const { MailboxStore } = await import("../src/backend/mailbox-store");
const { CodeBotDatabase } = await import("../src/backend/codebot-database");

const STAND_IN_CLAUDE = `#!${process.execPath}
const fs = require("node:fs");
const { randomUUID } = require("node:crypto");
const args = process.argv.slice(2);
if (args.includes("--version")) {
  process.stdout.write("2.1.900 (Claude Code)\\n");
  process.exit(0);
}
const option = (name) => {
  const index = args.findIndex((arg) => arg === name || arg.startsWith(name + "="));
  if (index < 0) return null;
  return args[index] === name ? (args[index + 1] ?? null) : args[index].slice(name.length + 1);
};
const resume = option("--resume");
let sessionId = resume ?? option("--session-id") ?? randomUUID();
const write = (message) => process.stdout.write(JSON.stringify(message) + "\\n");
const usage = { input_tokens: 10, cache_read_input_tokens: 100, output_tokens: 20 };
const result = (text, turns) =>
  write({ type: "result", subtype: "success", is_error: false, result: text, session_id: sessionId, uuid: randomUUID(),
    duration_ms: 1, duration_api_ms: turns ? 1 : 0, num_turns: turns, total_cost_usd: 0, usage, permission_denials: [] });
const turn = (message) => {
  const content = message.message?.content;
  const blocks = typeof content === "string" ? [content]
    : Array.isArray(content) ? content.filter((block) => block.type === "text").map((block) => block.text) : [];
  fs.appendFileSync(${JSON.stringify(messageLog)}, JSON.stringify({ pid: process.pid, resume, sessionId, blocks }) + "\\n");
  const typed = blocks.map((block) => block.trim()).filter((block) => block.startsWith("/"));
  if (typed.includes("/clear")) {
    const old = sessionId;
    sessionId = randomUUID();
    write({ type: "conversation_reset", new_conversation_id: randomUUID(), trigger: "clear", session_id: old, uuid: randomUUID() });
    result("", 0);
    return;
  }
  if (typed.includes("/quiet")) {
    result("", 0);
    return;
  }
  write({ type: "assistant", message: { id: "msg_" + randomUUID(), type: "message", role: "assistant",
    model: ${JSON.stringify(CLAUDE_MODEL)}, content: [{ type: "text", text: "Done." }], stop_reason: null, usage },
    parent_tool_use_id: null, session_id: sessionId, uuid: randomUUID() });
  result("Done.", 1);
};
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
    else if (message.type === "user") turn(message);
  }
});
process.stdin.on("end", () => process.exit(0));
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

  get turnContext(): boolean {
    return this.#real.turnContext;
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

  releaseThread(externalThreadId: string, resumes?: boolean) {
    return this.#real.releaseThread(externalThreadId, resumes);
  }

  releaseIdleThreads() {
    return this.#real.releaseIdleThreads();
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

interface LoggedMessage {
  pid: number;
  resume: string | null;
  sessionId: string;
  blocks: string[];
}

interface ChatReport {
  chat: "main" | "thread";
  clearDeliveries: number;
  clearReachedClaude: boolean;
  markers: number;
  messagesKept: number;
  sessionBefore: string;
  sessionAfter: string;
  resumedAfter: boolean;
  errorAfter: string | null;
}

const report: {
  chats: ChatReport[];
  newThreadClear?: string;
  quietCommandError?: string | null;
  passed: boolean;
  error?: string;
} = { chats: [], passed: false };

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

async function waitFor<T>(label: string, read: () => T | null | undefined | false, timeoutMs = 20_000): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const value = read();
    if (value) return value;
    if (Date.now() > deadline) throw new Error(`Timed out waiting for ${label}.`);
    await new Promise((done) => setTimeout(done, 25));
  }
}

function logged(): LoggedMessage[] {
  try {
    return readFileSync(messageLog, "utf8")
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line));
  } catch {
    return [];
  }
}

const typedCommand = (message: LoggedMessage, command: string) =>
  message.blocks.some((block) => block.trim() === command);

await writeStandInScript(claudeExecutable, STAND_IN_CLAUDE);

const userData = join(root, "user-data");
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

const idle = (agentId: string) =>
  !agents.listQueue(agentId).deliveries.some((delivery) => ["queued", "starting", "running"].includes(delivery.status));

async function answered(agentId: string, deliveryId: string, label: string): Promise<string | null> {
  const status = await waitFor(`${label} to end`, () => {
    const value = mailbox.getDelivery(deliveryId)?.delivery.status;
    return value === "completed" || value === "failed" || value === "interrupted" ? value : null;
  });
  await waitFor(`${label} to leave the queue`, () => idle(agentId));
  return status === "completed" ? null : (mailbox.getDelivery(deliveryId)?.delivery.error ?? status);
}

async function send(agentId: string, text: string, taskId?: string) {
  const before = logged().length;
  const receipt = await runCauseEffect(
    agents.sendMessage({ agentId, text, clientMessageId: crypto.randomUUID(), ...(taskId ? { taskId } : {}) }),
  );
  const deliveryId = receipt.deliveries[0]?.id;
  const error = deliveryId ? await answered(agentId, deliveryId, text) : null;
  return { receipt, error, sent: logged().slice(before) };
}

async function checkChat(
  chat: "main" | "thread",
  agentId: string,
  read: () => Promise<readonly ConversationMessage[]>,
  taskId?: string,
) {
  const first = await send(agentId, "Say one word.", taskId);
  assert.equal(first.error, null, `${chat}: the first message fails: ${first.error}`);
  const sessionBefore = (await waitFor(`${chat}: first message reaches Claude`, () => logged().at(-1))).sessionId;
  const shownBefore = (await read()).filter((message) => message.author === "user" || message.author === "assistant");
  const clear = await send(agentId, "/clear", taskId);
  const markers = (await read()).filter(isContextResetMarker);
  const after = await send(agentId, "Say another word.", taskId);
  const reached = await waitFor(`${chat}: the next message reaches Claude`, () => after.sent.at(-1) ?? logged().at(-1));
  const keptIds = new Set((await read()).map((message) => message.id));
  const entry: ChatReport = {
    chat,
    clearDeliveries: clear.receipt.deliveries.length,
    clearReachedClaude: logged().some((message) => typedCommand(message, "/clear")),
    markers: markers.length,
    messagesKept: shownBefore.filter((message) => keptIds.has(message.id)).length,
    sessionBefore,
    sessionAfter: reached.sessionId,
    resumedAfter: reached.resume === sessionBefore,
    errorAfter: after.error,
  };
  report.chats.push(entry);
  assert.equal(entry.clearReachedClaude, false, `${chat}: "/clear" went to Claude as a message`);
  assert.equal(entry.clearDeliveries, 0, `${chat}: "/clear" made a delivery`);
  assert.equal(entry.markers, 1, `${chat}: the chat shows no "Context cleared" divider`);
  assert.equal(clear.receipt.messageId, markers[0]?.id, `${chat}: the receipt does not name the divider`);
  assert.equal(entry.messagesKept, shownBefore.length, `${chat}: the old messages are gone`);
  assert.equal(entry.errorAfter, null, `${chat}: the message after "/clear" fails: ${entry.errorAfter}`);
  assert.notEqual(entry.sessionAfter, sessionBefore, `${chat}: the message after "/clear" uses the old session`);
  assert.equal(entry.resumedAfter, false, `${chat}: the message after "/clear" resumes the old session`);
}

try {
  await runCauseEffect(agents.initialize());
  const agent = await runCauseEffect(
    agents.createAgent({
      name: "Clear check",
      description: "Checks that /clear starts a new context.",
      avatarSeed: "slash-clear",
      avatarHue: null,
      initialMessage: "Hello.",
      provider: "claude",
      model: CLAUDE_MODEL,
    }),
  );
  await waitFor("the first message to reach Claude", () => logged()[0]);
  await waitFor("the first message to end", () => idle(agent.id));
  await checkChat("main", agent.id, async () => (await runCauseEffect(agents.readConversation(agent.id))).messages);

  const task = await runCauseEffect(
    agents.startTask({ agentId: agent.id, text: "Start the thread.", clientMessageId: crypto.randomUUID() }),
  );
  await waitFor("the thread start to end", () => idle(agent.id));
  await checkChat("thread", agent.id, async () => agents.readTask(agent.id, task.id).messages, task.id);

  const refused = await runCauseEffect(
    agents.startTask({ agentId: agent.id, text: "/clear", clientMessageId: crypto.randomUUID() }),
  ).then(
    () => null,
    (error: unknown) => (error instanceof Error ? error.message : String(error)),
  );
  report.newThreadClear = refused ?? "started";
  assert.equal(refused, sourceText("error.agent.clearNewThread"), "a new thread with /clear is not refused");

  const quiet = await send(agent.id, "/quiet");
  report.quietCommandError = quiet.error;
  assert.equal(
    quiet.error,
    sourceText("error.provider.commandNoAnswer", {
      provider: agentProviderDescriptor("claude").displayName,
      command: "/quiet",
    }),
    "a command with no output does not get the command error text",
  );
  report.passed = true;
} catch (error) {
  report.error = error instanceof Error ? (error.stack ?? error.message) : String(error);
  process.exitCode = 1;
} finally {
  await runCauseEffect(agents.stop()).catch(() => {});
  database.close();
  mkdirSync(OUT, { recursive: true });
  writeFileSync(join(OUT, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
  await removeTestFolder(root);
  process.stdout.write(`${report.passed ? "PASS" : "FAIL"} ${join(OUT, "report.json")}\n`);
  if (report.error) process.stdout.write(`${report.error}\n`);
}
