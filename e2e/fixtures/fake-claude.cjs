#!/usr/bin/env node
"use strict";
const fs = require("node:fs");
const path = require("node:path");
const { randomUUID } = require("node:crypto");

const VERSION = "2.1.263";
const DEFAULT_MODEL = "claude-haiku-5-5";
const LOG = process.env.CODEBOT_E2E_CLAUDE_LOG;
const args = process.argv.slice(2);
const log = (entry) => {
  if (!LOG) return;
  fs.appendFileSync(LOG, `${JSON.stringify({ ...entry, pid: process.pid, at: Date.now() })}\n`);
};
const write = (message) => process.stdout.write(`${JSON.stringify(message)}\n`);
process.stdout.on("error", (error) => {
  if (error.code === "EPIPE") process.exit(0);
  throw error;
});

function parseSchema(text) {
  if (!text) return null;
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

function sample(schema) {
  if (!schema || typeof schema !== "object") return null;
  if (schema.const !== undefined) return schema.const;
  if (Array.isArray(schema.enum) && schema.enum.length > 0) return schema.enum[0];
  const choices = schema.anyOf ?? schema.oneOf;
  if (Array.isArray(choices) && choices.length > 0)
    return sample(choices.find((choice) => choice && choice.type !== "null") ?? choices[0]);
  const type = Array.isArray(schema.type)
    ? (schema.type.find((name) => name !== "null") ?? schema.type[0])
    : schema.type;
  if (type === "object") {
    const properties = schema.properties ?? {};
    const keys = Array.isArray(schema.required) ? schema.required : Object.keys(properties);
    return Object.fromEntries(keys.map((key) => [key, sample(properties[key])]));
  }
  if (type === "array") return [];
  if (type === "string") return "e2e";
  if (type === "number" || type === "integer") return 0;
  if (type === "boolean") return false;
  return null;
}

function option(name) {
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index];
    if (arg === name) return args[index + 1] ?? null;
    if (arg.startsWith(`${name}=`)) return arg.slice(name.length + 1);
  }
  return null;
}

if (args.includes("--version") || args.includes("-v")) {
  process.stdout.write(`${VERSION} (Claude Code)\n`);
  process.exit(0);
}

if (args[0] === "auth") {
  log({ command: args.slice(0, 2).join(" ") });
  if (args[1] === "status") {
    const folder = path.basename(process.env.CLAUDE_CONFIG_DIR || ".claude");
    process.stdout.write(
      `${JSON.stringify({
        loggedIn: true,
        authMethod: "claude.ai",
        apiProvider: "firstParty",
        email: folder === ".claude" ? "e2e@example.invalid" : `${folder}@example.invalid`,
        orgId: null,
        orgName: null,
        subscriptionType: "pro",
      })}\n`,
    );
  }
  process.exit(0);
}

if (!args.includes("--input-format") && !args.some((arg) => arg.startsWith("--input-format="))) {
  log({ command: args.join(" ").slice(0, 200) });
  process.exit(0);
}

const resumed = option("--resume");
const persistent = !args.includes("--no-session-persistence");
const jsonSchema = parseSchema(option("--json-schema"));
const sessionId = resumed ?? option("--session-id") ?? randomUUID();
let model = option("--model") ?? DEFAULT_MODEL;
const cwd = process.cwd();
const configDir = process.env.CLAUDE_CONFIG_DIR || path.join(process.env.HOME || "", ".claude");
const project = process.platform === "darwin" ? cwd.normalize("NFC") : cwd;
const transcript = path.join(configDir, "projects", project.replace(/[^A-Za-z0-9]/gu, "-"), `${sessionId}.jsonl`);
fs.mkdirSync(path.dirname(transcript), { recursive: true });

function lastSavedUuid() {
  try {
    const lines = fs.readFileSync(transcript, "utf8").trim().split("\n").filter(Boolean);
    const last = lines.length > 0 ? JSON.parse(lines[lines.length - 1]) : null;
    return { uuid: last && typeof last.uuid === "string" ? last.uuid : null, entries: lines.length };
  } catch {
    return { uuid: null, entries: 0 };
  }
}

const saved = lastSavedUuid();
let parentUuid = saved.uuid;
let turns = 0;
let initSent = false;
log({
  launch: true,
  persistent,
  structured: jsonSchema !== null,
  ppid: process.ppid,
  session: sessionId,
  resumed: resumed !== null,
  savedEntries: saved.entries,
  model,
  streamJson: option("--output-format") === "stream-json" && option("--input-format") === "stream-json",
  args: args.filter((arg) => !arg.startsWith("{")).map((arg) => arg.slice(0, 120)),
  hasMcpConfig: args.includes("--mcp-config") || args.some((arg) => arg.startsWith("--mcp-config=")),
});

