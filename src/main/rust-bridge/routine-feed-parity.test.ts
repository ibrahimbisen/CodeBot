// biome-ignore-all lint/suspicious/noExplicitAny: test doubles and recorder scripts take any argument list.
// @vitest-environment node
// biome-ignore-all lint/plugin: JSON payloads cross the bridge as generic records.
// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: fixture data is plain JSON; the agent service double is partial.
// Makes the fixtures of the Tauri app's `routineFeed` channels (crates/workflow-app/tests/routine_feed/fixtures.json).
// Three parts, each replayed by `tests/routine_feed_parity.rs`:
// - `ics`: `routineFeedIcs` of fixed calendars (escapes, long lines, order, unknown routines);
// - `documents`: `localRoutineFeedDocument` over an agent service double (agents, channels, routines of each schedule
//   kind and time zone) at fixed times, for every agent, one agent and an unknown agent;
// - `steps`: the real `RoutineFeedServer` behind the real handlers (`routineFeedIpcHandlers` through `registerIpcGroup`),
//   with a test cipher: the answers, the errors (text and reference), the feed file after each step, and raw HTTP
//   exchanges with the feed (status, type, length, cache, body, and the agent the document was asked for).
// Ports and tokens change at each run: the fixture names them (`free`, `taken`, `fixed`, `P1`, `T1`, ...).
// Run with CODEBOT_WRITE_ROUTINE_FEED_FIXTURES=1 to write the file (Node 24). Without it the test checks it is current.
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { createConnection, createServer, type Server } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { translateFor } from "@codebot/i18n";
import { Effect, Result } from "effect";
import { describe, expect, it, vi } from "vitest";
import type { AgentService } from "../../backend/agent-service";
import { registerIpcGroup } from "../ipc/define-ipc-group";
import { routineFeedIpcHandlers } from "../ipc/routine-feed-handlers";
import { localRoutineFeedDocument } from "../local-routine-calendar";
import { routineFeedIcs } from "../routine-feed-ics";
import { RoutineFeedAgentNotFound, RoutineFeedFailed, RoutineFeedServer } from "../routine-feed-server";

const { registrations } = vi.hoisted(() => ({
  registrations: new Map<string, (event: unknown, payload?: unknown) => unknown>(),
}));

vi.mock("electron", () => ({
  ipcMain: {
    handle(channel: string, listener: (event: unknown, payload?: unknown) => unknown) {
      registrations.set(channel, listener);
    },
  },
}));

const FIXTURES = join(
  import.meta.dirname,
  "..",
  "..",
  "..",
  "crates",
  "workflow-app",
  "tests",
  "routine_feed",
  "fixtures.json",
);
const TRUSTED = { senderFrame: { url: "codebot-app://app/index.html" }, sender: { id: 1 } };
const SEALED = "sealed:";
const FIXED_TOKEN = "fixed_Token-0123456789";

type Json = any; // biome-ignore lint: recorder

const cipher = {
  encrypt: (value: string) => Buffer.from(`${SEALED}${value}`),
  decrypt: (value: Buffer) => {
    const text = value.toString("utf8");
    if (!text.startsWith(SEALED)) throw new Error("The test cipher cannot read this value.");
    return text.slice(SEALED.length);
  },
};

// ---------------------------------------------------------------------------------------------------------------
// ics

