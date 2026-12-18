// @vitest-environment node

import { remoteProjectEvent } from "@codebot/contracts/team-protocol/project-sharing-v1";
import { describe, expect, it } from "vitest";

describe("remoteProjectEvent", () => {
  it("passes a change of a share on, so that no transport drops it", () => {
    expect(remoteProjectEvent({ type: "project-sharing-changed", projectId: "project-1" })).toEqual({
      type: "project-sharing-changed",
      projectId: "project-1",
    });
  });

  it("ignores an event of another kind", () => {
    expect(remoteProjectEvent({ type: "agents-changed" })).toBeNull();
    expect(remoteProjectEvent("project-sharing-changed")).toBeNull();
  });

  it("refuses a change of a share without a project", () => {
    expect(() => remoteProjectEvent({ type: "project-sharing-changed" })).toThrow();
  });
});