function save(entry) {
  const uuid = entry.uuid ?? randomUUID();
  fs.appendFileSync(
    transcript,
    `${JSON.stringify({
      parentUuid,
      isSidechain: false,
      userType: "external",
      cwd,
      sessionId,
      version: VERSION,
      gitBranch: "",
      ...entry,
      uuid,
      timestamp: new Date().toISOString(),
    })}\n`,
  );
  parentUuid = uuid;
  return uuid;
}

const frame = (message) => ({ ...message, session_id: sessionId, uuid: message.uuid ?? randomUUID() });

function usage() {
  return { input_tokens: 12, output_tokens: 6, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 };
}

function apiMessage(content, stopReason) {
  return {
    model,
    id: `msg_e2e_${randomUUID().replaceAll("-", "").slice(0, 20)}`,
    type: "message",
    role: "assistant",
    content,
    stop_reason: stopReason,
    stop_sequence: null,
    usage: usage(),
  };
}

function streamText(message, text) {
  const event = (body) =>
    write(frame({ type: "stream_event", event: body, parent_tool_use_id: null, api_message_id: message.id }));
  event({ type: "message_start", message: { ...message, content: [], stop_reason: null } });
  event({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } });
  for (const piece of text.match(/\S+\s*/gu) ?? [text]) {
    event({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: piece } });
  }
  const uuid = save({ type: "assistant", message });
  write(frame({ type: "assistant", message, parent_tool_use_id: null, uuid }));
  event({ type: "content_block_stop", index: 0 });
  event({ type: "message_delta", delta: { stop_reason: "end_turn", stop_sequence: null }, usage: usage() });
  event({ type: "message_stop" });
}

function toolStep(id) {
  const message = apiMessage(
    [{ type: "tool_use", id, name: "Bash", input: { command: "echo e2e-claude-tool", description: "Print a word" } }],
    "tool_use",
  );
  const assistantUuid = save({ type: "assistant", message });
  write(frame({ type: "assistant", message, parent_tool_use_id: null, uuid: assistantUuid }));
  const result = {
    role: "user",
    content: [{ type: "tool_result", tool_use_id: id, content: "e2e-claude-tool", is_error: false }],
  };
  const resultUuid = save({ type: "user", message: result });
  write(
    frame({
      type: "user",
      message: result,
      parent_tool_use_id: null,
      uuid: resultUuid,
      tool_use_result: { stdout: "e2e-claude-tool", stderr: "", interrupted: false, isImage: false },
    }),
  );
}

let backgroundTasks = [];

// `stop_task` as Claude Code answers it: the end of this task, then the tasks that still run.
function stopTask(id) {
  const task = backgroundTasks.find((entry) => entry.task_id === id);
  if (!task) return;
  backgroundTasks = backgroundTasks.filter((entry) => entry !== task);
  write(
    frame({
      type: "system",
      subtype: "task_notification",
      task_id: id,
      tool_use_id: task.tool_use_id,
      status: "stopped",
      output_file: "",
      summary: `${task.description} was stopped`,
    }),
  );
  write(frame({ type: "system", subtype: "background_tasks_changed", tasks: backgroundTasks }));
  log({ stoppedTask: id });
}

function backgroundStep(turnNumber) {
  const agentCall = `toolu_e2e_agent_${turnNumber}`;
  const bashCall = `toolu_e2e_bash_${turnNumber}`;
  const message = apiMessage(
    [
      {
        type: "tool_use",
        id: agentCall,
        name: "Agent",
        input: {
          description: "Read the logs",
          prompt: "Read the logs",
          subagent_type: "general-purpose",
          run_in_background: true,
        },
      },
      {
        type: "tool_use",
        id: bashCall,
        name: "Bash",
        input: { command: "tail -f server.log", description: "Watch the log", run_in_background: true },
      },
    ],
    "tool_use",
  );
  const assistantUuid = save({ type: "assistant", message });
  write(frame({ type: "assistant", message, parent_tool_use_id: null, uuid: assistantUuid }));
  const agentTask = {
    task_id: `task_agent_${turnNumber}`,
    tool_use_id: agentCall,
    task_type: "local_agent",
    description: "Read the logs",
  };
  const bashTask = {
    task_id: `task_bash_${turnNumber}`,
    tool_use_id: bashCall,
    task_type: "local_bash",
    description: "Watch the log",
  };
  for (const task of [agentTask, bashTask])
    write(frame({ type: "system", subtype: "task_started", ...task, uuid: randomUUID(), session_id: sessionId }));
  const result = {
    role: "user",
    content: [
      { type: "tool_result", tool_use_id: agentCall, content: "Async agent launched", is_error: false },
      { type: "tool_result", tool_use_id: bashCall, content: "Command running in background", is_error: false },
    ],
  };
  const resultUuid = save({ type: "user", message: result });
  write(
    frame({
      type: "user",
      message: result,
      parent_tool_use_id: null,
      uuid: resultUuid,
      tool_use_result: { isAsync: true, status: "async_launched", agentId: agentTask.task_id },
    }),
  );
  backgroundTasks = [...backgroundTasks, agentTask, bashTask];
  write(frame({ type: "system", subtype: "background_tasks_changed", tasks: backgroundTasks }));
}