function icsCases(): Json[] {
  const cases: Json[] = [
    {
      calendarName: "CodeBot routines",
      now: "2026-05-01T08:15:30.250Z",
      descriptions: { r1: "Agent: Ann\nTime zone: UTC", r2: "Channel: a;b,c\\d\r\nnext\rline" },
      calendar: {
        routines: [
          { id: "r1", name: "Morning, report; daily \\ note" },
          { id: "r2", name: "Ünïcödé 🙂 ".repeat(12) },
          { id: "r1", name: "Second name wins" },
        ],
        runs: [
          { id: "b", routineId: "r2", at: "2026-05-03T09:00:00.000Z", status: "scheduled" },
          { id: "a", routineId: "r1", at: "2026-05-01T09:00:00.000Z", status: "succeeded" },
          { id: "c", routineId: "gone", at: "2026-05-01T08:00:00.000Z", status: "scheduled" },
          { id: "d", routineId: "r1", at: "2026-05-03T09:00:00.000Z", status: "scheduled" },
          { id: "e", routineId: "r2", at: "2026-05-02T23:59:59.999Z", status: "failed" },
        ],
      },
    },
    {
      calendarName: "x".repeat(200),
      now: "2026-12-31T23:59:59.000Z",
      descriptions: {},
      calendar: {
        routines: [{ id: "only", name: "é".repeat(80) }],
        runs: [{ id: "z", routineId: "only", at: "2027-01-01T00:00:00.000Z", status: "scheduled" }],
      },
    },
    { calendarName: "", now: "2026-01-01T00:00:00.000Z", descriptions: {}, calendar: { routines: [], runs: [] } },
  ];
  return cases.map((item) => ({
    ...item,
    ics: routineFeedIcs(
      item.calendar,
      { calendarName: item.calendarName, description: (routineId) => item.descriptions[routineId] ?? "" },
      new Date(item.now),
    ),
  }));
}

// ---------------------------------------------------------------------------------------------------------------
// documents

const SOURCE: Json = {
  agents: [
    { id: "a1", name: "Ann" },
    { id: "a2", name: "Bob" },
    { id: "a3", name: "" },
  ],
  channels: [
    { id: "c1", title: "  Team room  ", name: "team" },
    { id: "c2", title: "   ", name: "fallback-name" },
    { id: "c3", title: "Archived", name: "old", archived: true },
  ],
  agentRoutines: {
    a1: [
      routine("r-daily", "Daily 02:30 New York", "America/New_York", { kind: "daily", time: "02:30" }),
      routine("r-fall", "Daily 01:30 New York", "America/New_York", { kind: "daily", time: "01:30" }),
      routine("r-weekdays", "Weekdays Istanbul", "Europe/Istanbul", { kind: "weekdays", time: "09:00" }),
      routine("r-weekly", "Weekly London", "Europe/London", { kind: "weekly", weekday: 1, time: "08:00" }),
      routine("r-off", "Off", "UTC", { kind: "daily", time: "10:00" }, false),
    ],
    a2: [
      routine("r-monthly", "Monthly 31st", "UTC", { kind: "monthly", day: 31, time: "10:00" }),
      routine("r-interval", "Every 7 hours", "UTC", {
        kind: "interval",
        amount: 7,
        unit: "hours",
        anchorAt: "2026-01-01T00:00:00.000Z",
      }),
      routine("r-short", "Too often", "UTC", {
        kind: "interval",
        amount: 1,
        unit: "minutes",
        anchorAt: "2026-01-01T00:00:00.000Z",
      }),
      routine("r-zone", "Bad zone", "Nowhere/Zone", { kind: "daily", time: "10:00" }),
    ],
    a3: [
      routine("r-cron", "Cron Kolkata", "Asia/Kolkata", { kind: "custom", expression: "15 */6 * * *" }),
      routine("r-once", "Once later", "Europe/Berlin", { kind: "once", date: "2026-03-20", time: "12:00" }),
      routine("r-once-late", "Once in November", "Europe/Berlin", { kind: "once", date: "2026-11-05", time: "07:45" }),
      routine("r-once-past", "Once passed", "UTC", { kind: "once", date: "2026-01-02", time: "12:00" }),
      routine("r-advanced", "Advanced", "Australia/Sydney", {
        kind: "advanced",
        months: [3, 4, 10, 11],
        days: { kind: "weekdays", weekdays: [0, 6] },
        time: { kind: "at", times: ["02:30", "21:00"] },
      }),
    ],
  },
  channelRoutines: {
    c1: [routine("r-channel", "Channel hourly", "UTC", { kind: "hourly", minute: 45 })],
    c2: [routine("r-channel-2", "Channel weekly", "Pacific/Auckland", { kind: "weekly", weekday: 0, time: "03:00" })],
    c3: [routine("r-archived", "Archived channel", "UTC", { kind: "daily", time: "11:00" })],
  },
};

function routine(id: string, name: string, timezone: string, schedule: Json, active = true): Json {
  return {
    id,
    name,
    active,
    timezone,
    trigger: { kind: "schedule", schedule },
    createdAt: "2026-01-01T00:00:00.000Z",
  };
}

