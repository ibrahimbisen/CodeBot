import {
  createUnreachableRetry,
  isServerUnreachable,
  isServerWaitingForGrace,
  type ServerReachabilityInput,
  unreachableStateKey,
} from "@codebot/ui/features/servers/server-reachability";
import { describe, expect, it, vi } from "vitest";

const remote: ServerReachabilityInput = { kind: "remote", state: "online", issue: null };
const failedTry = { code: "network_unavailable", message: "x", retryable: true } as const;

describe("when a server icon turns gray", () => {
  it("keeps the color while online", () => {
    expect(isServerUnreachable(remote, true)).toBe(false);
  });

  it("waits for the grace time when offline with no failed try", () => {
    const offline = { ...remote, state: "offline" } as const;
    expect(isServerWaitingForGrace(offline)).toBe(true);
    expect(isServerUnreachable(offline, false)).toBe(false);
    expect(isServerUnreachable(offline, true)).toBe(true);
  });

  it("turns gray at once after a failed try, also while it connects again", () => {
    const offline = { ...remote, state: "offline", issue: failedTry } as const;
    expect(isServerWaitingForGrace(offline)).toBe(false);
    expect(isServerUnreachable(offline, false)).toBe(true);
    expect(isServerUnreachable({ ...offline, state: "connecting" }, false)).toBe(true);
  });

  it("keeps the color for the first try and for a server that answers", () => {
    expect(isServerUnreachable({ ...remote, state: "connecting" }, true)).toBe(false);
    expect(isServerUnreachable({ ...remote, state: "error" }, true)).toBe(false);
    expect(isServerUnreachable({ ...remote, state: "incompatible" }, true)).toBe(false);
  });

  it("never grays this computer", () => {
    const offline = { state: "offline", issue: failedTry } as const;
    expect(isServerUnreachable({ ...offline, kind: "local" }, true)).toBe(false);
    expect(isServerUnreachable({ ...offline, kind: "remote", thisComputer: true }, true)).toBe(false);
  });

  it("says that the computer cannot be reached only after a failed check of that computer", () => {
    const serviceAway = { ...failedTry, reference: "service/unreachable" };
    expect(unreachableStateKey({ ...remote, state: "offline", issue: failedTry })).toBe("server.state.unreachable");
    expect(unreachableStateKey({ ...remote, state: "offline", issue: serviceAway })).toBe("server.state.reconnecting");
    expect(unreachableStateKey({ ...remote, state: "connecting", issue: failedTry })).toBe("server.state.reconnecting");
    expect(unreachableStateKey({ ...remote, state: "offline" })).toBe("server.state.reconnecting");
  });

  it("asks for a retry at most one time in five seconds for each server", () => {
    vi.useFakeTimers();
    const ask = vi.fn();
    const retry = createUnreachableRetry(() => ask);
    retry("a");
    retry("a");
    retry("b");
    vi.advanceTimersByTime(5_000);
    retry("a");
    expect(ask.mock.calls).toEqual([["a"], ["b"], ["a"]]);
    vi.useRealTimers();
  });
});
