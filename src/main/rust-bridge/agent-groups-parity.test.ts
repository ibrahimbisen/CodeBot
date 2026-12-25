// @vitest-environment node
// biome-ignore-all lint/plugin: JSON payloads cross the bridge as generic records.
// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: fixture data is plain JSON; the service stubs are partial.
// Makes the fixtures of the Tauri app's agent data channels (crates/core/tests/agent_groups/fixtures.json):
// `agentMemories`, `channelMemories` and `sharedTables`. The real Electron handlers (memory-handlers.ts,
// channel-memory-handlers.ts, shared-table-handlers.ts, bound with `registerIpcGroup` through `handleTrusted`, so errors
// carry Electron's reference) run over the real services (`AgentMemories`, `ChannelService`, `AgentTables` with the
// TypeScript agent database host) on a temporary data folder. Each step records the payload, the result or the error
// (text and reference) and the `agent:event` events. `crates/core/tests/agent_groups_parity.rs` replays the steps
// through `codebot_core::agent_groups` on a fresh Rust data folder and requires the same results, events and table
// dumps (ids made up at run time are compared by order of first appearance).
// Run with CODEBOT_WRITE_AGENT_GROUPS_FIXTURES=1 to write the file (Node 24). Without it the test checks it is current.
import { type ChildProcess, spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import type { AgentEvent } from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { Effect } from "effect";
import { afterAll, describe, expect, it, vi } from "vitest";
import { AgentMemories } from "../../backend/agent/agent-memories";
import type {
  AgentDatabaseHostMessage,
  AgentDatabaseHostProcess,
} from "../../backend/agent-data/agent-database-protocol";
import { AgentDatabaseSupervisor } from "../../backend/agent-data/agent-database-supervisor";
import { AgentTables } from "../../backend/agent-data/agent-tables";
import { ChannelService } from "../../backend/channel-service";
import { CodeBotDatabase } from "../../backend/codebot-database";
import { channelMemoryIpcHandlers } from "../ipc/channel-memory-handlers";
import { registerIpcGroup } from "../ipc/define-ipc-group";
import { memoryIpcHandlers } from "../ipc/memory-handlers";
import { sharedTableIpcHandlers } from "../ipc/shared-table-handlers";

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

// Ids made with `randomUUID` are counters (the Rust side makes real ones; the replay compares them by first appearance).
vi.mock("node:crypto", async (importOriginal) => {
  const original = await importOriginal<typeof import("node:crypto")>();
  let counter = 0;
  return { ...original, randomUUID: () => `uuid-${String(++counter).padStart(6, "0")}` };
});

const FIXTURES = join(
  import.meta.dirname,
  "..",
  "..",
  "..",
  "crates",
  "core",
  "tests",
  "agent_groups",
  "fixtures.json",
);
const HOST = resolve(import.meta.dirname, "..", "..", "backend", "agent-data", "agent-database-host.ts");
const TRUSTED = { senderFrame: { url: "codebot-app://app/index.html" }, sender: { id: 1 } };

type Step =
  | { kind: "clock"; now: string }
  | { kind: "sql"; sql: string; params: (string | number | null)[] }
  | { kind: "agentSql"; sql: string }
  | { kind: "memoryLimit"; limit: number }
  | {
      kind: "call";
      channel: string;
      payload: unknown;
      result?: unknown;
      error?: { message: string; reference: string | null };
      events: { channel: string; payload: unknown }[];
    }
  | { kind: "dump"; tables: Record<string, Record<string, unknown>[]> };

const json = <T>(value: T): T => JSON.parse(JSON.stringify(value ?? null));

const children: ChildProcess[] = [];

function stdioHost(): AgentDatabaseHostProcess {
  const child = spawn(
    process.platform === "win32" ? "node.exe" : "node",
    ["--disable-warning=ExperimentalWarning", HOST],
    {
      stdio: ["pipe", "pipe", "inherit"],
    },
  );
  children.push(child);
  const listeners: ((message: AgentDatabaseHostMessage) => void)[] = [];
  createInterface({ input: child.stdout }).on("line", (line) => {
    const message: AgentDatabaseHostMessage = JSON.parse(line);
    for (const listener of listeners) listener(message);
  });
  return {
    send: (request) => child.stdin.write(`${JSON.stringify(request)}\n`),
    onMessage: (listener) => listeners.push(listener),
    onExit: (listener) => child.once("exit", (code) => listener(code)),
    kill: () => child.kill("SIGKILL"),
  };
}

const DUMPS: Record<string, string> = {
  projection_agent_memories: "SELECT * FROM projection_agent_memories ORDER BY agent_id, created_at, rowid",
  agent_memory_selections: "SELECT * FROM agent_memory_selections ORDER BY rowid",
  projection_channel_memories: "SELECT * FROM projection_channel_memories ORDER BY channel_id, created_at, rowid",
  orchestration_events:
    "SELECT * FROM orchestration_events WHERE aggregate_type IN ('agent-memory', 'channel-memory') ORDER BY sequence",
  orchestration_command_receipts: "SELECT * FROM orchestration_command_receipts ORDER BY rowid",
};

class Recorder {
  readonly steps: Step[] = [];
  readonly events: { channel: string; payload: unknown }[] = [];
  limit = 256;
  readonly database: CodeBotDatabase;
  readonly sharedRoot: string;

  constructor(database: CodeBotDatabase, sharedRoot: string) {
    this.database = database;
    this.sharedRoot = sharedRoot;
  }

  emit(event: AgentEvent): void {
    this.events.push({ channel: "agent:event", payload: json({ serverId: "local", event }) });
  }

  clock(now: string): void {
    vi.setSystemTime(new Date(now));
    this.steps.push({ kind: "clock", now });
  }

  sql(sql: string, ...params: (string | number | null)[]): void {
    this.database.connection.prepare(sql).run(...params);
    this.steps.push({ kind: "sql", sql, params });
  }

  agentSql(sql: string): void {
    mkdirSync(join(this.sharedRoot, "Data"), { recursive: true });
    const database = new DatabaseSync(join(this.sharedRoot, "Data", "agent-data.db"));
    try {
      database.exec(sql);
    } finally {
      database.close();
    }
    this.steps.push({ kind: "agentSql", sql });
  }

  memoryLimit(limit: number): void {
    this.limit = limit;
    this.steps.push({ kind: "memoryLimit", limit });
  }

  async call(channel: string, payload: unknown): Promise<unknown> {
    const listener = registrations.get(channel);
    if (!listener) throw new Error(`No handler for ${channel}.`);
    this.events.length = 0;
    try {
      const result = json(await listener(TRUSTED, payload));
      this.steps.push({ kind: "call", channel, payload, result, events: [...this.events] });
      return result;
    } catch (error) {
      if (!(error instanceof Error)) throw error;
      const reference = /^Error\[ref:(.+)\]$/u.exec(error.name)?.[1] ?? null;
      this.steps.push({
        kind: "call",
        channel,
        payload,
        error: { message: error.message, reference },
        events: [...this.events],
      });
      return undefined;
    }
  }

  dump(): void {
    const tables: Record<string, Record<string, unknown>[]> = {};
    for (const [table, query] of Object.entries(DUMPS))
      tables[table] = json(this.database.connection.prepare(query).all());
    this.steps.push({ kind: "dump", tables });
  }
}

const local = (payload: unknown) => ({ serverId: "local", payload });
const at = (clock: string) => `2026-11-01T${clock}.000Z`;

async function record(): Promise<Step[]> {
  const root = mkdtempSync(join(tmpdir(), "codebot-agent-groups-"));
  const database = new CodeBotDatabase(join(root, "user-data"));
  await Effect.runPromise(database.initialize());
  const recorder = new Recorder(database, join(root, "CodeBot", "Shared"));
  const requireKnownAgent = (agentId: string) => {
    const agent = database.listAgents().find((candidate) => candidate.id === agentId);
    if (!agent) throw new Error(sourceText("error.agent.unknown", { id: agentId }));
    return agent;
  };
  const memories = new AgentMemories({
    store: { database } as never,
    conversation: { requireKnownAgent, unloadAgentThreads: () => undefined } as never,
    emit: (event) => recorder.emit(event),
    emitError: () => undefined,
    limit: () => recorder.limit,
  });
  const channels = new ChannelService(
    database,
    {} as never,
    {} as never,
    {
      memoriesChanged: (channelId: string) => recorder.emit({ type: "channel-memories-changed", channelId }),
    } as never,
  );
  const tables = new AgentTables({
    sharedRoot: join(root, "CodeBot", "Shared"),
    supervisor: new AgentDatabaseSupervisor({ spawnHost: stdioHost }),
  });
  // `AgentService`'s methods behind these handlers (they pass the call on).
  const service = {
    listMemories: (agentId: string) => memories.list(agentId),
    getMemorySelection: (agentId: string) => memories.selectionState(agentId),
    setMemoryInclusion: (input: never) => memories.setInclusions(input),
    createMemory: (input: never) => memories.create(input),
    updateMemory: (input: never) => memories.update(input),
    deleteMemory: (input: never) => memories.delete(input),
    clearMemories: (agentId: string) => memories.clear(agentId),
    listChannelMemories: (channelId: string) => channels.listMemories(channelId),
    createChannelMemory: (input: never) => channels.createMemory(input),
    updateChannelMemory: (input: never) => channels.updateMemory(input),
    deleteChannelMemory: (input: never) => channels.deleteMemory(input),
    clearChannelMemories: (channelId: string) => channels.clearMemories(channelId),
    listTables: () => tables.listShared().pipe(Effect.mapError((cause) => ({ cause }))),
    deleteTable: (input: { name: string }) =>
      tables.removeAsUser(input.name).pipe(Effect.mapError((cause) => ({ cause }))),
  };
  const remoteServers = {
    supportsCapability: () => false,
    request: () => Effect.fail(new Error("Remote server not found.")),
  };
  registerIpcGroup("agentMemories", memoryIpcHandlers({ service, remoteServers } as never).agentMemories);
  registerIpcGroup("channelMemories", channelMemoryIpcHandlers({ service, remoteServers } as never).channelMemories);
  registerIpcGroup("sharedTables", sharedTableIpcHandlers({ service, remoteServers } as never).sharedTables);

  try {
    await agentMemoryScenario(recorder);
    await channelMemoryScenario(recorder);
    await sharedTableScenario(recorder);
    return recorder.steps;
  } finally {
    tables.dispose();
    database.close();
    rmSync(root, { recursive: true, force: true });
  }
}

async function agentMemoryScenario(r: Recorder): Promise<void> {
  r.clock(at("08:00:00"));
  for (const [order, id] of ["agent-a", "agent-b"].entries())
    r.sql(
      "INSERT INTO projection_agents (agent_id, thread_id, model, updated_at, sort_order, agent_json, last_event_sequence) VALUES (?, NULL, 'gpt', NULL, ?, ?, 0)",
      id,
      order,
      JSON.stringify({ id, name: id }),
    );
  // The payload checks, in Electron's order.
  await r.call("agent:list-memories", []);
  await r.call("agent:list-memories", { payload: "agent-a" });
  await r.call("agent:list-memories", { serverId: "  ", payload: "agent-a" });
  await r.call("agent:list-memories", { serverId: "s".repeat(129), payload: "agent-a" });
  await r.call("agent:list-memories", local(undefined));
  await r.call("agent:list-memories", local("a".repeat(129)));
  await r.call("agent:list-memories", local("😀".repeat(65)));
  await r.call("agent:list-memories", local("nobody"));
  await r.call("agent:list-memories", local("ECONNRESET"));
  await r.call("agent:create-memory", local("agent-a"));
  await r.call("agent:create-memory", local({ agentId: "agent-a", text: "  ﻿ " }));
  await r.call("agent:create-memory", local({ agentId: "agent-a", text: "x".repeat(501) }));
  await r.call("agent:create-memory", local({ text: "x" }));
  await r.call("agent:update-memory", local({ agentId: "agent-a", text: "x" }));
  await r.call("agent:update-memory", local(null));
  await r.call("agent:delete-memory", local({ agentId: "agent-a" }));
  await r.call("agent:delete-memory", 5);
  await r.call("agent:set-memory-inclusion", local({ agentId: "agent-a", changes: [] }));
  await r.call(
    "agent:set-memory-inclusion",
    local({ agentId: "agent-a", changes: [{ memoryId: "m", inclusion: "x", expectedRevision: 0 }] }),
  );
  await r.call(
    "agent:set-memory-inclusion",
    local({
      agentId: "agent-a",
      changes: [
        { memoryId: "m", inclusion: "essential", expectedRevision: 0 },
        { memoryId: "m", inclusion: "searchable", expectedRevision: 0 },
      ],
    }),
  );
  await r.call("agent:create-memory", local({ agentId: "nobody", text: "x" }));

  // Create, list, read the selection.
  await r.call("agent:list-memories", local("agent-a"));
  const tea = (await r.call("agent:create-memory", local({ agentId: "agent-a", text: "  Likes green tea  " }))) as {
    id: string;
  };
  r.clock(at("08:00:01"));
  const unicode = (await r.call(
    "agent:create-memory",
    local({ agentId: "agent-a", text: `${"é😀".repeat(166)}xy` }),
  )) as {
    id: string;
  };
  await r.call("agent:create-memory", local({ agentId: "agent-a", text: "  Likes green tea  " }));
  await r.call("agent:create-memory", local({ agentId: "agent-a", text: "likes GREEN tea" }));
  await r.call("agent:list-memories", local("agent-a"));
  await r.call("agent:get-memory-selection", local("agent-a"));
  await r.call("agent:get-memory-selection", local("nobody"));

  // Selections: a change, a stale revision, the essential budget.
  await r.call(
    "agent:set-memory-inclusion",
    local({ agentId: "agent-a", changes: [{ memoryId: tea.id, inclusion: "essential", expectedRevision: 0 }] }),
  );
  await r.call(
    "agent:set-memory-inclusion",
    local({ agentId: "agent-a", changes: [{ memoryId: tea.id, inclusion: "searchable", expectedRevision: 0 }] }),
  );
  await r.call(
    "agent:set-memory-inclusion",
    local({ agentId: "agent-a", changes: [{ memoryId: "missing", inclusion: "essential", expectedRevision: 0 }] }),
  );
  const large: string[] = [];
  for (let index = 0; index < 18; index += 1) {
    r.clock(at(`08:01:${String(index).padStart(2, "0")}`));
    const memory = (await r.call(
      "agent:create-memory",
      local({ agentId: "agent-a", text: `${index} ${"w".repeat(480)}` }),
    )) as {
      id: string;
    };
    large.push(memory.id);
  }
  await r.call(
    "agent:set-memory-inclusion",
    local({
      agentId: "agent-a",
      changes: large.map((memoryId) => ({ memoryId, inclusion: "essential", expectedRevision: 0 })).slice(0, 18),
    }),
  );
  await r.call(
    "agent:set-memory-inclusion",
    local({
      agentId: "agent-a",
      changes: [
        { memoryId: unicode.id, inclusion: "essential", expectedRevision: 0 },
        { memoryId: tea.id, inclusion: "automatic", expectedRevision: 1 },
      ],
    }),
  );
  await r.call("agent:get-memory-selection", local("agent-a"));

  // Update and delete.
  r.clock(at("08:02:00"));
  await r.call("agent:update-memory", local({ agentId: "agent-a", memoryId: tea.id, text: "Likes black tea" }));
  await r.call("agent:update-memory", local({ agentId: "agent-a", memoryId: tea.id, text: "Likes black tea" }));
  await r.call("agent:update-memory", local({ agentId: "agent-a", memoryId: "missing", text: "x" }));
  await r.call("agent:update-memory", local({ agentId: "agent-b", memoryId: tea.id, text: "x" }));
  await r.call("agent:update-memory", local({ agentId: "agent-a", memoryId: unicode.id, text: "Likes black tea" }));
  await r.call("agent:delete-memory", local({ agentId: "agent-a", memoryId: unicode.id }));
  await r.call("agent:delete-memory", local({ agentId: "agent-a", memoryId: unicode.id }));
  await r.call("agent:delete-memory", local({ agentId: "agent-b", memoryId: tea.id }));
  r.dump();

  // The memory limit of the app preference.
  r.memoryLimit(64);
  for (let index = 0; index < 64; index += 1) {
    r.clock(at(`09:${String(Math.floor(index / 60)).padStart(2, "0")}:${String(index % 60).padStart(2, "0")}`));
    await r.call("agent:create-memory", local({ agentId: "agent-b", text: `fact ${index}` }));
  }
  await r.call("agent:create-memory", local({ agentId: "agent-b", text: "one more" }));
  await r.call("agent:list-memories", local("agent-b"));
  r.memoryLimit(256);
  await r.call("agent:create-memory", local({ agentId: "agent-b", text: "one more" }));

  // Clear: an agent without memories sends no event.
  r.clock(at("10:00:00"));
  r.sql(
    "INSERT INTO projection_agents (agent_id, thread_id, model, updated_at, sort_order, agent_json, last_event_sequence) VALUES ('agent-c', NULL, 'gpt', NULL, 2, ?, 0)",
    JSON.stringify({ id: "agent-c", name: "agent-c" }),
  );
  await r.call("agent:clear-memories", local("agent-c"));
  await r.call("agent:clear-memories", local("agent-b"));
  await r.call("agent:clear-memories", local("nobody"));
  await r.call("agent:list-memories", local("agent-b"));
  await r.call("agent:get-memory-selection", local("agent-b"));
  r.dump();
}

async function channelMemoryScenario(r: Recorder): Promise<void> {
  r.clock(at("11:00:00"));
  const channel = {
    id: "channel-1",
    name: "Ops",
    title: "",
    instructions: "",
    members: [{ agentId: "agent-a" }],
    leadAgentId: "agent-a",
    archived: false,
    revision: 1,
    createdAt: at("07:00:00"),
  };
  r.sql(
    "INSERT INTO projection_channels (channel_id, channel_json) VALUES (?, ?)",
    "channel-1",
    JSON.stringify(channel),
  );
  r.sql(
    "INSERT INTO projection_channels (channel_id, channel_json) VALUES (?, ?)",
    "channel-2",
    JSON.stringify({ ...channel, id: "channel-2", name: "Other" }),
  );
  await r.call("agent:channel-memories:list", local(""));
  await r.call("agent:channel-memories:list", local("missing"));
  await r.call("agent:channel-memories:list", local("channel-1"));
  await r.call("agent:channel-memories:create", local({ agentId: "agent-a", text: "x" }));
  await r.call("agent:channel-memories:create", local({ channelId: "channel-1", text: "" }));
  await r.call("agent:channel-memories:create", local({ channelId: "missing", text: "x" }));
  const first = (await r.call(
    "agent:channel-memories:create",
    local({ channelId: "channel-1", text: " Deploys on Fridays " }),
  )) as {
    id: string;
  };
  await r.call("agent:channel-memories:create", local({ channelId: "channel-1", text: " Deploys on Fridays " }));
  r.clock(at("11:00:01"));
  await r.call(
    "agent:channel-memories:update",
    local({ channelId: "channel-1", memoryId: first.id, text: "Deploys on Mondays" }),
  );
  await r.call(
    "agent:channel-memories:update",
    local({ channelId: "channel-1", memoryId: first.id, text: "Deploys on Mondays" }),
  );
  await r.call("agent:channel-memories:update", local({ channelId: "channel-2", memoryId: first.id, text: "x" }));
  await r.call("agent:channel-memories:update", local({ channelId: "channel-1", memoryId: "missing", text: "x" }));
  await r.call("agent:channel-memories:list", local("channel-1"));
  for (let index = 0; index < 32; index += 1) {
    r.clock(at(`11:01:${String(index).padStart(2, "0")}`));
    await r.call("agent:channel-memories:create", local({ channelId: "channel-2", text: `rule ${index}` }));
  }
  await r.call("agent:channel-memories:create", local({ channelId: "channel-2", text: "one more" }));
  await r.call("agent:channel-memories:delete", local({ channelId: "channel-1", memoryId: first.id }));
  await r.call("agent:channel-memories:delete", local({ channelId: "channel-1", memoryId: first.id }));
  await r.call("agent:channel-memories:delete", local({ channelId: "missing", memoryId: first.id }));
  await r.call("agent:channel-memories:delete", local({ channelId: "channel-1" }));
  await r.call("agent:channel-memories:clear", local("channel-1"));
  await r.call("agent:channel-memories:clear", local("channel-2"));
  await r.call("agent:channel-memories:clear", local("missing"));
  await r.call("agent:channel-memories:list", local("channel-2"));
  r.dump();
}

async function sharedTableScenario(r: Recorder): Promise<void> {
  r.clock(at("12:00:00"));
  // The first call makes the file and its owner table.
  await r.call("shared:list-tables", local(null));
  await r.call("shared:list-tables", { payload: null });
  r.agentSql(
    [
      'CREATE TABLE "Notes ""x""" (id INTEGER PRIMARY KEY, body TEXT)',
      "INSERT INTO \"Notes \"\"x\"\"\" (body) VALUES ('a'), ('b'), ('c')",
      "CREATE TABLE plain (id INTEGER)",
      "CREATE TABLE zeta (v REAL)",
      "INSERT INTO zeta VALUES (1.5)",
      "INSERT INTO codebot_metadata VALUES ('Notes \"x\"', 'agent-a', '2026-11-01T00:00:00.000Z')",
      "INSERT INTO codebot_metadata VALUES ('plain', '', '2026-11-01T00:00:00.000Z')",
      "INSERT INTO codebot_metadata VALUES ('gone', 'agent-b', '2026-11-01T00:00:00.000Z')",
    ].join(";\n"),
  );
  await r.call("shared:list-tables", local(null));
  await r.call("shared:delete-table", local({ name: "" }));
  await r.call("shared:delete-table", local({ name: "x".repeat(257) }));
  await r.call("shared:delete-table", local("plain"));
  await r.call("shared:delete-table", local({ name: "missing" }));
  await r.call("shared:delete-table", local({ name: "ECONNRESET" }));
  await r.call("shared:delete-table", local({ name: '  NOTES "X" ' }));
  await r.call("shared:delete-table", local({ name: "zeta" }));
  await r.call("shared:list-tables", local(null));
  const database = new DatabaseSync(join(r.sharedRoot, "Data", "agent-data.db"), { readOnly: true });
  try {
    const owners = json(
      database.prepare("SELECT table_name, owner_agent_id FROM codebot_metadata ORDER BY table_name").all(),
    );
    r.steps.push({ kind: "dump", tables: { codebot_metadata: owners } });
  } finally {
    database.close();
  }
}

afterAll(() => {
  for (const child of children) child.kill("SIGKILL");
});

describe("agent data channel parity fixtures", () => {
  it("records the Electron answers", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    let steps: Step[];
    try {
      steps = await record();
    } finally {
      vi.useRealTimers();
    }
    const text = `${JSON.stringify({ steps }, null, 1)}\n`;
    if (process.env.CODEBOT_WRITE_AGENT_GROUPS_FIXTURES === "1") {
      writeFileSync(FIXTURES, text);
      return;
    }
    expect(JSON.parse(readFileSync(FIXTURES, "utf8"))).toEqual(JSON.parse(text));
  }, 60_000);
});
