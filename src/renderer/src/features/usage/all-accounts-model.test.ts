import type {
  AccountUsageLimit,
  AgentStatus,
  HostBorrowStatus,
  ProviderAccountStatus,
  ServerSummary,
} from "@codebot/contracts/ipc";
import { HOST_BORROW_CAPABILITY } from "@codebot/contracts/team-protocol/host-borrow-v1";
import { LEFTOVER_LIMITS_CAPABILITY } from "@codebot/contracts/team-protocol/leftover-limits-v1";
import { PROVIDER_ACCOUNT_USAGE_DETAILS_CAPABILITY } from "@codebot/contracts/team-protocol/provider-account-usage-details-v1";
import { PROVIDER_ACCOUNTS_CAPABILITY } from "@codebot/contracts/team-protocol/provider-accounts-v1";
import { currentText } from "@codebot/ui/text";
import { describe, expect, it, vi } from "vitest";
import { FALLBACK_STATUS } from "../../app-defaults";
import { type AllAccountsPort, readServerAccounts } from "./all-accounts";
import {
  hostAccountsList,
  listedServers,
  otherServersWith,
  type PlacedAccount,
  signedInAccountCount,
} from "./all-accounts-model";

const text = currentText();
const week = { usedPercent: 58, windowDurationMins: 10_080, resetsAt: 2_000_000_000 };
const status: AgentStatus = {
  ...FALLBACK_STATUS,
  providers: [
    { id: "claude", state: "available", version: null, message: null },
    { id: "codex", state: "sign-in-required", version: null, message: null },
    { id: "grok", state: "not-installed", version: null, message: null },
  ],
};

function account(id: string, email: string, state: ProviderAccountStatus["state"] = "connected") {
  return { id, label: null, email, state, message: null };
}

function reading(accounts: ProviderAccountStatus[], signIns: AccountUsageLimit[], limits: AccountUsageLimit[]) {
  return {
    status,
    usage: { limits: [] },
    accounts: { providers: [{ provider: "claude" as const, accounts }], agents: [] },
    accountUsage: { limits, signIns },
  };
}

function server(id: string, extra: Partial<ServerSummary> = {}): ServerSummary {
  const base: ServerSummary = {
    notificationsMuted: false,
    notificationsMutedUntil: null,
    notificationLevel: "all",
    id,
    name: id,
    kind: "remote",
    state: "online",
    apiUrl: null,
    remoteDesktopAvailable: false,
    logoUrl: null,
    role: "owner",
    active: false,
  };
  return { ...base, ...extra };
}

describe("all accounts on all servers", () => {
  it("lists every account with its sign-in state, limits and time of the reading", () => {
    const list = hostAccountsList(
      reading(
        [
          account("default", "one@example.com"),
          account("a0000000000000001", "two@example.com"),
          account("a0000000000000002", "three@example.com", "signed-out"),
          account("a0000000000000003", "four@example.com", "error"),
        ],
        [
          {
            id: "claude",
            primary: null,
            secondary: week,
            groups: [
              { name: "All models", models: [], primary: null, secondary: week },
              { name: "Fable", models: [], primary: null, secondary: { ...week, usedPercent: 37 } },
            ],
            readAt: 1_900_000_000,
          },
        ],
        [{ id: "claude", accountId: "a0000000000000001", primary: null, secondary: null, readFailed: true }],
      ),
      text,
    );
    expect(list.map((entry) => [entry.provider, entry.name, entry.state, entry.windows.length])).toEqual([
      ["claude", "one@example.com", "signed-in", 2],
      ["claude", "two@example.com", "failed", 0],
      ["claude", "three@example.com", "signed-out", 0],
      ["claude", "four@example.com", "unchecked", 0],
      ["codex", "ChatGPT", "signed-out", 0],
    ]);
    expect(list[0]?.readAt).toBe(1_900_000_000);
    expect(list[0]?.windows.map((row) => [row.group?.name, 100 - row.remainingPercent])).toEqual([
      ["All models", 58],
      ["Fable", 37],
    ]);
  });

  it("counts one account on two servers once and names the other server", () => {
    const place = (serverId: string, email: string, accountKey?: string): PlacedAccount[] =>
      hostAccountsList(
        reading(
          [account("default", email)],
          [{ id: "claude", primary: null, secondary: week, ...(accountKey ? { accountKey } : {}) }],
          [],
        ),
        text,
      )
        .filter((entry) => entry.provider === "claude")
        .map((entry) => ({ serverId, account: entry }));
    const placed = [
      ...place("mini", "One@example.com", "key-one"),
      ...place("old", "one@example.com"),
      ...place("work", "one@example.com", "key-work"),
      ...place("other", "two@example.com", "key-two"),
    ];
    expect(signedInAccountCount(placed)).toBe(3);
    expect(placed[0] && otherServersWith(placed, "mini", placed[0].account)).toEqual(["old"]);
  });

  it("keeps offline servers and lists this computer once", () => {
    const servers = [
      server("local", { kind: "local", role: null }),
      server("me", { thisComputer: true }),
      server("off", { state: "offline" }),
      server("hidden", { hidden: true }),
    ];
    expect(listedServers(servers).map((entry) => entry.id)).toEqual(["local", "off"]);
  });

  it("asks a server for the accounts of the host only when the person administers it", async () => {
    const own: HostBorrowStatus = {
      borrowable: false,
      reason: "never",
      mode: "never",
      idleMinutes: 10,
      hours: null,
      fallback: false,
      accounts: [{ provider: "claude", accountId: "a0000000000000009", label: "Mine", state: "connected" }],
      pools: [],
    };
    const port = {
      agent: { getStatus: vi.fn(async () => status), getUsage: vi.fn(async () => ({ limits: [] })) },
      providerAdmin: {
        accounts: vi.fn(async () => ({ providers: [], agents: [] })),
        accountUsage: vi.fn(async () => ({ limits: [], signIns: [] })),
      },
      hostBorrow: { getStatus: vi.fn(async () => own) },
      leftover: { overview: vi.fn(async () => Promise.reject(new Error("off"))) },
    } satisfies AllAccountsPort;
    const withCapabilities = (id: string, capabilities: string[], extra: Partial<ServerSummary> = {}) =>
      server(id, {
        ...extra,
        compatibility: {
          localAppVersion: "0.80.330",
          hostAppVersion: "0.80.320",
          localProtocol: { minimum: 1, maximum: 1 },
          hostProtocol: { minimum: 1, maximum: 1 },
          negotiatedProtocol: 1,
          capabilities,
        },
      });
    const member = await readServerAccounts(
      port,
      withCapabilities("team", [HOST_BORROW_CAPABILITY, LEFTOVER_LIMITS_CAPABILITY], { role: "member" }),
      text,
    );
    expect(member.ownOnly).toBe(true);
    expect(member.accounts.map((entry) => entry.name)).toEqual(["Mine"]);
    expect(port.agent.getStatus).not.toHaveBeenCalled();
    expect(port.providerAdmin.accounts).not.toHaveBeenCalled();

    const current = [PROVIDER_ACCOUNTS_CAPABILITY, PROVIDER_ACCOUNT_USAGE_DETAILS_CAPABILITY];
    const updated = await readServerAccounts(port, withCapabilities("mini", current), text);
    const old = await readServerAccounts(port, withCapabilities("old", [PROVIDER_ACCOUNTS_CAPABILITY]), text);
    expect([updated.outdated, old.outdated]).toEqual([false, true]);
  });
});
