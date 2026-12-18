// The agent-memory store as the agent code uses it, and the one place that picks the implementation.
// Default: the TypeScript `AgentMemoryStore` on `node:sqlite`. With CODEBOT_RUST_DB_MEMORY on, the main process
// registers a factory (src/main/rust-bridge/db-memory.ts) that returns a store backed by the Rust `db:memory.*`
// endpoints. Both are synchronous, so no caller changes (see 69bec9a41:docs/rust-migration/main-db-plan.md, "Sync bridge").

import { AGENT_MEMORY_CONTEXT_BUDGET_BYTES, essentialMemoryBytes } from "@codebot/contracts/agent-memory-context";
import type {
  AgentMemory,
  AgentMemorySelection,
  AgentMemorySelectionChange,
  AgentMemorySelectionState,
} from "@codebot/contracts/ipc";
import {
  type AgentMemoryListPage,
  type AgentMemorySearchResult,
  AgentMemoryStore,
  type SaveAutomaticMemoryInput,
} from "./agent-memory-store";
import type { CodeBotDatabase } from "./codebot-database";
import { outsideTsTransaction, routedBackend } from "./database/area-route";

/** A staged `remember` tool call (see `AgentMemories.#commitRemember`). */
export interface RememberCommit {
  agentId: string;
  memoryId?: string;
  text: string;
  sourceTurnId: string;
  expectedSelectionRevision?: number;
  duplicate?: { memoryId: string; expectedRevision: number };
  inclusion: "essential" | "searchable";
  site?: string;
  createdMemories: readonly string[];
}

export interface AgentMemoryBackend {
  limit(): number;
  list(agentId: string): AgentMemory[];
  get(agentId: string, memoryId: string): AgentMemory | null;
  createManual(agentId: string, text: string): AgentMemory;
  updateManual(agentId: string, memoryId: string, text: string): AgentMemory;
  saveAutomatic(input: SaveAutomaticMemoryInput): AgentMemory | null;
  delete(agentId: string, memoryId: string, expectedUpdatedAt?: string | null): boolean;
  clear(agentId: string): number;
  duplicate(sourceAgentId: string, targetAgentId: string): AgentMemory[];
  forHost(agentId: string, hostname: string, limit?: number): AgentMemory[];
  listSelections(agentId: string): AgentMemorySelection[];
  getSelection(agentId: string, memoryId: string): AgentMemorySelection | null;
  selectionState(agentId: string): AgentMemorySelectionState;
  setInclusions(
    agentId: string,
    changes: readonly AgentMemorySelectionChange[],
    actor: "user" | "agent",
  ): AgentMemorySelectionState;
  initializeSelection(agentId: string): void;
  search(agentId: string, query: string, limit?: number): AgentMemorySearchResult;
  listPage(agentId: string, after?: string | null): AgentMemoryListPage;
  withMemoryTransaction<T>(operation: () => T): T;
  /** Rust only: the whole commit in one transaction (the TS store runs the steps inside `withMemoryTransaction`). */
  commitRemember?(commit: RememberCommit): boolean;
}

export type AgentMemoryBackendFactory = (limit: (() => number) | undefined) => AgentMemoryBackend;

let factory: AgentMemoryBackendFactory | null = null;

/** Called once at startup when CODEBOT_RUST_DB_MEMORY is on. `null` restores the TypeScript store. */
export function setAgentMemoryBackendFactory(next: AgentMemoryBackendFactory | null): void {
  factory = next;
}

/** The memory switch is on AND no TS transaction is open on this database (see database/area-route.ts). */
function memoryGoToRust(database: Pick<CodeBotDatabase, "connection">): boolean {
  return factory !== null && outsideTsTransaction(database);
}

export function createAgentMemoryBackend(database: CodeBotDatabase, limit?: () => number): AgentMemoryBackend {
  const ts = new AgentMemoryStore(database, limit);
  if (!factory) return ts;
  // Every call picks Rust or TS when it is made, so a save step that opens later falls back to the TS store.
  return routedBackend<AgentMemoryBackend>(ts, factory(limit), () => memoryGoToRust(database));
}

/**
 * `AgentMemories.#commitRemember`: apply one staged `remember` call in a single transaction. A refused precondition
 * changes nothing. The Rust store runs the same steps inside Rust (`db:memory.commitRemember`).
 */
export function commitRemember(memories: AgentMemoryBackend, commit: RememberCommit): void {
  if (memories.commitRemember) {
    memories.commitRemember(commit);
    return;
  }
  const created = new Set(commit.createdMemories);
  const essentialFor = (agentId: string) => {
    const ids = new Set(
      memories
        .listSelections(agentId)
        .filter((entry) => entry.inclusion === "essential")
        .map((entry) => entry.memoryId),
    );
    return memories.list(agentId).filter((memory) => ids.has(memory.id));
  };
  memories.withMemoryTransaction(() => {
    const duplicate = memories
      .list(commit.agentId)
      .find((memory) => memory.id !== commit.memoryId && memory.text === commit.text);
    const duplicateSelection = duplicate ? memories.getSelection(commit.agentId, duplicate.id) : null;
    if (commit.duplicate) {
      if (
        duplicate?.id !== commit.duplicate.memoryId ||
        duplicateSelection?.revision !== commit.duplicate.expectedRevision
      )
        return;
    } else if (duplicate && !created.has(duplicate.id)) return;
    if (duplicateSelection?.userControlled && duplicateSelection.inclusion !== commit.inclusion) return;
    if (commit.memoryId) {
      const current = memories.get(commit.agentId, commit.memoryId);
      const selection = memories.getSelection(commit.agentId, commit.memoryId);
      if (
        !current ||
        !selection ||
        selection.revision !== commit.expectedSelectionRevision ||
        (duplicate && selection.userControlled)
      )
        return;
      if (commit.inclusion === "searchable" && selection.inclusion === "essential") {
        memories.setInclusions(
          commit.agentId,
          [{ memoryId: current.id, inclusion: "searchable", expectedRevision: selection.revision }],
          "agent",
        );
      }
    }
    const memory = memories.saveAutomatic({
      agentId: commit.agentId,
      ...(commit.memoryId ? { memoryId: commit.memoryId } : {}),
      text: commit.text,
      sourceTurnId: commit.sourceTurnId,
      ...(commit.site ? { site: commit.site } : {}),
    });
    if (!memory) return;
    const selection = memories.getSelection(commit.agentId, memory.id);
    if (!selection || selection.inclusion === commit.inclusion || selection.userControlled) return;
    const next = [...essentialFor(commit.agentId), memory];
    if (commit.inclusion === "essential" && essentialMemoryBytes(next) > AGENT_MEMORY_CONTEXT_BUDGET_BYTES) return;
    memories.setInclusions(
      commit.agentId,
      [{ memoryId: memory.id, inclusion: commit.inclusion, expectedRevision: selection.revision }],
      "agent",
    );
  });
}
