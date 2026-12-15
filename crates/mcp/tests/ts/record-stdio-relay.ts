// biome-ignore-all lint: recorder script, run by hand with tsx; it feeds loose values to the code under test.
// CLIENT: records the TS stdio MCP relay (`src/backend/mcp-stdio-relay.ts`, on the SDK's
// `StreamableHTTPServerTransport`) for `crates/mcp/tests/stdio_relay.rs`. Each scenario starts a relay of
// `relay-mock-server.cjs`, sends raw HTTP requests (status, content type, session header, JSON or SSE body),
// calls tools for the app (`callTool`) and closes it. Run under Node (the relay uses `node:http`):
//   . $OBC/tools/env.sh; $OBC/tools/heavy.sh node_modules/.bin/tsx crates/mcp/tests/ts/record-stdio-relay.ts
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Effect } from "effect";
import { startStdioMcpRelay } from "../../../../src/backend/mcp-stdio-relay";

type Json = any;
const here = import.meta.dirname ?? __dirname;
const fixture = join(here, "..", "fixtures", "stdio-relay.cases.json");
const ACCEPT = "application/json, text/event-stream";
const JSON_TYPE = "application/json";
const init = (id: Json, version = "2025-06-18") => ({
  jsonrpc: "2.0",
  id,
  method: "initialize",
  params: { protocolVersion: version, capabilities: {}, clientInfo: { name: "agent", version: "1" } },
});
const initialized = { jsonrpc: "2.0", method: "notifications/initialized" };
const post = (body: Json, extra: Json = {}) => ({
  op: "http",
  method: "POST",
  body,
  headers: { accept: ACCEPT, "content-type": JSON_TYPE },
  ...extra,
});
const withSession = (step: Json) => ({ ...step, headers: { ...step.headers, "mcp-session-id": "$session" } });
const handshake = [post(init(0)), withSession(post(initialized))];

