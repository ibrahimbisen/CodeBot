// biome-ignore-all lint/plugin: JSON payloads cross the bridge as generic records.
// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: replies are JSON from the Rust core; the typed wrappers name the shape the parity fixtures pin.
// TypeScript facade over the `db:*` endpoints of codebot-core (crate codebot-db). Off unless CODEBOT_RUST_MAIN_DB=1
// (per-area switches, see `rustDbAreaEnabled` in ./db.ts). Same method names as the TS stores, but async: the bridge is a pipe.
//
//   const db = createRustMainDb((method, params) => bridge.request(method, params));
//   await db.init({ userData, appVersion });          // optional; the first call opens the database too
//   await db.memory.list("agent-1");
//
// With the flag on, `DatabaseCore` does not open codebot.db (database-core.ts), so every TS code path that still
// uses `database.connection` fails with a clear message until its slice is routed here. Slices done: memory (all),
// roster (all but hardDeleteAgent), usage (the price-free half).
import type {
  AgentMemory,
  AgentMemorySelection,
  AgentMemorySelectionChange,
  AgentMemorySelectionState,
} from "@codebot/contracts/ipc";
import {
  type AgentMemoryListPage,
  type AgentMemorySearchResult,
  AgentMemorySelectionError,
} from "../../backend/agent-memory-store";
import { RustBridgeRpcError } from "./client";

export type DbRequest = (method: string, params?: unknown) => Promise<unknown>;

const MEMORY_CODES = ["budget", "conflict", "user-controlled", "query", "missing"] as const;
type MemoryCode = (typeof MEMORY_CODES)[number];

function memoryCode(error: unknown): MemoryCode | undefined {
  if (!(error instanceof RustBridgeRpcError)) return undefined;
  const reason = (error.data as { reason?: unknown } | undefined)?.reason;
  return MEMORY_CODES.find((code) => code === reason);
}

export interface SaveAutomaticInput {
  agentId: string;
  memoryId?: string;
  text: string;
  sourceTurnId: string;
  expectedUpdatedAt?: string | null;
  expectedSelectionRevision?: number;
  site?: string | undefined;
}

export interface UsageTurn {
  agentId: string;
  sessionId: string;
  turnId: string;
  provider?: string;
  model?: string;
}

export interface SkillLoad {
  agentId: string;
  sessionId: string;
  turnId: string;
  itemId: string;
  provider: string;
  model: string;
  skill: string;
  tokens: number | null;
  /** `estimateUsageCost(...).cost`: the price list still lives in TypeScript. */
  cost: number | null;
  occurredAt: string;
}

export interface TurnModelUsage {
  provider: string;
  model: string;
  tokens: {
    uncachedInput: number | null;
    cachedInput: number | null;
    cacheCreation: number | null;
    output: number | null;
  };
}

