#!/usr/bin/env node
// Test support (AGENT-PROV, `tests/provider_switch.rs`): a small ACP agent on stdio (newline JSON-RPC) that stands
// in for a provider CLI such as `kimi acp`. It lists the models of FAKE_MODELS (comma separated, default
// "kimi-k3,kimi-k3-turbo"), opens sessions, answers a prompt with one text chunk, and writes each request method to
// FAKE_LOG (one line each) when that is set. With FAKE_TOOL set, a prompt first calls that tool of the session's
// "codebot" MCP server (the app's MCP bridge on 127.0.0.1) and answers "Tool said: <its text>". No other network, no
// files besides FAKE_LOG. FAKE_ONE_SERVER=1: like Mistral, the process keeps one MCP server of each name, so all its
// sessions use the servers of the session that opened last; the session ids and the log lines then name the process.
// FAKE_RESUME=1: it resumes sessions. FAKE_REFUSED=<server>: like Gemini with an MCP server that has a tool which Google
// refuses, every prompt fails in a process that ever got that server; the log says with which servers a session opened.
// "please build": like Gemini, the prompt ends while a command still runs, and the agent tells its end by itself.
// FAKE_FAULTS=<folder>: how many more sessions open without models (file "no-models"), and how many more times the agent
// does not read the list of the app's tools (file "no-tools"), which it does when a session opens and, without a list, at
// the next prompt.
const fs = require("node:fs");
const readline = require("node:readline");

