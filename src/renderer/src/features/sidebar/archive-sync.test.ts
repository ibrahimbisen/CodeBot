import type { SidebarArchiveSnapshot } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import { archiveAfterRemoteChange, loadArchive } from "./archive-sync";

function fake(start: { agents: string[]; channels: string[] }) {
  const state = { agents: new Set(start.agents), channels: new Set(start.channels) };
  const writes: number[] = [];
  const snapshot = (): SidebarArchiveSnapshot => ({
    agents: [...state.agents],
    channels: [...state.channels],
    updatedAt: "2026-12-16T00:00:00.000Z",
  });
  return {
    writes,
    server: {
      read: async () => snapshot(),
      write: async ({ changes }: { changes: { kind: "agent" | "channel"; id: string; archived: boolean }[] }) => {
        writes.push(changes.length);
        for (const change of changes) {
          const list = change.kind === "agent" ? state.agents : state.channels;
          if (change.archived) list.add(change.id);
          else list.delete(change.id);
        }
        return snapshot();
      },
    },
  };
}

describe("loadArchive", () => {
  it("adds the archive of this computer to the server once, and keeps the server entries", async () => {
    const { server, writes } = fake({ agents: ["a2"], channels: [] });
    const saved = await loadArchive(server, { agents: new Set(["a1"]), channels: new Set(["c1"]) }, false);
    expect(saved.agents.sort()).toEqual(["a1", "a2"]);
    expect(saved.channels).toEqual(["c1"]);
    expect(writes).toEqual([2]);
  });

  it("keeps the server list after the first sync", async () => {
    const { server, writes } = fake({ agents: ["a2"], channels: [] });
    const saved = await loadArchive(server, { agents: new Set(["a1"]), channels: new Set() }, true);
    expect(saved.agents).toEqual(["a2"]);
    expect(writes).toEqual([]);
  });

  it("sends at most 500 changes in one request", async () => {
    const { server, writes } = fake({ agents: [], channels: [] });
    const many = new Set(Array.from({ length: 1201 }, (_, index) => `a${index}`));
    const saved = await loadArchive(server, { agents: many, channels: new Set() }, false);
    expect(saved.agents).toHaveLength(1201);
    expect(writes).toEqual([500, 500, 201]);
  });
});

describe("archiveAfterRemoteChange", () => {
  const saved = { agents: ["server"], channels: [], updatedAt: "2026-12-16T00:00:00.000Z" };
  const local = { agents: new Set(["local"]), channels: new Set(["c-local"]) };
  it("keeps the local ids until they moved to the server", () => {
    expect(archiveAfterRemoteChange(saved, local, false)).toEqual({
      agents: ["server", "local"],
      channels: ["c-local"],
    });
  });
  it("lets the server win after the move", () => {
    expect(archiveAfterRemoteChange(saved, local, true)).toEqual({ agents: ["server"], channels: [] });
  });
});