const HELPER = /\[claude helper ([^\]]+)\]/gu;
const SAME_HELPER = /\[claude continue (\w+)( [^\]]+)?\]/gu;
const helperFile = (id, kind) => path.join(path.dirname(transcript), sessionId, "subagents", `agent-${id}.${kind}`);

function newMarks(text, pattern) {
  if (!LOG) return [];
  const file = `${LOG}.marks`;
  const known = fs.existsSync(file) ? fs.readFileSync(file, "utf8").split("\n") : [];
  const marks = [...text.matchAll(pattern)].filter((mark) => !known.includes(mark[0]));
  for (const mark of marks) fs.appendFileSync(file, `${mark[0]}\n`);
  return marks;
}

function startHelper(title, id, name, input, answer) {
  const call = `toolu_e2e_${randomUUID().replaceAll("-", "").slice(0, 20)}`;
  const message = apiMessage([{ type: "tool_use", id: call, name, input }], "tool_use");
  write(frame({ type: "assistant", message, parent_tool_use_id: null, uuid: save({ type: "assistant", message }) }));
  const reply = (content, isError, outcome) => {
    const result = {
      role: "user",
      content: [{ type: "tool_result", tool_use_id: call, content, is_error: isError }],
    };
    const uuid = save({ type: "user", message: result });
    write(frame({ type: "user", message: result, parent_tool_use_id: null, uuid, tool_use_result: outcome }));
  };
  if (title === null) return reply(answer, true, answer);
  const task = { task_id: id, tool_use_id: call, task_type: "local_agent", description: title };
  write(frame({ type: "system", subtype: "task_started", ...task }));
  reply(answer, false, { isAsync: true, status: "async_launched", agentId: id });
  backgroundTasks = [...backgroundTasks, task];
  write(frame({ type: "system", subtype: "background_tasks_changed", tasks: backgroundTasks }));
  log({ helper: id, title, session: sessionId, configDir });
  const watch = setInterval(() => {
    const finish = `${LOG}.finish-${id}`;
    const works = backgroundTasks.includes(task);
    if (works && !fs.existsSync(finish)) return;
    clearInterval(watch);
    if (works) finishHelper(task, fs.readFileSync(finish, "utf8").includes("silent"));
  }, 100);
}

const readHelper = (id) => JSON.parse(fs.readFileSync(helperFile(id, "meta.json"), "utf8"));
const saveHelper = (id, meta) => fs.writeFileSync(helperFile(id, "meta.json"), JSON.stringify(meta));

function newHelper(title) {
  const id = `a${randomUUID().replaceAll("-", "").slice(0, 16)}`;
  fs.mkdirSync(path.dirname(helperFile(id, "jsonl")), { recursive: true });
  const first = { type: "user", isSidechain: true, agentId: id, message: { role: "user", content: title } };
  fs.writeFileSync(helperFile(id, "jsonl"), `${JSON.stringify(first)}\n`);
  saveHelper(id, { agentType: "general-purpose", description: title });
  const input = { description: title, prompt: title, subagent_type: "general-purpose", run_in_background: true };
  startHelper(title, id, "Agent", input, "Async agent launched successfully.");
}

function sameHelper(id) {
  const found = fs.existsSync(helperFile(id, "jsonl")) && fs.existsSync(helperFile(id, "meta.json"));
  const title = found ? readHelper(id).description : null;
  if (found) saveHelper(id, { ...readHelper(id), finished: false });
  log({ continued: id, found, session: sessionId, configDir });
  const answer = found ? "The agent was stopped. It goes on in the background." : `No agent with the ID ${id}.`;
  startHelper(title, id, "SendMessage", { to: id, message: "Go on." }, answer);
}

function unfinishedHelpers() {
  const folder = path.dirname(helperFile("x", "jsonl"));
  if (resumed === null || !fs.existsSync(folder)) return [];
  const ids = fs.readdirSync(folder).flatMap((name) => /^agent-(\w+)\.meta\.json$/u.exec(name)?.[1] ?? []);
  return ids.filter((id) => !readHelper(id).finished);
}

let leftHelpers = unfinishedHelpers();

function reportLeftHelpers() {
  if (leftHelpers.length === 0) return;
  for (const id of leftHelpers) {
    const summary = `Background agent "${readHelper(id).description}" didn't finish before the previous session ended`;
    const end = { status: "stopped", reason: "unfinished_at_resume", task_type: "local_agent", output_file: "" };
    write(frame({ type: "system", subtype: "task_notification", task_id: id, ...end, summary }));
    log({ left: id, session: sessionId });
  }
  leftHelpers = [];
  sendInit();
  const origin = { kind: "task-notification" };
  endTurn(Date.now(), { num_turns: 0, result: "", stop_reason: null, terminal_reason: undefined, origin });
  initSent = false;
}