function agentServiceDouble(): AgentService {
  const channels = new Map<string, Json>(SOURCE.channels.map((channel: Json) => [channel.id, channel]));
  return {
    listAgents: () => SOURCE.agents,
    listRoutines: (agentId: string) => SOURCE.agentRoutines[agentId] ?? [],
    listChannelRoutines: (channelId: string) => SOURCE.channelRoutines[channelId] ?? [],
    listRoutineRuns: () => {
      throw new Error("The feed reads no run history.");
    },
    listChannelRoutineRuns: () => {
      throw new Error("The feed reads no run history.");
    },
    channels: {
      store: {
        ids: () => [...channels.keys()],
        archivedIds: () =>
          new Set([...channels.values()].filter((channel) => channel.archived).map((channel) => channel.id)),
        get: (channelId: string) => {
          const channel = channels.get(channelId);
          if (!channel) throw new Error("Channel not found.");
          return { ...channel, archived: channel.archived === true };
        },
      },
    },
  } as unknown as AgentService;
}

async function documents(): Promise<Json[]> {
  const document = localRoutineFeedDocument(agentServiceDouble(), translateFor("en"));
  const out: Json[] = [];
  for (const now of ["2026-03-01T12:00:00.000Z", "2026-10-20T00:00:00.000Z"]) {
    for (const agentId of [null, "a1", "a2", "a3", "missing", ""]) {
      if (now !== "2026-03-01T12:00:00.000Z" && agentId !== null && agentId !== "a1") continue;
      vi.setSystemTime(new Date(now));
      const result = await Effect.runPromise(Effect.result(document(agentId)));
      out.push(
        Result.isSuccess(result)
          ? { now, agentId, document: result.success }
          : { now, agentId, failure: result.failure._tag },
      );
    }
  }
  return out;
}

// ---------------------------------------------------------------------------------------------------------------
// server

const REQUESTS: { name: string; raw: string }[] = [
  { name: "get", raw: "GET /routines/{token}.ics HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n" },
  {
    name: "localhost",
    raw: "GET /routines/{token}.ics HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n",
  },
  { name: "other host", raw: "GET /routines/{token}.ics HTTP/1.1\r\nHost: 127.0.0.1:1\r\nConnection: close\r\n\r\n" },
  {
    name: "upper host",
    raw: "GET /routines/{token}.ics HTTP/1.1\r\nHost: LOCALHOST:{port}\r\nConnection: close\r\n\r\n",
  },
  { name: "no host", raw: "GET /routines/{token}.ics HTTP/1.0\r\n\r\n" },
  {
    name: "origin",
    raw: "GET /routines/{token}.ics HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://example.test\r\nConnection: close\r\n\r\n",
  },
  {
    name: "empty origin",
    raw: "GET /routines/{token}.ics HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: \r\nConnection: close\r\n\r\n",
  },
  {
    name: "post",
    raw: "POST /routines/{token}.ics HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
  },
  {
    name: "put other host",
    raw: "PUT /routines/{token}.ics HTTP/1.1\r\nHost: 127.0.0.1:2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
  },
  { name: "head", raw: "HEAD /routines/{token}.ics HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n" },
  {
    name: "wrong token",
    raw: "GET /routines/wrong.ics HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
  },
  {
    name: "longer token",
    raw: "GET /routines/{token}x.ics HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
  },
  { name: "slash", raw: "GET /routines/{token}.ics/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n" },
  { name: "root", raw: "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n" },
  {
    name: "dot segments",
    raw: "GET /x/../routines/{token}.ics HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
  },
  {
    name: "absolute form",
    raw: "GET http://127.0.0.1:{port}/routines/{token}.ics HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
  },
  {
    name: "agent",
    raw: "GET /routines/{token}.ics?agent=a1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
  },
  {
    name: "agent encoded",
    raw: "GET /routines/{token}.ics?agent=a%31&x=1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
  },
  {
    name: "agent plus",
    raw: "GET /routines/{token}.ics?agent=a+1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
  },
  {
    name: "agent twice",
    raw: "GET /routines/{token}.ics?agent=a1&agent=boom HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
  },
  {
    name: "agent empty",
    raw: "GET /routines/{token}.ics?agent= HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
  },
  {
    name: "agent missing",
    raw: "GET /routines/{token}.ics?agent=missing HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
  },
  {
    name: "agent fails",
    raw: "GET /routines/{token}.ics?agent=boom HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
  },
  {
    name: "head missing",
    raw: "HEAD /routines/{token}.ics?agent=missing HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
  },
];

