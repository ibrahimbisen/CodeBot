import { type AccountUsageProviderRow, accountUsageRowKey } from "../account/account-usage-view";

export interface UsageRing {
  row: AccountUsageProviderRow;
  shared: AccountUsageProviderRow[];
  /** Set for one account of a provider that has two or more: tells its ring from the others. */
  letter?: string | undefined;
}

/** More rings than this for one provider go into the "+N" ring. */
const MAX_ACCOUNT_RINGS = 4;

/**
 * One ring for each provider, or one for each account of a provider with two or more accounts. `accounts` are the
 * accounts of this computer in the order of the pop-up.
 */
export function usageRings(
  rows: readonly AccountUsageProviderRow[],
  accounts: readonly AccountUsageProviderRow[] | undefined,
): UsageRing[] {
  const read = rows.filter((row) => row.reportsUsage && (row.windows.length > 0 || row.readFailed));
  const owner = (row: AccountUsageProviderRow) =>
    read.find((other) => other.accountId === null && other.provider === row.sharedQuotaWith);
  const byProvider = new Map<AccountUsageProviderRow["provider"], UsageRing[]>();
  for (const row of read) {
    if (owner(row)) continue;
    const shared = read.filter((other) => owner(other) === row);
    const [ring] = byProvider.get(row.provider) ?? [];
    if (ring) ring.shared.push(row, ...shared);
    else byProvider.set(row.provider, [{ row, shared }]);
  }
  for (const provider of new Set(accounts?.map((row) => row.provider))) {
    const own = accounts?.filter((row) => row.provider === provider && row.accountName) ?? [];
    if (own.length < 2) continue;
    // The quota that another provider shares belongs to the computer's own sign-in.
    const shared = (byProvider.get(provider)?.[0]?.shared ?? []).filter((row) => row.provider !== provider);
    byProvider.set(
      provider,
      own.map((row) => ({
        row,
        shared: row.accountId === null ? shared : [],
        letter: [...(row.accountName ?? "")][0]?.toLocaleUpperCase(),
      })),
    );
  }
  return [...byProvider.values()].flat();
}

function ringLeft(ring: UsageRing): number {
  return Math.min(...[ring.row, ...ring.shared].map((row) => row.remainingPercent ?? 100));
}

/**
 * The rings that the bar shows in `slots` places; the "+N" ring takes one of them. When the bar is short, the accounts
 * in use stay, then the rings with the least usage left.
 */
export function usageRingLayout(rings: readonly UsageRing[], slots: number): { shown: UsageRing[]; more: UsageRing[] } {
  const counts = new Map<AccountUsageProviderRow["provider"], number>();
  const capped = rings.filter((ring) => {
    const count = (counts.get(ring.row.provider) ?? 0) + 1;
    counts.set(ring.row.provider, count);
    return count <= MAX_ACCOUNT_RINGS;
  });
  const fits = capped.length === rings.length ? capped.length <= slots : capped.length < slots;
  const kept = new Set(
    (fits
      ? capped
      : [...capped]
          .sort((a, b) => Number(b.row.inUse ?? false) - Number(a.row.inUse ?? false) || ringLeft(a) - ringLeft(b))
          .slice(0, Math.max(0, slots - 1))
    ).map((ring) => accountUsageRowKey(ring.row)),
  );
  const shown = (ring: UsageRing) => kept.has(accountUsageRowKey(ring.row));
  return { shown: rings.filter(shown), more: rings.filter((ring) => !shown(ring)) };
}