const scenarios: Json[] = [
  {
    name: "auth-and-headers",
    mode: "ok",
    steps: [
      { ...post(init(0)), token: "none" },
      { ...post(init(0)), token: "wrong" },
      { ...post(init(0)), headers: { accept: ACCEPT, "content-type": JSON_TYPE, "mcp-session-id": "stale" } },
      { ...post(init(0)), headers: { accept: "application/json", "content-type": JSON_TYPE } },
      { ...post(init(0)), headers: { accept: ACCEPT, "content-type": "text/plain" } },
      { ...post(init(0)), headers: { accept: ACCEPT, "content-type": "application/json; charset=utf-8" } },
      post("{not json"),
      post({ jsonrpc: "2.0", id: 1 }),
      post({ jsonrpc: "2.0", id: 1, method: "ping", extra: true }),
      post(Array.from({ length: 101 }, (_, id) => ({ jsonrpc: "2.0", id, method: "ping" }))),
      post([init(1), init(2)]),
      post({ jsonrpc: "2.0", id: 1, method: "tools/list" }),
      { op: "http", method: "GET", headers: { accept: "text/event-stream" } },
      { op: "http", method: "PUT", headers: {} },
      { op: "launches" },
    ],
  },
  {
    name: "session",
    mode: "ok",
    steps: [
      { op: "call", name: "echo", arguments: { text: "early" } },
      post(init(0)),
      { op: "call", name: "echo", arguments: { text: "before initialized" } },
      withSession(post(initialized)),
      withSession(post({ jsonrpc: "2.0", id: 1, method: "tools/list" })),
      withSession(
        post([
          { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "echo", arguments: { a: 1 } } },
          { jsonrpc: "2.0", id: "three", method: "tools/list" },
        ]),
      ),
      withSession(post(init(4))),
      {
        ...withSession(post({ jsonrpc: "2.0", id: 5, method: "tools/list" })),
        headers: {
          accept: ACCEPT,
          "content-type": JSON_TYPE,
          "mcp-session-id": "$session",
          "mcp-protocol-version": "1999-01-01",
        },
      },
      {
        ...withSession(post({ jsonrpc: "2.0", id: 6, method: "tools/list" })),
        headers: {
          accept: ACCEPT,
          "content-type": JSON_TYPE,
          "mcp-session-id": "$session",
          "mcp-protocol-version": "2025-06-18",
        },
      },
      withSession({ op: "http", method: "GET", headers: { accept: "application/json" } }),
      withSession({ op: "http", method: "GET", headers: { accept: "text/event-stream" }, read: "open", stream: "get" }),
      withSession({ op: "http", method: "GET", headers: { accept: "text/event-stream" } }),
      withSession(post({ jsonrpc: "2.0", id: 7, method: "tools/call", params: { name: "fail", arguments: {} } })),
      { op: "call", name: "echo", arguments: { text: "app" } },
      { op: "call", name: "fail", arguments: {} },
      withSession(post({ jsonrpc: "2.0", id: 8, method: "tools/call", params: { name: "echo", arguments: { b: 2 } } })),
      { op: "wait", ms: 100 },
      { op: "events", stream: "get" },
      withSession({ op: "http", method: "DELETE", headers: {} }),
      withSession(post({ jsonrpc: "2.0", id: 9, method: "tools/list" })),
      { op: "wait", ms: 300 },
      { op: "call", name: "echo", arguments: {} },
      { op: "launches" },
    ],
  },
  {
    name: "server-exits-during-call",
    mode: "exit-call",
    steps: [
      ...handshake,
      withSession(post({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "echo", arguments: {} } })),
      { op: "wait", ms: 1500 },
      withSession(post({ jsonrpc: "2.0", id: 2, method: "tools/list" })),
      { op: "call", name: "echo", arguments: {} },
      { op: "launches" },
    ],
  },
  {
    name: "app-call-server-exits",
    mode: "exit-call",
    steps: [
      ...handshake,
      { op: "call", name: "echo", arguments: {} },
      { op: "wait", ms: 1500 },
      withSession(post({ jsonrpc: "2.0", id: 2, method: "tools/list" })),
    ],
  },
  {
    name: "abandoned-initialize-adopted",
    mode: "slow-init",
    steps: [
      { ...post(init(0)), read: "abort", abortMs: 100 },
      { op: "wait", ms: 100 },
      { op: "abandoned" },
      post(init(7)),
      withSession(post(initialized)),
      withSession(post({ jsonrpc: "2.0", id: 8, method: "tools/list" })),
      { op: "launches" },
      { ...post(init(0, "2025-03-26")), read: "abort", abortMs: 100 },
      { op: "wait", ms: 100 },
      post(init(1, "2025-06-18")),
      { op: "launches" },
      { op: "abandoned" },
    ],
  },
  {
    name: "abandoned-initialize-error-not-adopted",
    mode: "bad-init",
    steps: [post(init(0)), { op: "launches" }],
  },
  {
    name: "close",
    mode: "ok",
    steps: [
      ...handshake,
      withSession({ op: "http", method: "GET", headers: { accept: "text/event-stream" }, read: "open", stream: "get" }),
      { op: "close" },
      { op: "events", stream: "get" },
      post(init(0)),
      { op: "call", name: "echo", arguments: {} },
    ],
  },
];

async function readSse(response: Response): Promise<Json[]> {
  const text = await response.text();
  return text
    .split("\n\n")
    .filter((block) => block.trim().length > 0)
    .map((block) => {
      const data = block
        .split("\n")
        .filter((line) => line.startsWith("data: "))
        .map((line) => line.slice(6))
        .join("\n");
      return data ? JSON.parse(data) : { comment: block };
    });
}