/// The feed document of the server steps: what the Rust replay gives for the same agent.
function testDocument(asked: (string | null)[]) {
  return (agentId: string | null) => {
    asked.push(agentId);
    if (agentId === null) return Effect.succeed("BEGIN:VCALENDAR\r\nALL\r\nEND:VCALENDAR\r\n");
    if (agentId === "a1") return Effect.succeed("BEGIN:VCALENDAR\r\nAGENT:Ännä 🙂\r\nEND:VCALENDAR\r\n");
    if (agentId === "boom") return Effect.fail(new RoutineFeedFailed({ cause: new Error("The document failed.") }));
    return Effect.fail(new RoutineFeedAgentNotFound());
  };
}

function parseResponse(raw: Buffer): Json {
  const split = raw.indexOf("\r\n\r\n");
  if (split < 0) return { incomplete: raw.toString("latin1") };
  const lines = raw.subarray(0, split).toString("latin1").split("\r\n");
  const status = Number(lines[0]?.split(" ")[1]);
  const headers = new Map<string, string>();
  for (const line of lines.slice(1)) {
    const colon = line.indexOf(":");
    const name = line.slice(0, colon).trim().toLowerCase();
    if (!headers.has(name)) headers.set(name, line.slice(colon + 1).trim());
  }
  let body = raw.subarray(split + 4);
  if (headers.get("transfer-encoding") === "chunked") {
    const parts: Buffer[] = [];
    let rest = body;
    for (;;) {
      const end = rest.indexOf("\r\n");
      const size = Number.parseInt(rest.subarray(0, end).toString("latin1"), 16);
      if (!size) break;
      parts.push(rest.subarray(end + 2, end + 2 + size));
      rest = rest.subarray(end + 2 + size + 2);
    }
    body = Buffer.concat(parts);
  }
  return {
    status,
    contentType: headers.get("content-type") ?? null,
    cacheControl: headers.get("cache-control") ?? null,
    contentLength: status === 200 ? (headers.get("content-length") ?? null) : undefined,
    body: body.toString("utf8"),
  };
}

function exchange(port: number, raw: string): Promise<Json> {
  return new Promise((resolve) => {
    const socket = createConnection({ host: "127.0.0.1", port });
    const chunks: Buffer[] = [];
    let failed: string | null = null;
    socket.on("data", (chunk: Buffer) => chunks.push(chunk));
    socket.on("error", (error: NodeJS.ErrnoException) => {
      failed = error.code ?? "error";
    });
    socket.on("close", () => {
      resolve(failed === "ECONNREFUSED" ? { refused: true } : parseResponse(Buffer.concat(chunks)));
    });
    socket.on("connect", () => socket.write(raw));
  });
}

function listenOn(server: Server, port: number): Promise<number> {
  return new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, "127.0.0.1", () => {
      const address = server.address();
      resolve(typeof address === "object" && address ? address.port : 0);
    });
  });
}

function closeServer(server: Server): Promise<void> {
  return new Promise((resolve) => server.close(() => resolve()));
}

async function freePort(): Promise<number> {
  const probe = createServer();
  const port = await listenOn(probe, 0);
  await closeServer(probe);
  return port;
}

class Recorder {
  readonly steps: Json[] = [];
  readonly ports = new Map<number, string>();
  readonly tokens = new Map<string, string>([[FIXED_TOKEN, "fixed"]]);
  readonly asked: (string | null)[] = [];
  root = "";
  path = "";
  server!: RoutineFeedServer;

  portLabel(port: number): string {
    let label = this.ports.get(port);
    if (!label) {
      label = `P${this.ports.size + 1}`;
      this.ports.set(port, label);
    }
    return label;
  }

  tokenLabel(token: string): string {
    let label = this.tokens.get(token);
    if (!label) {
      label = /^[A-Za-z0-9_-]{43}$/u.test(token) ? `T${this.tokens.size}` : `bad:${token}`;
      this.tokens.set(token, label);
    }
    return label;
  }

