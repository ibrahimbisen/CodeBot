import { describe, expect, it } from "vitest";
import { loadPlacements } from "./project-placement-sync";

type Place = { parentId: string | null; beforeSectionId: string | null };
const place: Place = { parentId: "project:a", beforeSectionId: null };

function fake(saved: { placements: Record<string, Place>; updatedAt: string | null }) {
  const writes: unknown[] = [];
  return {
    writes,
    server: {
      read: async () => saved,
      write: async (placements: Record<string, Place>) => {
        writes.push(placements);
        return { placements, updatedAt: "now" };
      },
    },
  };
}

describe("loadPlacements", () => {
  it("moves the local places to a server that has none, once", async () => {
    const { server, writes } = fake({ placements: {}, updatedAt: null });
    expect(await loadPlacements(server, { b: place })).toEqual({ b: place });
    expect(writes).toEqual([{ b: place }]);
  });

  it("keeps the server places when the server has saved before", async () => {
    const { server, writes } = fake({ placements: { c: place }, updatedAt: "2026-12-16T00:00:00.000Z" });
    expect(await loadPlacements(server, { b: place })).toEqual({ c: place });
    expect(writes).toEqual([]);
  });

  it("writes nothing when there are no local places", async () => {
    const { server, writes } = fake({ placements: {}, updatedAt: null });
    expect(await loadPlacements(server, {})).toEqual({});
    expect(writes).toEqual([]);
  });
});