async function runScenario(scenario: Json) {
  const folder = mkdtempSync(join(tmpdir(), "relay-record-"));
  const launches = join(folder, "launches");
  writeFileSync(launches, "");
  let abandoned = 0;
  const relay = await Effect.runPromise(
    startStdioMcpRelay({
      command: process.execPath,
      args: [join(here, "relay-mock-server.cjs"), scenario.mode],
      env: { PATH: process.env.PATH ?? "", RELAY_LAUNCHES: launches },
      cwd: folder,
      onStartAbandoned: () => {
        abandoned += 1;
      },
    }),
  );
  let session: string | null = null;
  const streams = new Map<string, { events: Json[]; done: Promise<void> }>();
  const results: Json[] = [];
  for (const step of scenario.steps) {
    if (step.op === "wait") {
      await new Promise((resolve) => setTimeout(resolve, step.ms));
      results.push(null);
      continue;
    }
    if (step.op === "launches") {
      results.push({ launches: readFileSync(launches, "utf8").split("\n").filter(Boolean).length });
      continue;
    }
    if (step.op === "abandoned") {
      results.push({ abandoned });
      continue;
    }
    if (step.op === "close") {
      await Effect.runPromise(relay.close());
      results.push({ closed: true });
      continue;
    }
    if (step.op === "events") {
      const stream = streams.get(step.stream)!;
      await Promise.race([stream.done, new Promise((resolve) => setTimeout(resolve, 200))]);
      results.push({ events: [...stream.events] });
      continue;
    }
    if (step.op === "call") {
      results.push({ call: await Effect.runPromise(relay.callTool(step.name, step.arguments)) });
      continue;
    }
    const headers: Record<string, string> = {};
    for (const [name, value] of Object.entries(step.headers ?? {}))
      headers[name] = value === "$session" ? (session ?? "") : String(value);
    const token = step.token ?? "right";
    if (token !== "none") headers.authorization = `Bearer ${token === "right" ? relay.token : "wrong"}`;
    const controller = new AbortController();
    const body =
      step.body === undefined ? undefined : typeof step.body === "string" ? step.body : JSON.stringify(step.body);
    let response: Response;
    try {
      const sent = fetch(relay.url, { method: step.method, headers, body, signal: controller.signal });
      if (step.read === "abort") setTimeout(() => controller.abort(), step.abortMs);
      response = await sent;
    } catch (error) {
      results.push({ failed: controller.signal.aborted ? "aborted" : "refused" });
      continue;
    }
    const sessionHeader = response.headers.get("mcp-session-id");
    if (sessionHeader) session = sessionHeader;
    const result: Json = {
      status: response.status,
      contentType: response.headers.get("content-type"),
      session: sessionHeader === null ? null : sessionHeader === session ? "$session" : "other",
    };
    if (response.headers.get("allow")) result.allow = response.headers.get("allow");
    if (step.read === "abort") {
      try {
        await response.text();
        result.body = "finished";
      } catch {
        result.body = "aborted";
      }
    } else if (step.read === "open") {
      const events: Json[] = [];
      const reader = response.body!.getReader();
      const done = (async () => {
        const decoder = new TextDecoder();
        let text = "";
        try {
          for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            text += decoder.decode(value, { stream: true });
            for (let at = text.indexOf("\n\n"); at >= 0; at = text.indexOf("\n\n")) {
              const block = text.slice(0, at);
              text = text.slice(at + 2);
              const data = block.split("\n").find((line) => line.startsWith("data: "));
              events.push(data ? JSON.parse(data.slice(6)) : { comment: block });
            }
          }
          events.push({ ended: true });
        } catch {
          events.push({ ended: "error" });
        }
      })();
      streams.set(step.stream, { events, done });
    } else if (result.contentType === "text/event-stream") {
      result.events = await readSse(response);
    } else {
      const text = await response.text();
      result.body = text === "" ? "" : JSON.parse(text);
    }
    results.push(result);
  }
  await Effect.runPromise(relay.close());
  rmSync(folder, { recursive: true, force: true });
  return { ...scenario, results };
}

const only = process.argv.slice(2);
const previous: Json[] = (() => {
  try {
    return JSON.parse(readFileSync(fixture, "utf8"));
  } catch {
    return [];
  }
})();
const recorded: Json[] = [];
for (const scenario of scenarios) {
  if (only.length > 0 && !only.includes(scenario.name)) {
    const kept = previous.find((entry) => entry.name === scenario.name);
    if (kept) recorded.push(kept);
    continue;
  }
  const done = await runScenario(scenario);
  console.log(`${scenario.name}: ${done.results.length} results`);
  recorded.push(done);
}
writeFileSync(fixture, `${JSON.stringify(recorded, null, 1)}\n`);
process.exit(0);