  status(value: Json): Json {
    if (value?.url === null) return { url: null };
    const match = /^http:\/\/127\.0\.0\.1:(\d+)\/routines\/([^/]+)\.ics$/u.exec(String(value?.url));
    if (!match) return { unexpected: value };
    return { url: { port: this.portLabel(Number(match[1])), token: this.tokenLabel(String(match[2])) } };
  }

  file(): Json {
    let text: string;
    try {
      text = readFileSync(this.path, "utf8");
    } catch {
      return null;
    }
    try {
      const parsed = JSON.parse(text);
      if (parsed?.version !== 1 || typeof parsed.token !== "string" || typeof parsed.port !== "number")
        return { text: this.labelled(text) };
      return {
        keys: Object.keys(parsed),
        version: parsed.version,
        token: this.tokenLabel(cipher.decrypt(Buffer.from(parsed.token, "base64"))),
        sealedIsStandardBase64: Buffer.from(parsed.token, "base64").toString("base64") === parsed.token,
        port: this.portLabel(parsed.port),
        newline: text.endsWith("}\n"),
      };
    } catch {
      return { text: this.labelled(text) };
    }
  }

  open(root: string, path: string): void {
    this.root = root;
    this.path = path;
    this.server = new RoutineFeedServer({ path, cipher, document: testDocument(this.asked) });
    registrations.clear();
    registerIpcGroup("routineFeed", routineFeedIpcHandlers({ routineFeed: this.server }).routineFeed);
  }

  rooted(text: string): string {
    return text
      .split(this.root)
      .join("<root>")
      .replace(/\.[0-9a-f-]{36}\.tmp/gu, ".<uuid>.tmp");
  }

  async call(channel: string): Promise<Json> {
    const listener = registrations.get(channel);
    if (!listener) throw new Error(`No handler for ${channel}.`);
    try {
      const result = await listener(TRUSTED);
      this.steps.push({ kind: "call", channel, result: this.status(result), file: this.file() });
      return result;
    } catch (error) {
      if (!(error instanceof Error)) throw error;
      const reference = /^Error\[ref:(.+)\]$/u.exec(error.name)?.[1] ?? null;
      this.steps.push({
        kind: "call",
        channel,
        error: { message: this.rooted(error.message), reference },
        status: this.status(await Effect.runPromise(this.server.status())),
        file: this.file(),
      });
      return undefined;
    }
  }

  async start(): Promise<void> {
    await Effect.runPromise(this.server.start());
    this.steps.push({
      kind: "start",
      status: this.status(await Effect.runPromise(this.server.status())),
      file: this.file(),
    });
  }

  async stop(): Promise<void> {
    await Effect.runPromise(this.server.stop());
    this.steps.push({ kind: "stop", status: this.status(await Effect.runPromise(this.server.status())) });
  }

  store(stored: Json, label: string): void {
    const text = typeof stored === "string" ? stored : `${JSON.stringify(stored)}\n`;
    mkdirSync(join(this.path, ".."), { recursive: true });
    writeFileSync(this.path, text);
    this.steps.push({ kind: "store", label, text: this.labelled(text) });
  }

  labelled(text: string): string {
    return text.replace(/"port":(\s*)(\d+)/gu, (whole, space: string, digits: string) => {
      const label = this.ports.get(Number(digits));
      return label ? `"port":${space}"<${label}>"` : whole;
    });
  }

  async http(url: Json, names: string[] | null = null): Promise<void> {
    const status = await Effect.runPromise(this.server.status());
    const match = /^http:\/\/127\.0\.0\.1:(\d+)\/routines\/([^/]+)\.ics$/u.exec(String(url ?? status.url));
    if (!match) throw new Error("The feed has no URL.");
    const port = Number(match[1]);
    const token = String(match[2]);
    const exchanges: Json[] = [];
    for (const request of REQUESTS) {
      if (names && !names.includes(request.name)) continue;
      this.asked.length = 0;
      const response = await exchange(
        port,
        request.raw.replaceAll("{port}", String(port)).replaceAll("{token}", token),
      );
      exchanges.push({ name: request.name, response, asked: [...this.asked] });
    }
    this.steps.push({
      kind: "http",
      port: this.portLabel(port),
      token: this.tokenLabel(token),
      names: names ?? REQUESTS.map((request) => request.name),
      exchanges,
    });
  }
}

