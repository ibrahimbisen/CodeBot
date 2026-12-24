import type { AgentProviderId, AgentProviderStatus } from "@codebot/contracts/ipc";
import { accountUsageProviderRows } from "@codebot/ui/features/account/account-usage-view";
import { describe, expect, it } from "vitest";
import { usageMenuSignIns } from "./usage-menu-sign-ins";

const rows = accountUsageProviderRows({
  limits: [
    { id: "claude", primary: null, secondary: { usedPercent: 20, windowDurationMins: 10_080, resetsAt: null } },
    { id: "kimi", primary: null, secondary: null, readFailed: true, signInRequired: true },
  ],
});
const signedOut = (id: AgentProviderId): AgentProviderStatus => ({
  id,
  state: "sign-in-required",
  version: null,
  message: null,
});
const providers = (["codex", "grok", "acp", "openrouter", "claude"] as const).map(signedOut);

function ids(ring: AgentProviderId, agentProviders: string[], canConnect: (id: AgentProviderId) => boolean) {
  const row = rows.find((candidate) => candidate.provider === ring);
  if (!row) throw new Error("no ring");
  return usageMenuSignIns({ row, rows, providers, agentProviders, canConnect }).map((provider) => provider.id);
}

describe("the sign-in rows of a usage ring menu", () => {
  it("lists only set-up providers that CodeBot can sign in, the clicked ring first", () => {
    expect(ids("claude", ["codex", "acp", "openrouter"], () => true)).toEqual(["claude", "codex"]);
  });

  it("offers no sign-in for a provider that was never set up", () => {
    expect(ids("claude", [], () => true)).toEqual(["claude"]);
  });

  it("offers nothing that this place cannot connect", () => {
    expect(ids("claude", ["codex"], () => false)).toEqual([]);
  });
});
