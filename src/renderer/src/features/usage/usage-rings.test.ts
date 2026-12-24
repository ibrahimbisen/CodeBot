import { accountUsageCardRows, accountUsageProviderRows } from "@codebot/ui/features/account/account-usage-view";
import { usageRingLayout, usageRings } from "@codebot/ui/features/window/usage-rings";
import { describe, expect, it } from "vitest";

const week = (usedPercent: number) => ({ usedPercent, windowDurationMins: 10_080, resetsAt: 2_000_000_000 });

function claude(count: number, inUse = "default") {
  const accounts = Array.from({ length: count }, (_, index) => ({
    id: index === 0 ? "default" : `added-${index}`,
    label: null,
    email: `${"abcdefgh"[index]}@example.com`,
    state: "connected" as const,
    message: null,
  }));
  const providers = [{ id: "claude", state: "available", accounts, accountPool: { inUse, leftOut: [] } }];
  const rows = accountUsageProviderRows(
    {
      limits: accounts.map((account, index) => ({
        id: "claude",
        ...(index === 0 ? {} : { accountId: account.id }),
        primary: null,
        secondary: week(index * 10),
      })),
    },
    providers,
  );
  return { rows, accounts: accountUsageCardRows(rows, providers) };
}

describe("usage rings", () => {
  it("keeps one ring without a letter for one account", () => {
    const { rows, accounts } = claude(1);
    expect(usageRings(rows, accounts).map((ring) => ring.letter)).toEqual([undefined]);
  });

  it("gives each account a ring with a letter, the account in use first", () => {
    const { rows, accounts } = claude(2, "added-1");
    expect(usageRings(rows, accounts).map((ring) => [ring.letter, ring.row.remainingPercent])).toEqual([
      ["B", 90],
      ["A", 100],
    ]);
    expect(usageRings(rows, undefined)).toHaveLength(1);
  });

  it("puts the fifth account and more in the +N ring", () => {
    const { rows, accounts } = claude(6);
    const layout = usageRingLayout(usageRings(rows, accounts), 8);
    expect(layout.shown.map((ring) => ring.letter)).toEqual(["A", "B", "C", "D"]);
    expect(layout.more.map((ring) => ring.letter)).toEqual(["E", "F"]);
  });

  it("keeps the account in use and the lowest ones in a short bar", () => {
    const { rows, accounts } = claude(5);
    const rings = usageRings(rows, accounts);
    const short = usageRingLayout(rings, 3);
    expect(short.shown.map((ring) => ring.letter)).toEqual(["A", "D"]);
    expect(short.more).toHaveLength(3);
    expect(usageRingLayout(rings, 1).shown).toEqual([]);
    expect(usageRingLayout(usageRings(claude(2).rows, claude(2).accounts), 2).more).toEqual([]);
  });
});
