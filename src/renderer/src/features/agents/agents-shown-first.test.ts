import { describe, expect, it } from "vitest";
import { agentsShownFirst } from "./agents-shown-first";

describe("the agents that a new thread, routine or workflow step can use", () => {
  it("starts with an agent of the left bar, and keeps the hidden agents at the end", () => {
    const agents = [{ id: "hidden" }, { id: "writer" }, { id: "coder" }];
    expect(agentsShownFirst(agents, new Set(["hidden"])).map((agent) => agent.id)).toEqual([
      "writer",
      "coder",
      "hidden",
    ]);
  });
});
