import type { HostBorrowStatus } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import { memberWorkNotice } from "./member-work-notice";

function status(change: Partial<HostBorrowStatus>): HostBorrowStatus {
  return {
    borrowable: true,
    reason: "allowed",
    mode: "idle",
    idleMinutes: 10,
    hours: null,
    fallback: false,
    accounts: [{ provider: "claude", accountId: "default", label: null, state: "connected" }],
    pools: [],
    ...change,
  };
}

describe("the notice for a member in a chat", () => {
  it("says nothing when the member can work", () => {
    expect(memberWorkNotice(null)).toBeNull();
    expect(memberWorkNotice(status({}))).toBeNull();
    expect(memberWorkNotice(status({ accounts: [], fallback: true }))).toBeNull();
  });

  it("says that the message waits, with the reason and the idle time of the owner", () => {
    expect(memberWorkNotice(status({ borrowable: false, reason: "owner-active", idleMinutes: 10 }))).toEqual({
      kind: "wait",
      reason: "owner-active",
      idleMinutes: 10,
    });
    expect(memberWorkNotice(status({ borrowable: false, reason: "never" }))).toMatchObject({ reason: "never" });
  });

  it("says that the member has no AI account before the wait", () => {
    expect(memberWorkNotice(status({ accounts: [] }))).toEqual({ kind: "no-account" });
    const signedOut = [{ provider: "claude", accountId: "default", label: null, state: "signed-out" as const }];
    expect(memberWorkNotice(status({ accounts: signedOut }))).toEqual({ kind: "no-account" });
    expect(memberWorkNotice(status({ accounts: [], borrowable: false, reason: "owner-active" }))).toEqual({
      kind: "no-account",
    });
  });
});