function finishHelper(task, silent) {
  backgroundTasks = backgroundTasks.filter((entry) => entry !== task);
  saveHelper(task.task_id, { ...readHelper(task.task_id), finished: true });
  write(
    frame({
      type: "system",
      subtype: "task_notification",
      task_id: task.task_id,
      tool_use_id: task.tool_use_id,
      status: "completed",
      output_file: "",
      summary: `${task.description}: done`,
    }),
  );
  write(frame({ type: "system", subtype: "background_tasks_changed", tasks: backgroundTasks }));
  log({ finished: task.task_id, title: task.description, silent });
  if (silent) return;
  turns += 1;
  const text = `E2E claude reply: ${task.description} is finished [done s=${sessionId.slice(0, 8)} n=${turns}]`;
  streamText(apiMessage([{ type: "text", text }], "end_turn"), text);
  endTurn(Date.now(), { result: text, origin: { kind: "task-notification" } });
}

function endTurn(started, more) {
  write(
    frame({
      type: "result",
      subtype: "success",
      is_error: false,
      duration_ms: Date.now() - started,
      duration_api_ms: 1,
      num_turns: 1,
      stop_reason: "end_turn",
      total_cost_usd: 0,
      usage: usage(),
      modelUsage: {},
      permission_denials: [],
      terminal_reason: "completed",
      ...more,
    }),
  );
  write(frame({ type: "system", subtype: "session_state_changed", state: "idle", sdk_host_only: true }));
}

const usageLimits = () =>
  LOG && fs.existsSync(`${LOG}.limits`) ? JSON.parse(fs.readFileSync(`${LOG}.limits`, "utf8")) : null;

function limitedUntil() {
  const until = usageLimits()?.[configDir] ?? 0;
  return until * 1_000 > Date.now() ? until : 0;
}

function limitTurn(resetsAt) {
  sendInit();
  const text = "You've hit your limit";
  const info = { status: "rejected", resetsAt, rateLimitType: "five_hour", utilization: 1 };
  write(frame({ type: "rate_limit_event", rate_limit_info: info }));
  const message = { ...apiMessage([{ type: "text", text }], "stop_sequence"), model: "<synthetic>" };
  write(frame({ type: "assistant", message, parent_tool_use_id: null, error: "rate_limit" }));
  endTurn(Date.now(), { is_error: true, result: text, stop_reason: "stop_sequence" });
  log({ limited: resetsAt, session: sessionId, configDir });
}

function planUsage() {
  if (!usageLimits()) return {};
  const until = limitedUntil();
  const window = (utilization, time) => ({ utilization, resets_at: new Date(time).toISOString() });
  return {
    rate_limits_available: true,
    rate_limits: {
      five_hour: until ? window(100, until * 1_000) : window(10, Date.now() + 3 * 3_600_000),
      seven_day: window(20, Date.now() + 72 * 3_600_000),
    },
  };
}

function promptText(message) {
  const content = message.message?.content;
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .filter((block) => block && block.type === "text" && typeof block.text === "string")
    .map((block) => block.text)
    .join("\n");
}

function sendInit() {
  if (initSent) return;
  initSent = true;
  write(frame({ type: "system", subtype: "session_state_changed", state: "running", sdk_host_only: true }));
  write(
    frame({
      type: "system",
      subtype: "init",
      cwd,
      tools: ["Bash", "Read"],
      mcp_servers: [],
      model,
      permissionMode: "default",
      slash_commands: listedCommands().map((command) => command.name),
      apiKeySource: "none",
      claude_code_version: VERSION,
      output_style: "default",
      agents: [],
      skills: [],
      plugins: [],
    }),
  );
}

const SLOW_TURN_MS = 6_000;
const LONG_TURN_MS = 600_000;
const HELD_TURN = /\[claude hold ([\w-]+)\]/u;
const CURRENT_MESSAGE = "--- current message ---";

const ASSIGNMENT_AGAIN = "Current assignment, again:";

const ASSIGNMENT = "Current assignment:\n";
const AFTER_ASSIGNMENT = "\n\nRecent shared messages:\n";

function requestText(text) {
  const again = text.lastIndexOf(ASSIGNMENT_AGAIN);
  if (again >= 0) return text.slice(again);
  const start = text.indexOf(ASSIGNMENT);
  if (start < 0) return text;
  const end = text.indexOf(AFTER_ASSIGNMENT, start);
  return end < 0 ? text : text.slice(start, end);
}

let waitingTurn = null;

const askedQuestions = new Map();

let contextTokens = 120_000;
const COMPACT_MS = 1_500;