export function createRustMainDb(request: DbRequest) {
  const call = async <T>(method: string, params?: unknown): Promise<T> => {
    try {
      return (await request(method, params)) as T;
    } catch (error) {
      const code = memoryCode(error);
      if (code && error instanceof Error) throw new AgentMemorySelectionError({ code, message: error.message });
      throw error;
    }
  };
  // `expectedUpdatedAt` has three states in Rust: absent, null, text. `undefined` must be left out of the JSON.
  const defined = <T extends Record<string, unknown>>(value: T): T =>
    Object.fromEntries(Object.entries(value).filter(([, entry]) => entry !== undefined)) as T;

  return {
    init: (input: { userData?: string; appVersion?: string | undefined } = {}) =>
      call<{ path: string }>("db:init", defined(input)),
    memory: {
      list: (agentId: string) => call<AgentMemory[]>("db:memory.list", { agentId }),
      get: (agentId: string, memoryId: string) => call<AgentMemory | null>("db:memory.get", { agentId, memoryId }),
      count: (agentId: string) => call<number>("db:memory.count", { agentId }),
      createManual: (agentId: string, text: string) => call<AgentMemory>("db:memory.createManual", { agentId, text }),
      updateManual: (agentId: string, memoryId: string, text: string) =>
        call<AgentMemory>("db:memory.updateManual", { agentId, memoryId, text }),
      saveAutomatic: (input: SaveAutomaticInput) =>
        call<AgentMemory | null>("db:memory.saveAutomatic", defined({ ...input })),
      delete: (agentId: string, memoryId: string, expectedUpdatedAt?: string | null) =>
        call<boolean>("db:memory.delete", defined({ agentId, memoryId, expectedUpdatedAt })),
      clear: (agentId: string) => call<number>("db:memory.clear", { agentId }),
      duplicate: (sourceAgentId: string, targetAgentId: string) =>
        call<AgentMemory[]>("db:memory.duplicate", { sourceAgentId, targetAgentId }),
      listForSites: (agentId: string, sites: readonly string[], limit: number) =>
        call<AgentMemory[]>("db:memory.listForSites", { agentId, sites, limit }),
      listSelections: (agentId: string) => call<AgentMemorySelection[]>("db:memory.listSelections", { agentId }),
      selectionState: (agentId: string) => call<AgentMemorySelectionState>("db:memory.selectionState", { agentId }),
      setInclusions: (agentId: string, changes: readonly AgentMemorySelectionChange[], actor: "user" | "agent") =>
        call<AgentMemorySelectionState>("db:memory.setInclusions", { agentId, changes, actor }),
      search: (agentId: string, query: string, limit = 5) =>
        call<AgentMemorySearchResult>("db:memory.search", { agentId, query, limit }),
      listPage: (agentId: string, after: string | null = null) =>
        call<AgentMemoryListPage>("db:memory.listPage", { agentId, after }),
    },
    roster: {
      // Agents cross the pipe as JSON text so the stored bytes equal what the TS store writes.
      list: async <T = unknown>(): Promise<T[]> =>
        (await call<{ agentsJson: string[] }>("db:roster.list")).agentsJson.map((text) => JSON.parse(text) as T),
      get: async <T = unknown>(agentId: string): Promise<T | undefined> => {
        const { agentJson } = await call<{ agentJson: string | null }>("db:roster.get", { agentId });
        return agentJson === null ? undefined : (JSON.parse(agentJson) as T);
      },
      unclaimedThreads: () => call<{ threadId: string; agentId: string }[]>("db:roster.unclaimedThreads"),
      latest: async (): Promise<unknown[]> =>
        (await call<{ agentsJson: string[] }>("db:roster.latest")).agentsJson.map(
          (text) => JSON.parse(text) as unknown,
        ),
      replaceAgents: async (
        commandId: string,
        agents: readonly { id: string }[],
        eventType: string,
        modelChange?: unknown,
      ): Promise<void> => {
        await call("db:roster.replace", {
          commandId,
          agentsJson: agents.map((agent) => JSON.stringify(agent)),
          eventType,
          payloadJson: JSON.stringify(modelChange ? { agents, modelChange } : { agents }),
        });
      },
    },
    usage: {
      collectionStartedAt: () => call<string>("db:usage.collectionStartedAt"),
      reroute: (turn: UsageTurn) => call<null>("db:usage.reroute", turn),
      turnModel: (turn: UsageTurn) => call<string | null>("db:usage.turnModel", turn),
      startTurn: (turn: UsageTurn) => call<null>("db:usage.startTurn", turn),
      recordSkillLoad: (sample: SkillLoad) => call<null>("db:usage.recordSkillLoad", sample),
      readTurn: (agentId: string, turnId: string, since: string) =>
        call<TurnModelUsage[]>("db:usage.readTurn", { agentId, turnId, since }),
    },
  };
}

/** @public Not called yet: the Rust bridge keeps it for the probe and wiring work. */
export type RustMainDb = ReturnType<typeof createRustMainDb>;
