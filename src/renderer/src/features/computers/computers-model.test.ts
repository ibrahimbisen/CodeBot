import type { MachineMetrics, ServerSummary } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import { computerStats, computerStatsReadable } from "./computers-model";

function server(change: Partial<ServerSummary>, capabilities: string[] = ["machine-load-v1"]): ServerSummary {
  return {
    id: "mini",
    name: "Mac mini",
    notificationsMuted: false,
    notificationsMutedUntil: null,
    notificationLevel: "all",
    kind: "remote",
    state: "online",
    apiUrl: null,
    remoteDesktopAvailable: true,
    logoUrl: null,
    role: "owner",
    active: false,
    compatibility: {
      localAppVersion: "0.80.245",
      hostAppVersion: "0.80.200",
      localProtocol: { minimum: 1, maximum: 12 },
      hostProtocol: { minimum: 1, maximum: 12 },
      negotiatedProtocol: 12,
      capabilities,
    },
    issue: null,
    ...change,
  };
}

const metrics: MachineMetrics = {
  diskUsedBytes: 70,
  diskFreeBytes: 30,
  diskTotalBytes: 100,
  memoryAvailableBytes: 2,
  memoryTotalBytes: 4,
  cpuPercent: 7,
  cpuMillicores: 8000,
  checkedAt: "2026-12-15T10:00:00.000Z",
};

describe("the stats of a computer", () => {
  it("shows loading bars until the first reading ends", () => {
    expect(computerStats(server({}), undefined)).toEqual({ kind: "loading" });
    expect(computerStats(server({ kind: "local" }), undefined)).toEqual({ kind: "loading" });
  });

  it("shows the bars of every computer that gives a reading", () => {
    expect(computerStats(server({}), metrics)).toEqual({ kind: "reading", metrics });
    expect(computerStats(server({}, ["machine-resources-v1"]), metrics)).toEqual({ kind: "reading", metrics });
  });

  it("asks for an update when the other computer is too old to give its use", () => {
    const old = server({}, ["remote-desktop"]);
    expect(computerStatsReadable(old)).toBe(false);
    expect(computerStats(old, undefined)).toEqual({ kind: "update" });
    expect(computerStats(server({}), "unsupported")).toEqual({ kind: "update" });
    expect(computerStats(server({ kind: "local" }), "unsupported")).toEqual({ kind: "unavailable" });
  });

  it("waits while the capabilities of the other computer are not known", () => {
    expect(computerStats(server({ compatibility: null }, []), undefined)).toEqual({ kind: "loading" });
    expect(computerStats(server({ capabilitiesPending: true }, []), undefined)).toEqual({ kind: "loading" });
  });

  it("tells a failed reading apart, and hides the stats of an offline computer or from a member", () => {
    expect(computerStats(server({}), "failed")).toEqual({ kind: "read-failed" });
    expect(computerStats(server({ state: "offline" }), metrics)).toBeNull();
    expect(computerStats(server({ role: "member" }), metrics)).toEqual({ kind: "admin-only" });
  });
});
