import type { ServerSummary } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import {
  RECONNECT_LIMIT_MS,
  RESTART_RECONNECT_LIMIT_MS,
  reconnectDelay,
  reconnectLimit,
  reconnectReason,
  reconnectStep,
  serverAway,
} from "./remote-desktop-reconnect";

const online: ServerSummary = {
  notificationsMuted: false,
  notificationsMutedUntil: null,
  notificationLevel: "all",
  id: "mini",
  name: "Mac mini",
  kind: "remote",
  state: "online",
  apiUrl: null,
  remoteDesktopAvailable: true,
  logoUrl: null,
  role: "owner",
  active: false,
  hostRestart: null,
};

describe("the remote desktop reconnect", () => {
  it("waits longer after each attempt, up to 15 s", () => {
    expect([0, 1, 2, 3, 4, 5, 9].map(reconnectDelay)).toEqual([1_000, 2_000, 4_000, 8_000, 15_000, 15_000, 15_000]);
  });

  it("gives a restart for an update more time than a dropped connection", () => {
    expect(reconnectLimit("drop")).toBe(RECONNECT_LIMIT_MS);
    expect(reconnectLimit("update")).toBe(RESTART_RECONNECT_LIMIT_MS);
    expect(RECONNECT_LIMIT_MS).toBe(120_000);
  });

  it("does not count the sleep of this computer as time without the other one", () => {
    const steps = [2_000, 4_000, 8 * 3_600_000, 2_000];
    expect(steps.map(reconnectStep).reduce((sum, step) => sum + step, 0)).toBeLessThan(reconnectLimit("drop"));
    expect(reconnectStep(15_000)).toBe(15_000);
  });

  it("knows an update restart from its version", () => {
    expect(reconnectReason(online, "drop")).toBe("drop");
    expect(reconnectReason({ ...online, hostRestart: { state: "restarting", version: "0.80.250" } }, "drop")).toBe(
      "update",
    );
    expect(reconnectReason({ ...online, hostRestart: { state: "restarting", version: null } }, "drop")).toBe("restart");
    expect(reconnectReason(undefined, "update")).toBe("update");
  });

  it("does not connect while the computer is offline or restarting", () => {
    expect(serverAway(online)).toBe(false);
    expect(serverAway({ ...online, state: "connecting" })).toBe(true);
    expect(serverAway({ ...online, hostRestart: { state: "restarting", version: null } })).toBe(true);
    expect(serverAway({ ...online, hostRestart: { state: "waiting", version: "1.0.0" } })).toBe(false);
    expect(serverAway(undefined)).toBe(true);
  });
});
