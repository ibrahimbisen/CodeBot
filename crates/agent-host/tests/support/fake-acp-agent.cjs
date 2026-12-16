#!/usr/bin/env node
// Test support (AGENT-PROV, `tests/provider_switch.rs`): a small ACP agent on stdio (newline JSON-RPC) that stands
// in for a provider CLI such as `kimi acp`. It lists the models of FAKE_MODELS (comma separated, default
// "kimi-k3,kimi-k3-turbo"), opens sessions, answers a prompt with one text chunk, and writes each request method to
// FAKE_LOG (one line each) when that is set. With FAKE_TOOL set, a prompt first calls that tool of the session's
// "codebot" MCP server (the app's MCP bridge on 127.0.0.1) and answers "Tool said: <its text>". No other network, no
// files besides FAKE_LOG.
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
let sessions = 0;
/** The MCP servers of each session (`mcpServers` of `session/new`, `session/load`, `session/resume`). */
const servers = new Map();

/** `tools/call` of `tool` on the session's "codebot" server (streamable HTTP, one POST): the text of its answer. */
async function callTool(sessionId) {
  const server = (servers.get(sessionId) || []).find((entry) => entry.type === "http" && entry.name === "codebot");
  if (!server) return "no bridge";
  const headers = { "content-type": "application/json", accept: "application/json, text/event-stream" };
  for (const header of server.headers || []) headers[header.name] = header.value;
  const body = { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: tool, arguments: { text: "from the agent" } } };
  const response = await fetch(server.url, { method: "POST", headers, body: JSON.stringify(body) });
  const messages = (await response.text())
    .split("\n")
    .filter((line) => line.startsWith("data: "))
    .map((line) => JSON.parse(line.slice(6)));
  const answer = messages.find((message) => message.id === 1);
  if (!answer) return `no answer (${response.status})`;
  if (answer.error) return `error: ${answer.error.message}`;
  return answer.result.content.map((item) => item.text || "").join("");
}

async function answer(request) {
  const params = request.params || {};
  switch (request.method) {
    case "initialize":
      return {
        protocolVersion: 1,
        agentInfo: { name: "fake-acp", version: "9.9.9" },
        agentCapabilities: { loadSession: true, promptCapabilities: { image: false } },
        authMethods: [],
      };
    case "session/new":
      sessions += 1;
      servers.set(`fake-session-${sessions}`, params.mcpServers || []);
      return { sessionId: `fake-session-${sessions}`, models: listed() };
    case "session/load":
    case "session/resume":
      servers.set(params.sessionId, params.mcpServers || []);
      return { models: listed() };
    case "session/prompt": {
      const text = tool ? `Tool said: ${await callTool(params.sessionId)}` : "Done.";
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
      return { sessions: [] };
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
  if (log) fs.appendFileSync(log, `${message.method}\n`);
  if (message.id === undefined || message.id === null) return;
  answer(message).then(
    (result) => write({ id: message.id, result }),
    (error) => write({ id: message.id, error: { code: -32603, message: String(error) } }),
  );
});
