#!/usr/bin/env node
"use strict";
const fs = require("node:fs");
const path = require("node:path");

if (process.argv.includes("--version")) {
  process.stdout.write("codex-cli 0.160.1\n");
  process.exit(0);
}

if (process.argv[2] === "login") {
  const home = process.env.CODEX_HOME;
  if (home) {
    const email = `codex-${require("node:path").basename(home).slice(-6)}@example.com`;
    try {
      require("node:fs").writeFileSync(
        require("node:path").join(home, "e2e-account.json"),
        JSON.stringify({ email, usedPercent: 25 }),
        {
          flag: "wx",
        },
      );
    } catch {}
  }
  process.exit(0);
}
if (process.argv[2] === "logout") process.exit(0);

function accountFile() {
  try {
    return JSON.parse(fs.readFileSync(path.join(process.env.CODEX_HOME || "", "e2e-account.json"), "utf8"));
  } catch {
    return {};
  }
}

function accountReading(account) {
  if (account.usedPercent === undefined) return null;
  return { usedPercent: account.usedPercent, windowDurationMins: 10_080, resetsAt: account.resetsAt ?? 4_102_444_800 };
}

const LOG = process.env.CODEBOT_E2E_CODEX_LOG;
const MODEL = "gpt-5.5";
const prefix = `p${process.pid}-`;
const log = (entry) => {
  if (!LOG) return;
  fs.appendFileSync(LOG, `${JSON.stringify({ ...entry, pid: process.pid, at: Date.now() })}\n`);
};
const write = (message) => process.stdout.write(`${JSON.stringify(message)}\n`);
process.stdout.on("error", (error) => {
  if (error.code === "EPIPE") process.exit(0);
  throw error;
});

let threads = 0;
let turns = 0;
let serverRequests = 0;
let sideProcess = false;
const threadFolders = new Map();
const running = new Map();
const pendingRequests = new Map();
const config = {
  config: { mcp_servers: {} },
  layers: [
    {
      name: { type: "user", file: "/fake/.codex/config.toml", profile: null },
      version: "1",
      config: { mcp_servers: {} },
    },
  ],
};

const TURN_CONTEXT =
  /^<codebot_(?:saved_memories|saved_memories_update|section_teammates|agent_instructions|saved_logins|turn_style)>\n/u;

function directive(prompt, name) {
  const match = new RegExp(`\\[${name}((?:\\s+[a-z]+=[^\\s\\]]+)*)\\]`, "u").exec(prompt);
  if (!match) return null;
  const options = {};
  for (const pair of match[1].trim().split(/\s+/u).filter(Boolean)) {
    const at = pair.indexOf("=");
    options[pair.slice(0, at)] = pair.slice(at + 1);
  }
  return options;
}

const goalTurns = new Map();

function goalEnd(threadId, prompt) {
  const goal = directive(prompt, "goal");
  if (!goal) return "";
  const turns = (goalTurns.get(threadId) ?? 0) + 1;
  goalTurns.set(threadId, turns);
  if (turns < Number(goal.turns ?? "1")) return "";
  goalTurns.delete(threadId);
  return goal.end === "blocked" ? "\n\nGOAL_BLOCKED: I need the password." : "\n\nGOAL_MET";
}

function ask(threadId, turnId, namespace, tool, args) {
  const id = `e2e-tool-${++serverRequests}`;
  const callId = `call-${serverRequests}`;
  log({ toolCall: `${namespace}.${tool}`, turnId, id });
  write({ id, method: "item/tool/call", params: { threadId, turnId, callId, namespace, tool, arguments: args } });
  return new Promise((resolve) => pendingRequests.set(id, resolve));
}

function toolText(reply) {
  const result = reply?.result;
  const items = (result && Array.isArray(result.contentItems) && result.contentItems) || [];
  return items
    .filter((item) => item && item.type === "inputText")
    .map((item) => item.text)
    .join("\n");
}