// `/compact` as Claude Code answers it: a `compacting` status, the result, the boundary and a `result` with no model call.
function compactTurn(message) {
  turns += 1;
  const started = Date.now();
  sendInit();
  if (LOG)
    fs.appendFileSync(
      `${LOG}.prompts`,
      `${JSON.stringify({ turn: turns, session: sessionId, prompt: promptText(message), args: args.join(" ") })}\n`,
    );
  write(frame({ type: "system", subtype: "status", status: "compacting" }));
  setTimeout(
    () => {
      // The test makes this file to get the answer of a compaction that Claude could not do.
      if (LOG && fs.existsSync(`${LOG}.fail-compact`)) {
        write(
          frame({
            type: "system",
            subtype: "status",
            status: null,
            compact_result: "failed",
            compact_error: "Not enough messages to compact.",
          }),
        );
      } else {
        const before = contextTokens;
        contextTokens = 30_000;
        write(frame({ type: "system", subtype: "status", status: null, compact_result: "success" }));
        write(
          frame({
            type: "system",
            subtype: "compact_boundary",
            compact_metadata: { trigger: "manual", pre_tokens: before },
          }),
        );
      }
      write(
        frame({
          type: "result",
          subtype: "success",
          is_error: false,
          duration_ms: Date.now() - started,
          duration_api_ms: 1,
          num_turns: 0,
          result: "",
          stop_reason: null,
          total_cost_usd: 0,
          usage: usage(),
          modelUsage: {},
          permission_denials: [],
          terminal_reason: "completed",
        }),
      );
      write(frame({ type: "system", subtype: "session_state_changed", state: "idle", sdk_host_only: true }));
      log({ turnEnded: turns, session: sessionId, slash: "/compact" });
    },
    LOG && fs.existsSync(`${LOG}.slow-compact`) ? SLOW_TURN_MS : COMPACT_MS,
  );
}

const SOAK_STEPS = 20;
let preToolHooks = [];
const hookAnswers = new Map();

function askHook(callbackId, tool, input) {
  return new Promise((done) => {
    const id = `soak-${randomUUID()}`;
    hookAnswers.set(id, done);
    write({
      type: "control_request",
      request_id: id,
      request: {
        subtype: "hook_callback",
        callback_id: callbackId,
        input: { hook_event_name: "PreToolUse", tool_name: tool, tool_input: input },
      },
    });
  });
}

function soakReport(turnNumber) {
  const paragraph = `Step ${turnNumber} read the files, ran the checks and compared the results with the last run. `;
  const code = Array.from({ length: 20 }, (_, line) => `const value${line} = compute(${turnNumber}, ${line});`);
  return [
    `## Report ${turnNumber}`,
    "",
    paragraph.repeat(6),
    "",
    "| File | State |",
    "| --- | --- |",
    "| app.ts | **changed** |",
    "| server.ts | unchanged |",
    "",
    "```ts",
    ...code,
    "```",
    "",
    paragraph.repeat(4),
  ].join("\n");
}

async function soakTurn(message) {
  sendInit();
  let slowest = 0;
  let asked = 0;
  for (let step = 0; step < SOAK_STEPS; step += 1) {
    for (const hook of preToolHooks) {
      for (const callbackId of hook.hookCallbackIds) {
        const tool = hook.matcher?.startsWith("Bash") ? "Bash" : "mcp__other__look";
        const at = Date.now();
        await askHook(callbackId, tool, { command: "true" });
        slowest = Math.max(slowest, Date.now() - at);
        asked += 1;
      }
    }
    toolStep(`toolu_soak_${turns}_${step}`);
  }
  backgroundStep(turns + 1);
  backgroundTasks = [];
  write(frame({ type: "system", subtype: "background_tasks_changed", tasks: [], session_id: sessionId }));
  const report = soakReport(turns + 1);
  streamText(apiMessage([{ type: "text", text: report }], "end_turn"), report);
  log({ soak: sessionId, asked, slowest });
  answerTurn(message);
}

const CROWD_WORDS =
  "check the window, read each file, compare the numbers with the last run and write the result to the report".split(
    " ",
  );
const crowdText = (seed, words) =>
  Array.from({ length: words }, (_, at) => CROWD_WORDS[(seed * 7 + at * 3) % CROWD_WORDS.length]).join(" ");
const pause = (ms) => new Promise((done) => setTimeout(done, ms));

function crowdNumber(text, name, fallback) {
  const found = new RegExp(`${name}=(\\d+)`, "u").exec(text);
  return found ? Number(found[1]) : fallback;
}

function startCrowdAgent(id, title) {
  const input = {
    description: title,
    prompt: crowdText(3, 120),
    subagent_type: "general-purpose",
    run_in_background: true,
  };
  const message = apiMessage([{ type: "tool_use", id, name: "Agent", input }], "tool_use");
  write(frame({ type: "assistant", message, parent_tool_use_id: null, uuid: save({ type: "assistant", message }) }));
  const task = { task_id: `task_${id}`, tool_use_id: id, task_type: "local_agent", description: title };
  write(frame({ type: "system", subtype: "task_started", ...task }));
  const result = {
    role: "user",
    content: [{ type: "tool_result", tool_use_id: id, content: "Async agent launched", is_error: false }],
  };
  write(
    frame({
      type: "user",
      message: result,
      parent_tool_use_id: null,
      uuid: save({ type: "user", message: result }),
      tool_use_result: { isAsync: true, status: "async_launched", agentId: task.task_id },
    }),
  );
  return task;
}

