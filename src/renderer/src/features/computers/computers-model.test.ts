import type { MachineMetrics, ServerSummary } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import {
  computerStatLines,
  computerStats,
  computerStatsReadable,
  computersToAsk,
  connectionPathText,
  driveName,
  remoteDesktopBlock,
  shortGpuName,
} from "./computers-model";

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

describe("the path of a connection", () => {
  it("names the path only while another computer is online and the path is known", () => {
    expect(connectionPathText(server({ connectionPath: "direct" }))).toBe("remoteDesktop.stats.direct");
    expect(connectionPathText(server({ connectionPath: "tailscale" }))).toBe("remoteDesktop.stats.tailscale");
    expect(connectionPathText(server({ connectionPath: "relay" }))).toBe("remoteDesktop.stats.relay");
    expect(connectionPathText(server({}))).toBeNull();
    expect(connectionPathText(server({ connectionPath: "relay", state: "offline" }))).toBeNull();
    expect(connectionPathText(server({ connectionPath: "direct", thisComputer: true }))).toBeNull();
  });
});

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

describe("the reason why a remote desktop cannot open", () => {
  const withVersion = (hostAppVersion: string, capabilities: string[]) => {
    const summary = server({ remoteDesktopAvailable: false }, capabilities);
    return summary.compatibility
      ? { ...summary, compatibility: { ...summary.compatibility, hostAppVersion } }
      : summary;
  };

  it("asks for an update only when the other computer has an older version", () => {
    expect(remoteDesktopBlock(withVersion("0.80.200", []), true)).toBe("update");
    expect(remoteDesktopBlock(withVersion("0.80.245", []), true)).toBe("not-offered");
    expect(remoteDesktopBlock(withVersion("0.80.246", []), true)).toBe("not-offered");
    expect(remoteDesktopBlock(withVersion("0.80.245", ["remote-desktop"]), true)).toBe("not-ready");
  });
});

describe("the computers that are asked again", () => {
  const ready = server({ id: "ready" }, ["remote-desktop"]);
  const notReady = server({ id: "not-ready", remoteDesktopAvailable: false }, ["remote-desktop"]);
  const notOffered = server({ id: "not-offered", remoteDesktopAvailable: false }, []);
  const offline = server({ id: "offline", state: "offline" });
  const failed = server({ id: "failed", state: "error" });
  const connecting = server({ id: "connecting", state: "connecting" });
  const own = server({ id: "own", kind: "local", remoteDesktopAvailable: false });
  const all = [ready, notReady, notOffered, offline, failed, connecting, own];
  const ids = (unreachable: boolean) => computersToAsk(all, unreachable).map((item) => item.id);

  it("asks the online computers whose remote desktop is not ready when the page opens", () => {
    expect(ids(false)).toEqual(["not-ready", "not-offered"]);
  });

  it("also tries the computers out of reach at once on Refresh", () => {
    expect(ids(true)).toEqual(["not-ready", "not-offered", "offline", "failed"]);
  });
});

describe("the GPU and drive bars", () => {
  it("lists every GPU and drive of a newer host and the single numbers of an older one", () => {
    const lines = computerStatLines({
      ...metrics,
      gpuPercent: 5,
      gpus: [
        { name: "NVIDIA GeForce RTX 4070 Ti", percent: 10 },
        { name: "Apple M4", percent: null },
      ],
      disks: [{ name: "", mount: "C:", freeBytes: 25, totalBytes: 100 }],
    });
    expect(lines.map((line) => [line.kind, line.name, line.percent])).toEqual([
      ["cpu", null, 7],
      ["memory", null, 50],
      ["gpu", "RTX 4070 Ti", 10],
      ["gpu", "Apple M4", null],
      ["disk", "C:", 75],
    ]);
    expect(computerStatLines({ ...metrics, gpuPercent: 5 }).map((line) => [line.kind, line.percent])).toEqual([
      ["cpu", 7],
      ["memory", 50],
      ["gpu", 5],
      ["disk", 70],
    ]);
    // An empty GPU list means no GPU; an empty drive list falls back to the disk of the data folder.
    expect(computerStatLines({ ...metrics, gpuPercent: 5, gpus: [], disks: [] }).map((line) => line.kind)).toEqual([
      "cpu",
      "memory",
      "disk",
    ]);
  });

  it("names GPUs and drives shortly", () => {
    expect(shortGpuName("Intel(R) UHD Graphics 770")).toBe("UHD Graphics 770");
    expect(shortGpuName("AMD Radeon RX 7900 XT")).toBe("Radeon RX 7900 XT");
    expect(shortGpuName("NVIDIA")).toBe("NVIDIA");
    expect(driveName({ name: "Data", mount: "D:" })).toBe("Data (D:)");
    expect(driveName({ name: "", mount: "C:" })).toBe("C:");
    expect(driveName({ name: "Macintosh HD", mount: "/" })).toBe("Macintosh HD");
    expect(driveName({ name: "", mount: "/Volumes/Backup" })).toBe("/Volumes/Backup");
  });
});
