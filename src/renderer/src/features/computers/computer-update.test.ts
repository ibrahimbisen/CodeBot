import type { HostUpdateStatus, ServerSummary } from "@codebot/contracts/ipc";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMPUTER_UPDATE_POLL_MS,
  computerUpdate,
  followComputerUpdates,
  newestVersion,
  resetComputerUpdates,
  startComputerUpdate,
} from "./computer-update";

const CAPABILITIES = ["host-update-v1", "host-restart-v1", "host-release-v1"];

function compatibility(hostAppVersion: string, capabilities = CAPABILITIES): ServerSummary["compatibility"] {
  return {
    localAppVersion: "0.80.250",
    hostAppVersion,
    localProtocol: { minimum: 9, maximum: 10 },
    hostProtocol: { minimum: 9, maximum: 10 },
    negotiatedProtocol: 10,
    capabilities,
  };
}

function server(change: Partial<ServerSummary> = {}): ServerSummary {
  const base: ServerSummary = {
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
    compatibility: compatibility("0.80.240"),
  };
  return { ...base, ...change };
}

function status(change: Partial<HostUpdateStatus> = {}): HostUpdateStatus {
  return {
    phase: "downloading",
    currentVersion: "0.80.240",
    availableVersion: "0.80.250",
    progress: 40,
    errorCode: null,
    remoteUpdates: "allowed",
    autoDownload: true,
    autoInstall: false,
    restart: { requestedBy: "Ann", mode: "now", waitingFor: [] },
    ...change,
  };
}

