import {
  createRemoteConnectionRecovery,
  isUnreachableServerFailure,
  type RemoteRecoveryStatus,
} from "@codebot/team-client/remote-recovery";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

describe("a server that this app refuses", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("knows the refusal with and without the IPC prefixes", () => {
    expect(isUnreachableServerFailure(new Error("Remote server not found."))).toBe(true);
    expect(
      isUnreachableServerFailure(
        new Error("Error invoking remote method 'agent:get-status': Error: Remote server not found."),
      ),
    ).toBe(true);
    expect(isUnreachableServerFailure(new Error("The host is offline."))).toBe(false);
    expect(isUnreachableServerFailure(undefined)).toBe(false);
  });

  it("stops the automatic retries after the refusal, and Retry starts again", async () => {
    const connect = vi.fn(async () => {
      throw new Error("Error invoking remote method 'agent:get-status': Remote server not found.");
    });
    const statuses: RemoteRecoveryStatus[] = [];
    const recovery = createRemoteConnectionRecovery(
      connect,
      (error) => {
        if (isUnreachableServerFailure(error)) recovery.suspend();
      },
      (status) => statuses.push(status),
    );
    recovery.setActive(true);
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(connect).toHaveBeenCalledTimes(1);
    expect(statuses.at(-1)?.phase).toBe("suspended");

    recovery.refresh();
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(connect).toHaveBeenCalledTimes(2);
    expect(statuses.at(-1)?.phase).toBe("suspended");
    recovery.dispose();
  });

  it("keeps the backoff for other failures", async () => {
    const connect = vi.fn(async () => {
      throw new Error("The host is offline.");
    });
    const recovery = createRemoteConnectionRecovery(connect, () => {});
    recovery.setActive(true);
    await vi.advanceTimersByTimeAsync(60_000);
    // 2 s, 4 s, 8 s, 16 s, 32 s (with up to 20 % jitter): at most 5 attempts in the first minute, never a tight loop.
    expect(connect.mock.calls.length).toBeGreaterThanOrEqual(4);
    expect(connect.mock.calls.length).toBeLessThanOrEqual(6);
    recovery.dispose();
  });
});