async function runTools(threadId, turnId, options) {
  const marker = options.marker || "e2e-marker";
  const steps = [
    ["remember", "codebot", "remember", { text: `E2E memory ${marker}` }],
    [
      "createTable",
      "codebot",
      "tool_call",
      {
        name: "codebot.execute_data",
        arguments: { sql: "CREATE TABLE IF NOT EXISTS e2e_items (id INTEGER PRIMARY KEY, label TEXT NOT NULL UNIQUE)" },
      },
    ],
    [
      "insertRow",
      "codebot",
      "tool_call",
      {
        name: "codebot.execute_data",
        arguments: { sql: "INSERT INTO e2e_items (label) VALUES (?) ON CONFLICT(label) DO NOTHING", params: [marker] },
      },
    ],
    [
      "queryRow",
      "codebot",
      "tool_call",
      {
        name: "codebot.query_data",
        arguments: { sql: "SELECT label FROM e2e_items WHERE label = ?", params: [marker] },
      },
    ],
  ];
  if (options.url) steps.push(["browserOpen", "codebot_browser", "open", { url: options.url }]);
  const summary = {};
  for (const [label, namespace, tool, args] of steps) {
    const reply = await ask(threadId, turnId, namespace, tool, args);
    const text = toolText(reply);
    const success = Boolean(reply?.result?.success);
    summary[label] = {
      success,
      error: reply?.error ? String(reply.error.message || "error") : null,
      sawMarker: text.includes(marker) || (options.page ? text.includes(options.page) : false),
      text: text.slice(0, 400),
    };
    log({ toolResult: label, turnId, success, chars: text.length });
  }
  return summary;
}

async function serveCalls(threadId, turnId, folder) {
  for (let number = 1; running.has(turnId); number += 1) {
    const file = path.join(folder, `${number}.json`);
    while (running.has(turnId) && !fs.existsSync(file)) await new Promise((resolve) => setTimeout(resolve, 50));
    if (!running.has(turnId)) return "";
    const step = JSON.parse(fs.readFileSync(file, "utf8"));
    if (step.end !== undefined) return step.end;
    if (fs.existsSync(path.join(folder, `${number}.out.json`))) continue;
    const reply = await ask(threadId, turnId, step.namespace, step.tool, step.args);
    const answer = { success: Boolean(reply?.result?.success), text: toolText(reply), reply };
    fs.writeFileSync(`${file}.tmp`, JSON.stringify(answer));
    fs.renameSync(`${file}.tmp`, path.join(folder, `${number}.out.json`));
  }
  return "";
}

function finish(turnId, status, text, error) {
  const turn = running.get(turnId);
  if (!turn) return;
  running.delete(turnId);
  if (turn.timer) clearInterval(turn.timer);
  const item = { type: "agentMessage", id: turn.itemId, text, phase: "final_answer" };
  if (text || !error) write({ method: "item/completed", params: { threadId: turn.threadId, turnId, item } });
  if (error) write({ method: "error", params: { threadId: turn.threadId, turnId, error, willRetry: false } });
  write({
    method: "turn/completed",
    params: { threadId: turn.threadId, turn: { id: turnId, status, ...(error ? { error } : {}) } },
  });
  log({ turnEnded: turnId, threadId: turn.threadId, status, chars: text.length });
}

function requestPerson(threadId, turnId, kind) {
  const id = `e2e-ask-${++serverRequests}`;
  const at = { threadId, turnId, itemId: `item-${id}` };
  const [method, params] =
    kind === "question"
      ? [
          "item/tool/requestUserInput",
          {
            ...at,
            questions: [
              {
                id: "colour",
                header: "Colour",
                question: "Which colour do you want?",
                isOther: true,
                isSecret: false,
                options: [
                  { label: "Green", description: "A calm colour" },
                  { label: "Orange", description: "A loud colour" },
                ],
              },
            ],
          },
        ]
      : kind === "file"
        ? ["item/fileChange/requestApproval", { ...at, reason: "Write notes.txt", grantRoot: null }]
        : [
            "item/commandExecution/requestApproval",
            { ...at, command: "rm -rf build", cwd: threadFolders.get(threadId) ?? "/", reason: "Clean the build" },
          ];
  log({ asked: kind, turnId, id });
  write({ id, method, params });
  return new Promise((resolve) => pendingRequests.set(id, resolve));
}

function emitText(turn, turnId, delta) {
  turn.text += delta;
  write({ method: "item/agentMessage/delta", params: { threadId: turn.threadId, turnId, itemId: turn.itemId, delta } });
}

