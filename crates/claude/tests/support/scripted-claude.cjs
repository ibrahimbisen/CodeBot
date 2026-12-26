"use strict";
const fs = require("node:fs");
const { randomUUID } = require("node:crypto");

const LOG = process.env.SCRIPTED_CLAUDE_LOG;
const args = process.argv.slice(2);
const log = (entry) => fs.appendFileSync(LOG, `${JSON.stringify({ ...entry, pid: process.pid })}\n`);
const write = (message) => process.stdout.write(`${JSON.stringify(message)}\n`);
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

function option(name) {
  const index = args.findIndex((arg) => arg === name || arg.startsWith(`${name}=`));
  if (index < 0) return null;
  return args[index] === name ? (args[index + 1] ?? null) : args[index].slice(name.length + 1);
}

function fileOf(name) {
  const value = option(name);
  if (value === null || value.startsWith("{")) return value === null ? null : { inline: JSON.parse(value) };
  try {
    return {
      path: value,
      mode: (fs.statSync(value).mode & 0o777).toString(8),
      body: JSON.parse(fs.readFileSync(value, "utf8")),
    };
  } catch (error) {
    return { path: value, missing: String(error.code) };
  }
}

const session = option("--resume") ?? option("--session-id") ?? randomUUID();
log({
  launch: {
    args,
    session,
    resumed: option("--resume") !== null,
    settings: fileOf("--settings"),
    mcpConfig: fileOf("--mcp-config"),
    env: process.env,
  },
});
if (args[0] === "auth") {
  const key = process.env.ANTHROPIC_API_KEY;
  const saved = fs.existsSync(`${LOG}.auth`) ? fs.readFileSync(`${LOG}.auth`, "utf8") : null;
  const status = key
    ? { loggedIn: true, authMethod: "api_key", apiKeySource: "ANTHROPIC_API_KEY", apiProvider: "firstParty" }
    : { loggedIn: false, authMethod: "none", apiProvider: "firstParty" };
  if (saved === "!hang") Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
  if (saved === "!killed") process.kill(process.pid, "SIGKILL");
  if (saved?.startsWith("!fail:")) {
    fs.writeSync(1, saved.slice("!fail:".length));
    process.exit(1);
  }
  fs.writeSync(1, saved ?? JSON.stringify(status));
  process.exit(saved !== null || status.loggedIn ? 0 : 1);
}
if (fs.existsSync(`${LOG}.fail-start`)) {
  process.stderr.write(fs.readFileSync(`${LOG}.fail-start`, "utf8"));
  process.exit(1);
}

const answers = new Map();
const controls = {
  initialize: { commands: [], models: [], account: {}, agents: [], output_style: "default", pid: process.pid },
  get_context_usage: null,
};

const frame = (message) => ({ session_id: session, uuid: randomUUID(), parent_tool_use_id: null, ...message });

function reply(uuid, text) {
  const message = { id: `msg_${randomUUID()}`, type: "message", role: "assistant", content: [{ type: "text", text }] };
  write(frame({ type: "assistant", message, user_message_uuid: uuid }));
  end(uuid, { result: text });
}

function end(uuid, extra = {}) {
  write(
    frame({
      type: "result",
      subtype: "success",
      is_error: false,
      num_turns: 1,
      result: "",
      total_cost_usd: 0,
      modelUsage: {},
      user_message_uuid: uuid,
      ...extra,
    }),
  );
}

async function run(steps, uuid) {
  for (const step of steps) {
    // Claude can catch SIGTERM and leave with a code of its own.
    if (step.onTerm !== undefined) {
      process.on("SIGTERM", () => process.exit(step.onTerm));
      continue;
    }
    if (step.exit !== undefined) {
      await new Promise((done) => process.stdout.write("", done));
      process.exit(step.exit);
    }
    if (step.wait) await sleep(step.wait);
    else if (step.controls) Object.assign(controls, step.controls);
    else if (step.ask) {
      const id = step.id ?? randomUUID();
      const answered = new Promise((done) => answers.set(id, done));
      write({ type: "control_request", request_id: id, request: step.ask });
      const told = answered.then((answer) => log({ answer, to: id }));
      if (!step.goOn) await told;
    } else if (step.cancel) write({ type: "control_cancel_request", request_id: step.cancel });
    else if (step.reply !== undefined) reply(uuid, step.reply);
    else if (step.end) end(uuid, step.end === true ? {} : step.end);
    else write(frame(step));
  }
}

function textOf(message) {
  const content = message.message?.content;
  if (typeof content === "string") return content;
  return (Array.isArray(content) ? content : []).findLast((block) => block?.type === "text")?.text ?? "";
}

let turns = Promise.resolve();

function receive(message) {
  if (message.type === "control_response") {
    const { request_id: id } = message.response;
    answers.get(id)?.(message.response);
    answers.delete(id);
    return;
  }
  if (message.type === "control_request") {
    const { subtype } = message.request;
    if (subtype !== "get_context_usage") log({ control: message.request });
    const response = controls[subtype] ?? {};
    write({
      type: "control_response",
      response: response.error
        ? { subtype: "error", request_id: message.request_id, error: response.error }
        : { subtype: "success", request_id: message.request_id, response },
    });
    return;
  }
  if (message.type !== "user") return;
  log({ user: message });
  const text = textOf(message);
  if (message.priority || text.startsWith("steer")) return;
  turns = turns.then(() => (text.startsWith("[") ? run(JSON.parse(text), message.uuid) : reply(message.uuid, `ok ${text}`)));
}

let pending = "";
process.stdin.on("data", (chunk) => {
  pending += chunk;
  const lines = pending.split("\n");
  pending = lines.pop();
  for (const line of lines) if (line.trim()) receive(JSON.parse(line));
});
process.stdin.on("end", () => process.exit(0));