function crowdAgentStep(task, step) {
  const id = `toolu_crowd_step_${randomUUID().slice(0, 12)}`;
  const content = [
    { type: "thinking", thinking: crowdText(step, 40) },
    { type: "tool_use", id, name: "Bash", input: { command: `check ${crowdText(step, 30)}` } },
    { type: "text", text: crowdText(step, 50) },
    { type: "tool_use", id, name: "Read", input: { file_path: `/work/src/part-${step}/file-${step}.ts` } },
  ][step % 4];
  write(frame({ type: "assistant", message: apiMessage([content], "tool_use"), parent_tool_use_id: task.tool_use_id }));
}

async function crowdStream(text, wordsPerSecond) {
  const message = apiMessage([{ type: "text", text }], "tool_use");
  const event = (body) =>
    write(frame({ type: "stream_event", event: body, parent_tool_use_id: null, api_message_id: message.id }));
  event({ type: "message_start", message: { ...message, content: [], stop_reason: null } });
  event({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } });
  for (const piece of text.match(/(?:\S+\s*){1,3}/gu) ?? [text]) {
    event({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: piece } });
    await pause(3_000 / wordsPerSecond);
  }
  write(frame({ type: "assistant", message, parent_tool_use_id: null, uuid: save({ type: "assistant", message }) }));
  event({ type: "content_block_stop", index: 0 });
  event({ type: "message_delta", delta: { stop_reason: "tool_use", stop_sequence: null }, usage: usage() });
  event({ type: "message_stop" });
}

async function crowdTurn(message, asked) {
  sendInit();
  const seconds = crowdNumber(asked, "seconds", 60);
  const helpers = crowdNumber(asked, "helpers", 13);
  const stepMs = crowdNumber(asked, "step", 150);
  const words = crowdNumber(asked, "words", 60);
  const said = crowdNumber(asked, "said", 0);
  for (let at = 0; at < said; at += 1) {
    const early = apiMessage([{ type: "text", text: crowdText(at, 200) }], "tool_use");
    write(
      frame({
        type: "assistant",
        message: early,
        parent_tool_use_id: null,
        uuid: save({ type: "assistant", message: early }),
      }),
    );
    if (at % 20 === 19) await pause(50);
  }
  const end = Date.now() + seconds * 1_000;
  const tasks = [];
  const start = (at) => startCrowdAgent(`toolu_crowd_${randomUUID().slice(0, 12)}`, `Helper ${at + 1}`);
  for (let at = 0; at < helpers; at += 1) tasks.push(start(at));
  const work = async () => {
    for (let step = 0; Date.now() < end; step += 1) {
      const task = tasks[step % Math.max(tasks.length, 1)];
      if (task) crowdAgentStep(task, step);
      if (task && step % 200 === 199) {
        write(
          frame({
            type: "system",
            subtype: "task_notification",
            ...task,
            status: "completed",
            summary: crowdText(step, 60),
          }),
        );
      }
      await pause(stepMs);
    }
  };
  const speak = async () => {
    for (let part = 0; words > 0 && Date.now() < end; part += 1) {
      await crowdStream(part % 5 === 4 ? soakReport(part) : crowdText(part, 60), words);
      for (let step = 0; step < 3; step += 1) {
        toolStep(`toolu_crowd_main_${randomUUID().slice(0, 12)}`);
        await pause(500);
      }
    }
  };
  await Promise.all([work(), speak()]);
  for (const task of tasks)
    write(frame({ type: "system", subtype: "task_notification", ...task, status: "completed", summary: "Done" }));
  answerTurn(message);
}

