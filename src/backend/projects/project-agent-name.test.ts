// @vitest-environment node
import { firstAgentName } from "@codebot/contracts/project-agent-name";
import { describe, expect, it } from "vitest";

describe("firstAgentName", () => {
  it("adds Dev to the project name", () => {
    expect(firstAgentName("Open Bot Code")).toBe("Open Bot Code Dev");
    expect(firstAgentName("  Site  ")).toBe("Site Dev");
  });
  it("does not add Dev twice", () => {
    expect(firstAgentName("Site Dev")).toBe("Site Dev");
    expect(firstAgentName("site DEVELOPER")).toBe("site DEVELOPER");
    expect(firstAgentName("Devon")).toBe("Devon Dev");
  });
  it("falls back for an empty name", () => {
    expect(firstAgentName("   ", "Developer")).toBe("Developer");
  });
  it("cuts a long name and keeps Dev inside the limit", () => {
    const long = firstAgentName("x".repeat(80));
    expect(long).toBe(`${"x".repeat(76)} Dev`);
    expect(long.length).toBe(80);
    const wide = firstAgentName("😀".repeat(40));
    expect(wide.length).toBeLessThanOrEqual(80);
    expect(wide.endsWith(" Dev")).toBe(true);
    expect(wide).not.toMatch(/[\ud800-\udbff] Dev$/);
  });
});
