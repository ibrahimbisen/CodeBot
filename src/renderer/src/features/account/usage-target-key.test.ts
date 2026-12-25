import type { AgentProviderStatus, ProviderAccountStatus } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import { accountUsageTargetKey } from "./usage-target-key";

const account = (id: string, state: ProviderAccountStatus["state"]): ProviderAccountStatus => ({
  id,
  label: null,
  email: null,
  state,
  message: null,
});

const codex = (accounts: ProviderAccountStatus[]): AgentProviderStatus => ({
  id: "codex",
  state: "available",
  version: null,
  message: null,
  email: null,
  accounts,
});

describe("accountUsageTargetKey", () => {
  it("changes when an added account signs in, so the usage is read again", () => {
    const main = account("default", "connected");
    const before = accountUsageTargetKey("local", [codex([main, account("a1", "signed-out")])]);
    const after = accountUsageTargetKey("local", [codex([main, account("a1", "connected")])]);
    expect(after).not.toBe(before);
  });
});