function turn(message) {
  const until = limitedUntil();
  if (until) return limitTurn(until);
  reportLeftHelpers();
  const asked = requestText(promptText(message));
  if (asked.includes("[claude crowd]")) return void crowdTurn(message, asked);
  if (asked.includes("[claude soak]")) return void soakTurn(message);
  if (/^\/compact(\s|$)/u.test(promptText(message).trim())) return compactTurn(message);
  if (asked.includes("[claude ask]")) {
    sendInit();
    const requestId = `e2e-ask-${turns + 1}`;
    askedQuestions.set(requestId, message);
    const question = {
      header: "Trip",
      question: "Which day works for you?",
      options: [
        { label: "Saturday", description: "" },
        { label: "Sunday", description: "" },
      ],
      multiSelect: false,
    };
    write({
      type: "control_request",
      request_id: requestId,
      request: {
        subtype: "can_use_tool",
        tool_name: "AskUserQuestion",
        input: { questions: [question] },
        tool_use_id: `toolu_${requestId}`,
      },
    });
    log({ asked: requestId });
    return;
  }
  if (asked.includes("[claude plan]")) {
    sendInit();
    const requestId = `e2e-plan-${turns + 1}`;
    askedQuestions.set(requestId, message);
    write({
      type: "control_request",
      request_id: requestId,
      request: {
        subtype: "can_use_tool",
        tool_name: "ExitPlanMode",
        input: { plan: "1. Read the data.\n2. Move the data." },
        tool_use_id: `toolu_${requestId}`,
      },
    });
    log({ asked: requestId });
    return;
  }
  const held = HELD_TURN.exec(asked.slice(asked.lastIndexOf(CURRENT_MESSAGE) + 1))?.[1];
  if (held) {
    sendInit();
    const started = Date.now();
    const timer = setInterval(() => {
      if (!fs.existsSync(`${LOG}.finish-${held}`)) return;
      clearInterval(timer);
      waitingTurn = null;
      answerTurn(message);
    }, 100);
    waitingTurn = { timer, started };
    return;
  }
  const long = asked.includes("[claude long]");
  if (long || asked.includes("[claude slow]")) {
    sendInit();
    const started = Date.now();
    const timer = setTimeout(
      () => {
        waitingTurn = null;
        answerTurn(message);
      },
      long ? LONG_TURN_MS : SLOW_TURN_MS,
    );
    waitingTurn = { timer, started };
    return;
  }
  answerTurn(message);
}

function interruptTurn() {
  if (!waitingTurn) return;
  clearTimeout(waitingTurn.timer);
  const started = waitingTurn.started;
  waitingTurn = null;
  turns += 1;
  write(
    frame({
      type: "result",
      subtype: "error_during_execution",
      is_error: true,
      duration_ms: Date.now() - started,
      duration_api_ms: 1,
      num_turns: 1,
      stop_reason: null,
      total_cost_usd: 0,
      usage: usage(),
      modelUsage: {},
      permission_denials: [],
      terminal_reason: "aborted_streaming",
    }),
  );
  write(frame({ type: "system", subtype: "session_state_changed", state: "idle", sdk_host_only: true }));
  log({ turnInterrupted: turns, session: sessionId });
}

function answerTurn(message) {
  turns += 1;
  const started = Date.now();
  const text = promptText(message);
  if (LOG)
    fs.appendFileSync(
      `${LOG}.prompts`,
      `${JSON.stringify({ turn: turns, session: sessionId, configDir, cwd, pid: process.pid, prompt: text, args: args.join(" ") })}\n`,
    );
  const userUuid = save({ type: "user", message: message.message, uuid: message.uuid });
  log({
    turn: turns,
    session: sessionId,
    persistent,
    structured: jsonSchema !== null,
    prompt: text.slice(0, 120),
    promptTail: text.slice(-120),
    userUuid,
  });
  sendInit();
  contextTokens = 120_000;
  if (jsonSchema !== null) return structuredTurn(started);
  if (text.startsWith("CodeBot finish check")) return finishCheckTurn(started);
  if (text.includes(DOORKEEPER)) return doorkeeperTurn(started, text);
  if (/^\/(clear|quiet)\s*$/u.test(text.trim())) return emptySlashTurn(started, text.trim());
  const asked = requestText(text);
  const withTool = asked.includes("[claude tool]");
  if (withTool) toolStep(`toolu_e2e_${turns}`);
  const inBackground = asked.includes("[claude background]");
  if (inBackground) backgroundStep(turns);
  for (const mark of newMarks(asked, HELPER)) newHelper(mark[1]);
  for (const mark of newMarks(asked, SAME_HELPER)) sameHelper(mark[1]);
  const words = text
    .replace(/\[[^\]]*\]/gu, "")
    .trim()
    .split(/\s+/u)
    .filter(Boolean)
    .slice(-4)
    .join(" ");
  const silent = asked.includes("[claude silent]");
  const reply = silent
    ? ""
    : `E2E claude reply: ${withTool ? "tool done, " : ""}${words} [done s=${sessionId.slice(0, 8)} n=${turns}]`;
  if (!silent) streamText(apiMessage([{ type: "text", text: reply }], "end_turn"), reply);
  write(
    frame({
      type: "result",
      subtype: "success",
      is_error: false,
      duration_ms: Date.now() - started,
      duration_api_ms: 1,
      num_turns: withTool ? 2 : 1,
      result: reply,
      stop_reason: "end_turn",
      total_cost_usd: 0,
      usage: usage(),
      modelUsage: {},
      permission_denials: [],
      terminal_reason: "completed",
    }),
  );
  write(frame({ type: "system", subtype: "session_state_changed", state: "idle", sdk_host_only: true }));
  log({ turnEnded: turns, session: sessionId, withTool });
}

function emptySlashTurn(started, command) {
  if (command === "/clear") write(frame({ type: "conversation_reset", new_session_id: randomUUID() }));
  write(
    frame({
      type: "result",
      subtype: "success",
      is_error: false,
      duration_ms: Date.now() - started,
      duration_api_ms: 0,
      num_turns: 0,
      result: "",
      stop_reason: null,
      total_cost_usd: 0,
      usage: usage(),
      modelUsage: {},
      permission_denials: [],
      terminal_reason: "completed",
    }),
  );
  write(frame({ type: "system", subtype: "session_state_changed", state: "idle", sdk_host_only: true }));
  log({ turnEnded: turns, session: sessionId, slash: command });
}