async function recordServer(): Promise<{ requests: Json[]; steps: Json[]; ports: Json }> {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "codebot-routine-feed-")));
  const recorder = new Recorder();
  const blocker = createServer();
  try {
    const free = await freePort();
    const taken = await listenOn(blocker, 0);
    recorder.ports.set(free, "free");
    recorder.ports.set(taken, "taken");
    const path = join(root, "data", "codebot-routine-feed-v1.json");
    recorder.open(root, path);
    recorder.steps.push({ kind: "open", path: "<root>/data/codebot-routine-feed-v1.json" });

    await recorder.start();
    await recorder.call("routine-feed:get");
    await recorder.call("routine-feed:create");
    const first = (await Effect.runPromise(recorder.server.status())).url;
    await recorder.call("routine-feed:create");
    await recorder.http(null, ["get", "head"]);
    await recorder.http(first, ["get"]);
    await recorder.stop();
    await recorder.start();
    await recorder.call("routine-feed:get");
    const removed = (await Effect.runPromise(recorder.server.status())).url;
    await recorder.call("routine-feed:remove");
    await recorder.http(removed, ["get"]);
    await recorder.call("routine-feed:remove");

    recorder.store({ version: 1, token: cipher.encrypt(FIXED_TOKEN).toString("base64"), port: taken }, "taken port");
    await recorder.start();
    await recorder.stop();
    recorder.store("{", "not JSON");
    await recorder.start();
    recorder.store({ version: 2, token: cipher.encrypt(FIXED_TOKEN).toString("base64"), port: free }, "version 2");
    await recorder.start();
    recorder.store({ version: 1, token: Buffer.from("nope").toString("base64"), port: free }, "sealed by another key");
    await recorder.start();
    recorder.store({ version: 1, token: "", port: free }, "empty token");
    await recorder.start();
    recorder.store(
      { version: 1, token: cipher.encrypt(FIXED_TOKEN).toString("base64"), port: 70_000 },
      "port too high",
    );
    await recorder.start();
    recorder.store(
      `\n  {"port": ${free}, "token": "${cipher.encrypt(FIXED_TOKEN).toString("base64url")}", "version": 1.0, "extra": [1]}  \n`,
      "url-safe token, other order",
    );
    await recorder.start();
    await recorder.stop();
    recorder.store({ version: 1, token: cipher.encrypt(FIXED_TOKEN).toString("base64"), port: free }, "free port");
    await recorder.start();
    await recorder.http(null);
    await recorder.call("routine-feed:create");
    rmSync(path);
    mkdirSync(join(path, "inside"), { recursive: true });
    recorder.steps.push({ kind: "block", what: "the feed file is a folder" });
    await recorder.call("routine-feed:create");
    await recorder.call("routine-feed:remove");
    await recorder.stop();

    const blocked = join(root, "blocked");
    writeFileSync(blocked, "not a folder");
    recorder.open(root, join(blocked, "codebot-routine-feed-v1.json"));
    recorder.steps.push({ kind: "open", path: "<root>/blocked/codebot-routine-feed-v1.json" });
    await recorder.call("routine-feed:create");
    await recorder.stop();
  } finally {
    await Effect.runPromise(recorder.server.stop());
    await closeServer(blocker);
    rmSync(root, { recursive: true, force: true });
  }
  return { requests: REQUESTS, steps: recorder.steps, ports: [...recorder.ports.values()] };
}

describe("routine feed parity fixtures", () => {
  it("records the Electron answers", async () => {
    const ics = icsCases();
    vi.useFakeTimers({ toFake: ["Date"] });
    let documentCases: Json[];
    try {
      documentCases = await documents();
    } finally {
      vi.useRealTimers();
    }
    const server = await recordServer();
    const text = `${JSON.stringify({ ics, source: SOURCE, documents: documentCases, server }, null, 1)}\n`;
    if (process.env.CODEBOT_WRITE_ROUTINE_FEED_FIXTURES === "1") {
      mkdirSync(join(FIXTURES, ".."), { recursive: true });
      writeFileSync(FIXTURES, text);
      return;
    }
    expect(JSON.parse(readFileSync(FIXTURES, "utf8"))).toEqual(JSON.parse(text));
  }, 60_000);
});
