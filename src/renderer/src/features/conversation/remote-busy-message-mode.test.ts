import { describe, expect, it } from "vitest";
import { remoteBusyMessageMode } from "./remote-busy-message-mode";

describe("remoteBusyMessageMode", () => {
  it("sends this computer's choice to a remote server", () => {
    expect(remoteBusyMessageMode({ kind: "remote" }, "queue")).toEqual({ busyMessageMode: "queue" });
    expect(remoteBusyMessageMode({ kind: "remote" }, "steer")).toEqual({ busyMessageMode: "steer" });
  });

  it("adds nothing for the local server", () => {
    expect(remoteBusyMessageMode({ kind: "local" }, "queue")).toEqual({});
    expect(remoteBusyMessageMode(undefined, "queue")).toEqual({});
  });
});