const DOORKEEPER = "You are the doorkeeper of a group chat";
const DOORKEEPER_ALL = "e2e-all-agents";

function doorkeeperTurn(started, text) {
  const line = (name) => text.split("\n").findLast((entry) => entry.startsWith(`${name} `)) ?? "";
  let agents = [];
  if (line("NEW").includes(DOORKEEPER_ALL)) {
    try {
      agents = JSON.parse(line("AGENTS").slice("AGENTS ".length)).map((agent) => agent.key);
    } catch {
      agents = [];
    }
  }
  answerJson(started, { agents }, false);
}

function finishCheckTurn(started) {
  answerJson(started, { verdict: "done", missing: null }, false);
}

function structuredTurn(started) {
  answerJson(started, sample(jsonSchema), true);
}

function answerJson(started, answer, structured) {
  const text = JSON.stringify(answer);
  streamText(apiMessage([{ type: "text", text }], "end_turn"), text);
  write(
    frame({
      type: "result",
      subtype: "success",
      is_error: false,
      duration_ms: Date.now() - started,
      duration_api_ms: 1,
      num_turns: 1,
      result: text,
      ...(structured ? { structured_output: answer } : {}),
      stop_reason: "end_turn",
      total_cost_usd: 0,
      usage: usage(),
      modelUsage: {},
      permission_denials: [],
      terminal_reason: "completed",
    }),
  );
  write(frame({ type: "system", subtype: "session_state_changed", state: "idle", sdk_host_only: true }));
  log({ turnEnded: turns, session: sessionId, structured, answer: text.slice(0, 200) });
}

const INIT_ANSWER = {
  commands: [],
  agents: [],
  output_style: "default",
  available_output_styles: ["default"],
  models: [
    {
      value: "haiku",
      resolvedModel: "claude-haiku-5-5",
      displayName: "Haiku",
      description: "E2E fake model",
      supportedEffortLevels: ["low", "medium", "high"],
    },
    {
      value: "opus",
      resolvedModel: "claude-opus-5-5",
      displayName: "Opus",
      description: "E2E fake model",
      supportedEffortLevels: ["low", "medium", "high"],
    },
  ],
  account: { email: "e2e@example.invalid", subscriptionType: "pro", apiProvider: "firstParty" },
  pid: process.pid,
  current_permission_mode: "default",
};

// A test makes this file to get the commands that Claude Code lists.
const listedCommands = () =>
  LOG && fs.existsSync(`${LOG}.commands`)
    ? ["model", "effort", "context", "review", "compact", "my-skill"].map((name) => ({
        name,
        description: `E2E ${name}`,
        argumentHint: "",
        builtin: name !== "my-skill",
      }))
    : [];

function controlAnswer(request) {
  const subtype = request?.subtype;
  if (subtype === "initialize") return { ...INIT_ANSWER, commands: listedCommands() };
  if (subtype === "mcp_status") return { mcpServers: [] };
  if (subtype === "get_usage") return planUsage();
  if (subtype === "set_model" && typeof request.model === "string") model = request.model;
  if (subtype === "get_context_usage")
    return { totalTokens: contextTokens, maxTokens: 200_000, rawMaxTokens: 200_000, percentage: 0, categories: [] };
  return {};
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
    if (message.type === "control_request") {
      if (message.request?.subtype === "initialize") {
        preToolHooks = message.request.hooks?.PreToolUse ?? [];
        const text = message.request.appendSystemPrompt;
        if (LOG && text) fs.appendFileSync(`${LOG}.instructions`, `${JSON.stringify({ pid: process.pid, text })}\n`);
      }
      const subtype = message.request ? message.request.subtype : null;
      log({ control: subtype, ...(message.request?.mode ? { mode: message.request.mode } : {}) });
      write({
        type: "control_response",
        response: { subtype: "success", request_id: message.request_id, response: controlAnswer(message.request) },
      });
      if (subtype === "interrupt") interruptTurn();
      if (subtype === "stop_task") stopTask(message.request.task_id);
    } else if (message.type === "control_response") {
      const id = message.response ? message.response.request_id : null;
      const hooked = hookAnswers.get(id);
      if (hooked) {
        hookAnswers.delete(id);
        hooked();
      }
      const waiting = id ? askedQuestions.get(id) : undefined;
      if (waiting) {
        askedQuestions.delete(id);
        log({ answered: id, behavior: message.response.response?.behavior });
        answerTurn(waiting);
      }
    } else if (message.type === "user") turn(message);
  }
});
process.stdin.on("end", () => {
  log({ stdinClosed: true, session: sessionId, turns });
  process.exit(0);
});