describe("the update of another computer", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => {
    resetComputerUpdates();
    vi.useRealTimers();
  });

  it("offers the update only to an owner or admin of an older computer", () => {
    expect(newestVersion({ currentVersion: "0.80.250", availableVersion: null })).toBe("0.80.250");
    expect(newestVersion({ currentVersion: "0.80.250", availableVersion: "0.80.251" })).toBe("0.80.251");
    const older = computerUpdate(server(), "0.80.250", "0.80.250");
    expect(older).toMatchObject({ version: "0.80.240", canUpdate: true, canRestart: true, stage: null });
    expect(computerUpdate(server(), "0.80.240", "0.80.240").canUpdate).toBe(false);
    expect(computerUpdate(server({ role: "member" }), "0.80.250", null)).toMatchObject({
      canUpdate: false,
      canRestart: false,
    });
    expect(computerUpdate(server({ state: "offline" }), "0.80.250", null).canUpdate).toBe(false);
    const oldHost = server({ compatibility: compatibility("0.80.240", []) });
    expect(computerUpdate(oldHost, "0.80.250", null)).toMatchObject({ canUpdate: false, canRestart: false });
    expect(computerUpdate(server({ kind: "local", compatibility: null }), "0.80.250", "0.80.250")).toMatchObject({
      version: "0.80.250",
      canUpdate: false,
    });
  });

  it("shows Updating, then Restarting, then the new version", async () => {
    const calls = {
      startUpdate: vi.fn(async () => status({ progress: 10 })),
      getUpdateStatus: vi.fn(async () => status({ phase: "installing", progress: null })),
    };
    const failed = vi.fn();
    await startComputerUpdate(server(), "0.80.250", calls, failed);
    expect(calls.startUpdate).toHaveBeenCalledWith("now", "mini");
    expect(computerUpdate(server(), "0.80.250", null)).toMatchObject({
      stage: "updating",
      progress: 10,
      canUpdate: false,
    });
    await vi.advanceTimersByTimeAsync(COMPUTER_UPDATE_POLL_MS);
    expect(computerUpdate(server(), "0.80.250", null).stage).toBe("restarting");
    followComputerUpdates([server({ state: "connecting" })]);
    expect(computerUpdate(server({ state: "connecting" }), "0.80.250", null).stage).toBe("restarting");
    const back = server({ compatibility: compatibility("0.80.250") });
    followComputerUpdates([back]);
    expect(computerUpdate(back, "0.80.250", null)).toMatchObject({
      stage: null,
      version: "0.80.250",
      canUpdate: false,
    });
    expect(failed).not.toHaveBeenCalled();
  });

  it("reports a refused start and a failed download", async () => {
    const refused = new Error("Updates from server admins are turned off on this computer.");
    const failed = vi.fn();
    await startComputerUpdate(
      server(),
      "0.80.250",
      { startUpdate: vi.fn(async () => Promise.reject(refused)), getUpdateStatus: vi.fn() },
      failed,
    );
    expect(failed).toHaveBeenCalledWith({ reason: "refused", error: refused });
    expect(computerUpdate(server(), "0.80.250", null).stage).toBe(null);

    await startComputerUpdate(
      server(),
      "0.80.250",
      {
        startUpdate: vi.fn(async () => status({ phase: "error", errorCode: "check_failed" })),
        getUpdateStatus: vi.fn(async () => status({ phase: "error", errorCode: "download_failed", restart: null })),
      },
      failed,
    );
    expect(computerUpdate(server(), "0.80.250", null).stage).toBe("updating");
    await vi.advanceTimersByTimeAsync(COMPUTER_UPDATE_POLL_MS);
    expect(failed).toHaveBeenLastCalledWith({ reason: "download" });
    expect(computerUpdate(server(), "0.80.250", null).stage).toBe(null);
  });

  it("says when the other computer finds no newer release", async () => {
    const failed = vi.fn();
    const current = status({ phase: "up-to-date", availableVersion: null, progress: null, restart: null });
    await startComputerUpdate(
      server(),
      "0.80.250",
      { startUpdate: vi.fn(async () => current), getUpdateStatus: vi.fn(async () => current) },
      failed,
    );
    expect(failed).toHaveBeenCalledWith({ reason: "current" });
    expect(computerUpdate(server(), "0.80.250", null)).toMatchObject({ stage: null, canUpdate: true });
  });

  it("gives the buttons back when the other computer does not install the update", async () => {
    for (const [answer, reason] of [
      [status({ phase: "error", errorCode: "install_failed", restart: null }), "install"],
      [status({ phase: "ready", progress: 100, restart: null }), "install"],
      [status({ phase: "available", progress: null, restart: null }), "unknown"],
    ] as const) {
      const answers = [status({ phase: "installing", progress: null }), answer];
      const failed = vi.fn();
      await startComputerUpdate(
        server(),
        "0.80.250",
        { startUpdate: vi.fn(async () => status()), getUpdateStatus: vi.fn(async () => answers.shift() ?? answer) },
        failed,
      );
      await vi.advanceTimersByTimeAsync(COMPUTER_UPDATE_POLL_MS);
      expect(computerUpdate(server(), "0.80.250", null).stage).toBe("restarting");
      await vi.advanceTimersByTimeAsync(COMPUTER_UPDATE_POLL_MS);
      expect(failed).toHaveBeenCalledExactlyOnceWith({ reason });
      expect(computerUpdate(server(), "0.80.250", null)).toMatchObject({ stage: null, canUpdate: true });
    }
  });

  it("does not report a failure while the other computer restarts, and does not wait without an end", async () => {
    const failed = vi.fn();
    let reads = 0;
    await startComputerUpdate(
      server(),
      "0.80.250",
      {
        startUpdate: vi.fn(async () => status()),
        getUpdateStatus: vi.fn(async () => {
          reads += 1;
          if (reads > 1) throw new Error("The other computer is not online.");
          return status({ phase: "installing", progress: null });
        }),
      },
      failed,
    );
    await vi.advanceTimersByTimeAsync(COMPUTER_UPDATE_POLL_MS * 8);
    expect(computerUpdate(server(), "0.80.250", null).stage).toBe("restarting");
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(computerUpdate(server(), "0.80.250", null).stage).toBe(null);
    expect(failed).not.toHaveBeenCalled();
  });

  it("follows the restart event of the other computer", () => {
    expect(
      computerUpdate(server({ hostRestart: { state: "waiting", version: "0.80.250" } }), "0.80.250", null).stage,
    ).toBe("updating");
    expect(
      computerUpdate(server({ hostRestart: { state: "restarting", version: null } }), "0.80.250", null),
    ).toMatchObject({ stage: "restarting", canRestart: false });
  });
});
