import { describe, expect, it } from "vitest";
import {
  type GuestChatSnapshot,
  guestChatPhase,
  guestHeaderNames,
  guestViewFailure,
  unknownGuestHostId,
} from "./guest-chat-state";

const view = {
  channelId: "c1",
  memberId: "m1",
  chatName: "Trip",
  hostName: "Ada",
  mayAskAgents: false,
  agents: [],
};

function snapshot(change: Partial<GuestChatSnapshot> = {}): GuestChatSnapshot {
  return {
    state: "online",
    issue: null,
    view,
    viewFailure: "none",
    removedFromList: false,
    unreachable: false,
    stalled: false,
    ...change,
  };
}

describe("guestChatPhase", () => {
  it("is ready when the host answers and the view is known", () => {
    expect(guestChatPhase(snapshot())).toBe("ready");
  });

  it("waits while the host connects or the view is missing", () => {
    expect(guestChatPhase(snapshot({ state: "connecting" }))).toBe("connecting");
    expect(guestChatPhase(snapshot({ view: null }))).toBe("connecting");
  });

  it("shows offline when the host does not answer", () => {
    expect(guestChatPhase(snapshot({ state: "offline" }))).toBe("offline");
    expect(guestChatPhase(snapshot({ issue: "network_unavailable" }))).toBe("offline");
  });

  it("shows removed before every other phase", () => {
    expect(guestChatPhase(snapshot({ removedFromList: true, state: "offline" }))).toBe("removed");
    expect(guestChatPhase(snapshot({ viewFailure: "removed" }))).toBe("removed");
    expect(guestChatPhase(snapshot({ issue: "authentication_required" }))).toBe("removed");
  });

  it("shows update when the app is too old", () => {
    expect(guestChatPhase(snapshot({ state: "incompatible" }))).toBe("update");
    expect(guestChatPhase(snapshot({ viewFailure: "update" }))).toBe("update");
    expect(guestChatPhase(snapshot({ issue: "client_update_required" }))).toBe("update");
  });

  it("names the failure of the view, and keeps a chat that is already open", () => {
    expect(guestChatPhase(snapshot({ view: null, viewFailure: "failed" }))).toBe("failed");
    expect(guestChatPhase(snapshot({ view: null, viewFailure: "waiting" }))).toBe("waiting");
    expect(guestChatPhase(snapshot({ viewFailure: "failed" }))).toBe("ready");
  });

  it("does not wait without an end", () => {
    expect(guestChatPhase(snapshot({ view: null, stalled: true }))).toBe("silent");
    expect(guestChatPhase(snapshot({ state: "connecting", unreachable: true }))).toBe("offline");
  });
});

describe("guestViewFailure", () => {
  it("reads HTTP 426 and the host text as an app update", () => {
    expect(guestViewFailure({ status: 426 }, "")).toBe("update");
    expect(
      guestViewFailure(
        new Error("x"),
        "Update CodeBot on this computer to open this chat. This version is too old for it.",
      ),
    ).toBe("update");
  });

  it("reads a guest that is gone as removed", () => {
    expect(guestViewFailure({ status: 403 }, "")).toBe("removed");
    expect(guestViewFailure(new Error("x"), "This guest is not in the chat any more.")).toBe("removed");
  });

  it("reads a chat that the host does not show yet as waiting", () => {
    expect(guestViewFailure(new Error("x"), "Channel not found.")).toBe("waiting");
  });

  it("keeps other failures as failed", () => {
    expect(guestViewFailure(new Error("x"), "boom")).toBe("failed");
  });
});

describe("guestHeaderNames", () => {
  const others = [
    { memberId: "ada", name: "Ada Owner" },
    { memberId: "bob", name: "Bob" },
  ];

  it("leaves the host out of the names after the host name", () => {
    expect(guestHeaderNames(others, "ada")).toEqual(["Bob"]);
  });

  it("names nobody while the app does not know which person is the host", () => {
    expect(guestHeaderNames(others, unknownGuestHostId("host-a"))).toEqual([]);
  });
});
