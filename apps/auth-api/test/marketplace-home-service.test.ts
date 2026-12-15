import { describe, expect, it } from "vitest";
import { MemoryRateLimit } from "../src/bun/runtime/memory-rate-limit";
import { createPublicationSql, type Publication } from "../src/server/marketplace-publication";

const publication: Publication = {
  catalogVersion: "v1",
  skills: [
    {
      featured: true,
      id: "skill-a",
      versionId: "skill-a-1",
      icon: "skills/a.icon.svg",
      slug: "a",
      name: "A",
      description: "It's a skill.",
      category: "coding",
      version: 1,
      bundle: "skills/a.zip",
      bundleSha256: "00",
      files: ["SKILL.md"],
    },
  ],
  agents: [],
  retiredAgents: [],
};

describe("home service marketplace", () => {
  it("limits each key for its window and opens the next window", async () => {
    let now = 0;
    const limit = new MemoryRateLimit({ limit: 2, periodSeconds: 60, now: () => now });
    expect((await limit.limit({ key: "a" })).success).toBe(true);
    expect((await limit.limit({ key: "a" })).success).toBe(true);
    expect((await limit.limit({ key: "a" })).success).toBe(false);
    expect((await limit.limit({ key: "b" })).success).toBe(true);
    now = 60_000;
    expect((await limit.limit({ key: "a" })).success).toBe(true);
  });

  it("marks new listings verified only when asked and keeps the mark on a rerun", () => {
    const plain = createPublicationSql(publication, 1);
    const verified = createPublicationSql(publication, 1, { verified: true });
    expect(plain).toContain("NULL, 0, 1, 0, 1, 1, 1");
    expect(verified).toContain("NULL, 0, 1, 1, 1, 1, 1");
    expect(verified).not.toMatch(/ON CONFLICT\(id\) DO UPDATE SET[^;]*verified/u);
    expect(verified).toContain("'It''s a skill.'");
  });
});