function startTurn(threadId, turnId, prompt, context) {
  const itemId = `message-${turnId}`;
  const turn = { threadId, itemId, text: "", timer: undefined, steers: directive(prompt, "steers") !== null };
  running.set(turnId, turn);
  log({
    turnStarted: turnId,
    threadId,
    prompt: prompt.slice(0, 300),
    context: context.map((text) => text.slice(0, 2_000)),
  });
  const tools = directive(prompt, "tools");
  const serve = directive(prompt, "serve");
  const slow = directive(prompt, "slow");
  const asks = directive(prompt, "ask");
  const fails = directive(prompt, "fail");
  const startMessage = () =>
    write({
      method: "item/started",
      params: { threadId, turnId, item: { type: "agentMessage", id: itemId, text: "", phase: "final_answer" } },
    });
  if (tools) {
    runTools(threadId, turnId, tools)
      .then((summary) => {
        if (!running.has(turnId)) return;
        startMessage();
        emitText(turn, turnId, `E2E tools ${JSON.stringify(summary)}`);
        finish(turnId, "completed", turn.text);
      })
      .catch((error) => {
        log({ toolsFailed: String(error) });
        finish(turnId, "failed", turn.text);
      });
    return;
  }
  if (serve) {
    serveCalls(threadId, turnId, serve.dir)
      .then((text) => {
        if (!running.has(turnId)) return;
        startMessage();
        emitText(turn, turnId, text);
        finish(turnId, "completed", turn.text);
      })
      .catch((error) => {
        log({ serveFailed: String(error) });
        finish(turnId, "failed", turn.text);
      });
    return;
  }
  if (asks) {
    requestPerson(threadId, turnId, asks.kind ?? "command")
      .then((reply) => {
        if (!running.has(turnId)) return;
        startMessage();
        emitText(turn, turnId, `E2E asked ${JSON.stringify(reply.result ?? reply.error ?? null)}`);
        finish(turnId, "completed", turn.text);
      })
      .catch((error) => log({ askFailed: String(error) }));
    return;
  }
  if (fails) {
    const info = fails.info ?? "other";
    const message = info === "usageLimitExceeded" ? "You have hit your usage limit." : "The stream ended too early.";
    finish(turnId, "failed", "", { message, codexErrorInfo: info, additionalDetails: null });
    return;
  }
  startMessage();
  const big = directive(prompt, "big");
  if (big) {
    const word = `n${big.n} lorem ipsum dolor `;
    emitText(turn, turnId, `E2E reply: ${word.repeat(Math.ceil((Number(big.kb) * 1024) / word.length))}`);
    turn.timer = setTimeout(() => finish(turnId, "completed", turn.text), 60);
    return;
  }
  const end = goalEnd(threadId, prompt);
  const total = slow ? Number(slow.deltas || "600") : 6;
  const gap = slow ? Number(slow.ms || "100") : 30;
  let sent = 0;
  turn.timer = setInterval(() => {
    if (sent >= total) {
      emitText(turn, turnId, ` [done ${turnId}]${end}`);
      finish(turnId, "completed", turn.text);
      return;
    }
    sent += 1;
    emitText(turn, turnId, sent === 1 ? "E2E reply:" : ` w${sent}`);
  }, gap);
}

function answerSideTurn(threadId, turnId) {
  const item = { type: "agentMessage", id: `message-${turnId}`, text: "A short summary.", phase: "final_answer" };
  write({ method: "item/started", params: { threadId, turnId, item: { ...item, text: "" } } });
  write({ method: "item/agentMessage/delta", params: { threadId, turnId, itemId: item.id, delta: item.text } });
  write({ method: "item/completed", params: { threadId, turnId, item } });
  write({ method: "turn/completed", params: { threadId, turn: { id: turnId, status: "completed" } } });
  log({ sideTurnEnded: turnId });
}

