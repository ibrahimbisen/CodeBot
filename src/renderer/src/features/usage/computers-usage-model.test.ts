import type { ServerSummary } from "@codebot/contracts/ipc";
import { computersUsageFor } from "@codebot/ui/features/account/account-usage-view";
import { describe, expect, it } from "vitest";
import { FALLBACK_STATUS } from "../../app-defaults";
import { computerUsageRows, ownOtherComputers, unreadComputerStatus } from "./computers-usage-model";

function server(id: string, extra: Partial<ServerSummary>): ServerSummary {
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

const week = { usedPercent: 40, windowDurationMins: 10_080, resetsAt: 2_000_000_000 };

describe("computers usage", () => {
  it("lists the other computers of the owner, also offline ones", () => {
    const servers = [
      server("local", { kind: "local", role: null }),
      server("mini", {}),
      server("me", { thisComputer: true }),
      server("team", { role: "member" }),
      server("off", { state: "offline" }),
    ];
    expect(ownOtherComputers(servers, "local").map((item) => item.id)).toEqual(["mini", "off"]);
    expect(ownOtherComputers(servers, "mini").map((item) => item.id)).toEqual(["local", "off"]);
    expect(servers.map(unreadComputerStatus)).toEqual([null, null, null, null, "offline"]);
  });

  it("names each account of another computer and keeps only usage", () => {
    const accounts = [
      { id: "default", label: null, email: "austin@example.com", state: "connected" as const, message: null },
      { id: "second", label: null, email: "omer@example.com", state: "connected" as const, message: null },
    ];
    const rows = computerUsageRows(
      {
        ...FALLBACK_STATUS,
        providers: [{ id: "claude", state: "available", version: null, message: null }],
      },
      { limits: [{ id: "claude", primary: null, secondary: week }] },
      { providers: [{ provider: "claude", accounts }], agents: [] },
      { limits: [{ id: "claude", accountId: "second", primary: null, secondary: { ...week, usedPercent: 90 } }] },
    );
    expect(rows.map((row) => [row.accountName, row.remainingPercent])).toEqual([
      ["austin@example.com", 60],
      ["omer@example.com", 10],
    ]);
    const computers = {
      thisComputer: "MacBook Pro",
      others: [{ id: "mini", name: "Mini", rows, status: "ready" as const }],
    };
    expect(computersUsageFor(computers, new Set(["claude"]))?.others[0]?.rows).toHaveLength(2);
    expect(computersUsageFor(computers, new Set(["codex"]))).toBeUndefined();
  });

  it("keeps an added account while the computer checks it, cannot read it or sends no limits", () => {
    const account = (id: string, state: "connected" | "checking" | "error" | "signed-out") => ({
      id,
      label: id,
      email: null,
      state,
      message: null,
    });
    const rows = computerUsageRows(
      { ...FALLBACK_STATUS, providers: [{ id: "claude", state: "available", version: null, message: null }] },
      { limits: [{ id: "claude", primary: null, secondary: week }] },
      {
        providers: [
          {
            provider: "claude",
            accounts: [
              account("default", "connected"),
              account("quiet", "connected"),
              account("checked", "checking"),
              account("broken", "error"),
              account("left", "signed-out"),
            ],
          },
        ],
        agents: [],
      },
      null,
    );
    expect(rows.map((row) => [row.accountName, row.readFailed])).toEqual([
      ["default", false],
      ["quiet", false],
      ["checked", false],
      ["broken", true],
      ["left", false],
    ]);
    expect(rows.map((row) => row.signInRequired)).toEqual([false, false, false, false, true]);
  });

  it("puts the account that the pool uses first and marks it", () => {
    const accounts = ["default", "second", "third"].map((id) => ({
      id,
      label: null,
      email: `${id}@example.com`,
      state: "connected" as const,
      message: null,
    }));
    const rows = computerUsageRows(
      { ...FALLBACK_STATUS, providers: [{ id: "claude", state: "available", version: null, message: null }] },
      { limits: [{ id: "claude", primary: null, secondary: week }] },
      {
        providers: [{ provider: "claude", accounts }],
        pools: [{ provider: "claude", pool: { inUse: "second", leftOut: [] } }],
        agents: [],
      },
      { limits: [{ id: "claude", accountId: "second", primary: null, secondary: week }] },
    );
    expect(rows.map((row) => [row.accountName, row.inUse, row.windows.length])).toEqual([
      ["second@example.com", true, 1],
      ["default@example.com", false, 1],
      ["third@example.com", false, 0],
    ]);
  });

  it("does not list an own sign-in that nobody used", () => {
    const own = { id: "default", label: null, email: null, state: "signed-out" as const, message: null };
    const added = { ...own, id: "added", email: "work@example.com", state: "connected" as const };
    const rows = computerUsageRows(
      { ...FALLBACK_STATUS, providers: [{ id: "claude", state: "sign-in-required", version: null, message: null }] },
      { limits: [] },
      { providers: [{ provider: "claude", accounts: [own, added] }], agents: [] },
      null,
    );
    expect(rows.map((row) => row.accountName)).toEqual(["work@example.com"]);
  });
});