const log = process.env.FAKE_LOG;
const models = (process.env.FAKE_MODELS || "kimi-k3,kimi-k3-turbo").split(",").filter(Boolean);
const write = (value) => process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...value })}\n`);
const listed = () => ({
  availableModels: models.map((modelId) => ({ modelId, name: modelId.toUpperCase() })),
  currentModelId: models[0],
});
const tool = process.env.FAKE_TOOL;
// FAKE_AUTH=<method id>: the agent lists that method and refuses sessions until `authenticate` chose it (Grok).
const authMethod = process.env.FAKE_AUTH;
let authenticated = !authMethod;
const oneServer = process.env.FAKE_ONE_SERVER === "1";
let sessions = 0;
const builds = new Set();
/** The MCP servers of each session (`mcpServers` of `session/new`, `session/load`, `session/resume`). */
const servers = new Map();
const refused = process.env.FAKE_REFUSED;
let hasRefused = false;
const keepServers = (sessionId, list) => {
  servers.set(oneServer ? "all" : sessionId, list || []);
  if (!refused) return;
  const names = (list || []).map((entry) => entry.name);
  hasRefused ||= names.includes(refused);
  fs.appendFileSync(log, `${process.pid} opened with ${names.join(",")}\n`);
};

const update = (sessionId, value) => write({ method: "session/update", params: { sessionId, update: value } });

/** Whether the fault happens now. */
function fault(name) {
  const file = process.env.FAKE_FAULTS && `${process.env.FAKE_FAULTS}/${name}`;
  const left = file && fs.existsSync(file) ? Number(fs.readFileSync(file, "utf8")) : 0;
  if (left > 0) fs.writeFileSync(file, String(left - 1));
  return left > 0;
}

const withTools = new Set();
const bridgeOf = (sessionId) =>
  (servers.get(oneServer ? "all" : sessionId) || []).find((entry) => entry.type === "http" && entry.name === "codebot");

async function listTools(sessionId) {
  if (withTools.has(sessionId) || !bridgeOf(sessionId) || fault("no-tools")) return;
  await askBridge(sessionId, "tools/list", {});
  withTools.add(sessionId);
}

async function open(sessionId, params) {
  keepServers(sessionId, params.mcpServers);
  withTools.delete(sessionId);
  await listTools(sessionId);
  return fault("no-models") ? {} : { models: listed() };
}

function build(sessionId) {
  builds.add(sessionId);
  const input = { CommandLine: "npm run build" };
  const call = { toolCallId: "build", title: "npm run build", kind: "execute", status: "in_progress", rawInput: input };
  update(sessionId, { sessionUpdate: "tool_call", ...call });
  setTimeout(() => {
    update(sessionId, { sessionUpdate: "tool_call_update", toolCallId: "build", status: "completed" });
    update(sessionId, { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "The build finished." } });
    update(sessionId, { sessionUpdate: "usage_update", used: 100, size: 1000 });
  }, 600);
}

/** One request to the session's "codebot" server (streamable HTTP, one POST): its answer, or the HTTP status. */
async function askBridge(sessionId, method, params) {
  const server = bridgeOf(sessionId);
  const headers = { "content-type": "application/json", accept: "application/json, text/event-stream" };
  for (const header of server.headers || []) headers[header.name] = header.value;
  const body = JSON.stringify({ jsonrpc: "2.0", id: 1, method, params });
  const response = await fetch(server.url, { method: "POST", headers, body });
  const messages = (await response.text())
    .split("\n")
    .filter((line) => line.startsWith("data: "))
    .map((line) => JSON.parse(line.slice(6)));
  return { status: response.status, answer: messages.find((message) => message.id === 1) };
}

/** `tools/call` of `tool`: the text of its answer. */
async function callTool(sessionId) {
  if (!bridgeOf(sessionId)) return "no bridge";
  const { status, answer } = await askBridge(sessionId, "tools/call", { name: tool, arguments: { text: "from the agent" } });
  if (!answer) return `no answer (${status})`;
  if (answer.error) return `error: ${answer.error.message}`;
  return answer.result.content.map((item) => item.text || "").join("");
}

async function answer(request) {
  const params = request.params || {};
  switch (request.method) {
    case "initialize":
      return {
        protocolVersion: 1,
        agentInfo: { name: "fake-acp", version: process.env.FAKE_VERSION || "9.9.9" },
        agentCapabilities: {
          loadSession: true,
          promptCapabilities: { image: false },
          ...(process.env.FAKE_RESUME === "1" ? { sessionCapabilities: { resume: {}, close: {} } } : {}),
        },
        authMethods: authMethod ? [{ id: authMethod, name: authMethod }] : [],
      };
    case "authenticate":
      if (params.methodId !== authMethod) throw new Error("unknown auth method");
      authenticated = true;
      return {};
    case "session/new": {
      if (!authenticated) throw new Error("not authenticated");
      sessions += 1;
      const sessionId = oneServer ? `fake-session-${process.pid}-${sessions}` : `fake-session-${sessions}`;
      return { sessionId, ...(await open(sessionId, params)) };
    }
    case "session/load":
    case "session/resume":
      return open(params.sessionId, params);
    case "session/prompt": {
      await listTools(params.sessionId);
      if (JSON.stringify(params.prompt).includes("please crash")) process.exit(3);
      if (JSON.stringify(params.prompt).includes("please build")) {
        build(params.sessionId);
        return { stopReason: "end_turn" };
      }
      const failure = `\n⚠ agent executor error: building toolbox: tool "mcp_${refused}_find" advertises an invalid parameter schema: type`;
      const text = hasRefused ? failure : tool ? `Tool said: ${await callTool(params.sessionId)}` : "Done.";
      write({
        method: "session/update",
        params: {
          sessionId: params.sessionId,
          update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text } },
        },
      });
      return { stopReason: "end_turn" };
    }
    case "session/list":
      return { sessions: [...builds].map((sessionId) => ({ sessionId, updatedAt: "2026-12-24T20:00:00Z" })) };
    default:
      return {};
  }
}

readline.createInterface({ input: process.stdin }).on("line", (line) => {
  let message;
  try {
    message = JSON.parse(line);
  } catch {
    return;
  }
  if (typeof message.method !== "string") return;
  if (log) fs.appendFileSync(log, oneServer ? `${process.pid} ${message.method}\n` : `${message.method}\n`);
  if (message.id === undefined || message.id === null) return;
  answer(message).then(
    (result) => write({ id: message.id, result }),
    (error) => write({ id: message.id, error: { code: -32603, message: String(error) } }),
  );
});