function answer(message) {
  const params = message.params || {};
  switch (message.method) {
    case "initialize":
      sideProcess = params.clientInfo?.name === "codebot-profile";
      return write({ id: message.id, result: {} });
    case "account/read": {
      const account = accountFile();
      const signedIn = { type: "chatgpt", email: account.email ?? "codex@example.com" };
      return write({ id: message.id, result: { account: account.signedOut ? null : signedIn } });
    }
    case "account/rateLimits/read": {
      const secondary = accountReading(accountFile());
      return write({
        id: message.id,
        result: { rateLimits: { limitId: "codex", primary: null, secondary }, rateLimitsByLimitId: null },
      });
    }
    case "model/list":
      return write({
        id: message.id,
        result: {
          data: [
            {
              model: MODEL,
              displayName: "GPT-5.5",
              supportedReasoningEfforts: [{ reasoningEffort: "low" }],
              defaultReasoningEffort: "low",
            },
          ],
        },
      });
    case "plugin/list":
      return write({ id: message.id, result: { marketplaces: [] } });
    case "config/read":
      return write({ id: message.id, result: config });
    case "config/batchWrite":
      return write({ id: message.id, result: {} });
    case "thread/start": {
      const id = `${prefix}thread-${++threads}`;
      if (params.cwd) threadFolders.set(id, params.cwd);
      const tools = Array.isArray(params.dynamicTools) ? params.dynamicTools.map((namespace) => namespace.name) : [];
      log({ threadStarted: id, dynamicTools: tools });
      return write({ id: message.id, result: { thread: { id, turns: [] } } });
    }
    case "thread/resume":
      if (params.cwd) threadFolders.set(params.threadId, params.cwd);
      log({ threadResumed: params.threadId });
      return write({ id: message.id, result: { thread: { id: params.threadId, turns: [] } } });
    case "thread/unsubscribe":
      return write({ id: message.id, result: { status: "Unsubscribed" } });
    case "thread/name/set":
    case "thread/archive":
    case "thread/unarchive":
      return write({ id: message.id, result: {} });
    case "thread/backgroundTerminals/list":
    case "thread/turns/list":
    case "thread/items/list":
      return write({ id: message.id, result: { data: [], nextCursor: null } });
    case "thread/read":
      return write({ id: message.id, result: { thread: { id: params.threadId, turns: [] } } });
    case "turn/start": {
      const turnId = `${prefix}turn-${++turns}`;
      write({ id: message.id, result: { turn: { id: turnId, status: "inProgress", items: [] } } });
      write({ method: "turn/started", params: { threadId: params.threadId, turn: { id: turnId } } });
      if (sideProcess) return answerSideTurn(params.threadId, turnId);
      const texts = (params.input || []).map((item) => item.text || "");
      const context = texts.filter((text) => TURN_CONTEXT.test(text));
      const prompt = texts.filter((text) => !TURN_CONTEXT.test(text)).join("\n");
      const account = accountFile();
      log({ turnAccount: account.email ?? "codex@example.com", turnId });
      if (account.limited) {
        const error = { message: "You have hit your usage limit.", codexErrorInfo: "usageLimitExceeded" };
        write({
          method: "codebot/usageLimit",
          params: { threadId: params.threadId, turnId, resetsAt: account.limited },
        });
        write({ method: "error", params: { threadId: params.threadId, turnId, error, willRetry: false } });
        const turn = { id: turnId, status: "failed", error };
        return write({ method: "turn/completed", params: { threadId: params.threadId, turn } });
      }
      return startTurn(params.threadId, turnId, prompt, context);
    }
    case "thread/compact/start": {
      const turnId = `${prefix}turn-${++turns}`;
      const at = { threadId: params.threadId, turnId };
      const item = { type: "contextCompaction", id: `${turnId}-compaction` };
      log({ compacted: params.threadId });
      write({ id: message.id, result: {} });
      write({ method: "turn/started", params: { threadId: params.threadId, turn: { id: turnId } } });
      write({ method: "item/started", params: { ...at, item } });
      write({ method: "item/completed", params: { ...at, item } });
      return write({
        method: "turn/completed",
        params: { threadId: params.threadId, turn: { id: turnId, status: "completed" } },
      });
    }
    case "turn/steer": {
      const turn = running.get(params.expectedTurnId);
      if (!turn?.steers)
        return write({ id: message.id, error: { code: -32601, message: "Method not found: turn/steer" } });
      const text = (params.input || []).map((item) => item.text || "").join("\n");
      log({ steered: params.expectedTurnId, text: text.slice(0, 300) });
      write({ id: message.id, result: { turnId: params.expectedTurnId } });
      return emitText(turn, params.expectedTurnId, " [steered]");
    }
    case "turn/interrupt": {
      if (!running.has(params.turnId))
        return write({ id: message.id, error: { code: -32600, message: "No active turn." } });
      write({ id: message.id, result: {} });
      const turn = running.get(params.turnId);
      return finish(params.turnId, "interrupted", turn ? turn.text : "");
    }
    default:
      log({ unknownMethod: message.method });
      return write({ id: message.id, error: { code: -32601, message: `Method not found: ${message.method}` } });
  }
}

let buffer = "";
process.stdin.on("data", (chunk) => {
  buffer += chunk.toString("utf8");
  for (;;) {
    const newline = buffer.indexOf("\n");
    if (newline < 0) break;
    const line = buffer.slice(0, newline).trim();
    buffer = buffer.slice(newline + 1);
    if (!line) continue;
    const message = JSON.parse(line);
    if (message.method && message.id !== undefined) answer(message);
    else if (!message.method && message.id !== undefined && pendingRequests.has(message.id)) {
      const resolve = pendingRequests.get(message.id);
      pendingRequests.delete(message.id);
      resolve(message);
    }
  }
});
process.stdin.on("end", () => process.exit(0));
log({ started: path.basename(process.argv[1] || "codex"), args: process.argv.slice(2) });
