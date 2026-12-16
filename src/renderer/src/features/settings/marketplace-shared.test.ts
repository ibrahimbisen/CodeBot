import { describe, expect, it } from "vitest";
import { marketplaceErrorMessage } from "./marketplace-shared";

describe("marketplaceErrorMessage", () => {
  it("never shows the skill installer's UPDATE_CHANGED code", () => {
    const cause = new Error(
      'Team request failed: UPDATE_CHANGED:{"skillId":"s1","name":"Notes","added":[],"changed":["a.md"],"removed":[],"scripts":[]}',
    );
    const text = marketplaceErrorMessage(cause);
    expect(text).not.toContain("UPDATE_CHANGED");
    expect(text).not.toContain("{");
    expect(text.length).toBeGreaterThan(10);
  });
});
