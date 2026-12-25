import {
  type AccountUsage,
  type AccountUsageLimit,
  type AccountUsageWindow,
  type AgentProviderId,
  agentProviderDescriptor,
  agentProviderName,
  DEFAULT_PROVIDER_ACCOUNT_ID,
  isAgentProvider,
  type ProviderAccountBlockReason,
  type ProviderAccountPool,
  type ProviderAccountStatus,
  type ProviderAccountUse,
} from "@codebot/contracts/ipc";
import {
  type PlanLimitTone,
  planLimitWindowKind,
  reportedUsageWindows,
  usageRemainingPercent,
  usageTone,
} from "@codebot/team-client/plan-limits";
import { isApiKeyAccount, providerAccountName } from "../../components/provider-accounts";
import { currentText, type TextValue } from "../../text";

type UsageText = Pick<TextValue, "t" | "format">;

export type AccountUsageTone = PlanLimitTone;

export interface AccountUsageWindowRow {
  label: string;
  group?: { name: string; window: string };
  remainingPercent: number;
  tone: AccountUsageTone;
  durationMins: number | null;
  resetsAt: number | null;
  resetsAtLabel: string | null;
}

export interface AccountUsageProviderRow {
  provider: AgentProviderId;
  accountId: string | null;
  name: string;
  accountName?: string | null;
  remainingPercent: number | null;
  tone: AccountUsageTone;
  windows: AccountUsageWindowRow[];
  ringWindows: AccountUsageWindowRow[];
  reportsUsage: boolean;
  sharedQuotaWith: AgentProviderId | null;
  readFailed: boolean;
  signInRequired: boolean;
  accountSignIn?: boolean;
  inUse?: boolean;
  use?: AccountUseRow | undefined;
  accountKey?: string | undefined;
  email?: string | undefined;
}

export interface ComputerUsageGroup {
  id: string;
  name: string;
  rows: AccountUsageProviderRow[];
  status: "loading" | "ready" | "failed" | "connecting" | "offline";
  platform?: ComputerPlatform | undefined;
}

type ComputerPlatform = "darwin" | "win32" | "linux";

export interface ComputersUsage {
  thisComputer: string;
  /** Set when the computer in the first box is a server that this computer joined. */
  thisRemote?: { platform: ComputerPlatform | undefined; online: boolean } | undefined;
  others: readonly ComputerUsageGroup[];
}

export function computersUsageFor(
  computers: ComputersUsage | undefined,
  providers: ReadonlySet<AgentProviderId>,
): ComputersUsage | undefined {
  if (!computers || computers.others.length === 0) return undefined;
  const others = computers.others.flatMap((group) => {
    const rows = group.rows.filter((row) => providers.has(row.provider));
    return rows.length > 0 || group.status !== "ready" ? [{ ...group, rows }] : [];
  });
  return others.length > 0 ? { ...computers, others } : undefined;
}

export function accountUsageProviderRows(
  usage: AccountUsage | null,
  providers?: ReadonlyArray<{
    id: string;
    state: string;
    email?: string | null | undefined;
    accounts?: readonly ProviderAccountStatus[] | undefined;
  }>,
  text: UsageText = currentText(),
): AccountUsageProviderRow[] {
  const allAccountsOf = (provider: AgentProviderId) =>
    providers?.find((candidate) => candidate.id === provider)?.accounts ?? [];
  const accountsOf = (provider: AgentProviderId) => {
    const accounts = allAccountsOf(provider);
    return accounts.length > 1 ? accounts : [];
  };
  const named = (row: AccountUsageProviderRow): AccountUsageProviderRow => {
    const accounts = allAccountsOf(row.provider);
    const account = accounts.find((candidate) => candidate.id === (row.accountId ?? DEFAULT_PROVIDER_ACCOUNT_ID));
    const ownEmail =
      row.accountId === null ? providers?.find((candidate) => candidate.id === row.provider)?.email : undefined;
    const email = account?.email ?? ownEmail ?? undefined;
    return {
      ...row,
      ...(email ? { email } : {}),
      ...(account && (account.label || account.email)
        ? { accountName: providerAccountName(text.t, accounts, account.id) }
        : {}),
    };
  };
  const rows = new Map<string, AccountUsageProviderRow>();
  for (const limit of usage?.limits ?? []) {
    if (!isAgentProvider(limit.id)) continue;
    const accountId = limit.accountId ?? null;
    rows.set(usageRowKey(limit.id, accountId), usageRow(limit.id, accountId, accountsOf(limit.id), limit, text));
  }
  for (const provider of providers ?? []) {
    if (!isAgentProvider(provider.id) || provider.state !== "available" || provider.id === "opencode") continue;
    const accounts = accountsOf(provider.id);
    const ids = accounts.length
      ? accounts.flatMap((account) =>
          account.id === DEFAULT_PROVIDER_ACCOUNT_ID
            ? [null]
            : account.state !== "signed-out" && !isApiKeyAccount(account.id, provider.id)
              ? [account.id]
              : [],
        )
      : [null];
    for (const accountId of ids) {
      if (!rows.has(usageRowKey(provider.id, accountId)))
        rows.set(usageRowKey(provider.id, accountId), {
          ...usageRow(provider.id, accountId, accounts, null, text),
          readFailed: accounts.some((account) => account.id === accountId && account.state === "error"),
        });
    }
  }
  const accountOrder = (row: AccountUsageProviderRow) =>
    accountsOf(row.provider).findIndex((account) => account.id === (row.accountId ?? DEFAULT_PROVIDER_ACCOUNT_ID));
  return [...rows.values()]
    .map(named)
    .sort(
      (left, right) =>
        agentProviderDescriptor(left.provider).pickerOrder - agentProviderDescriptor(right.provider).pickerOrder ||
        accountOrder(left) - accountOrder(right),
    );
}

/**
 * The rows of the pop-up: each signed-in account of a provider that has two or more accounts, also one without a
 * reading or one that needs a sign-in. With a set pool order they are listed in it; without one, the account that the
 * pool uses comes first, then the order of the settings.
 */
export function accountUsageCardRows(
  rows: readonly AccountUsageProviderRow[],
  providers:
    | ReadonlyArray<{
        id: string;
        off?: boolean | undefined;
        accounts?: readonly ProviderAccountStatus[] | undefined;
        accountPool?: ProviderAccountPool | undefined;
        accountUse?: ProviderAccountUse | undefined;
      }>
    | undefined,
  text: UsageText = currentText(),
): AccountUsageProviderRow[] {
  const byProvider = new Map<AgentProviderId, AccountUsageProviderRow[]>();
  for (const row of rows) byProvider.set(row.provider, [...(byProvider.get(row.provider) ?? []), row]);
  for (const provider of providers ?? []) {
    const id = provider.id;
    const accounts = provider.accounts ?? [];
    if (!isAgentProvider(id) || id === "opencode" || provider.off || accounts.length < 2) continue;
    const found = byProvider.get(id) ?? [];
    const listed = accounts.flatMap((account): AccountUsageProviderRow[] => {
      const own = account.id === DEFAULT_PROVIDER_ACCOUNT_ID;
      const read = found.find((row) => (row.accountId ?? DEFAULT_PROVIDER_ACCOUNT_ID) === account.id);
      if (!read) {
        if (isApiKeyAccount(account.id, id)) return [];
        // The computer's own sign-in that nobody used, and an account whose first sign-in is not complete.
        if (own && account.state !== "connected" && !account.email && !account.label) return [];
        if (account.state === "connecting" && !account.email) return [];
      }
      const accountName = providerAccountName(text.t, accounts, account.id);
      const row = read ?? usageRow(id, own ? null : account.id, accounts, null, text);
      const signedOut = account.state === "signed-out";
      return [
        {
          ...row,
          name: `${agentProviderName(id)} · ${accountName}`,
          accountName,
          ...(account.email ? { email: account.email } : {}),
          ...(signedOut ? { windows: [], ringWindows: [], remainingPercent: null, tone: usageTone(null) } : {}),
          signInRequired: signedOut || row.signInRequired,
          readFailed: !signedOut && (row.readFailed || (account.state === "error" && row.windows.length === 0)),
          inUse: provider.accountUse
            ? provider.accountUse.inUse === account.id && provider.accountUse.waiting.length === 0
            : provider.accountPool?.inUse === account.id && !provider.accountPool.leftOut.includes(account.id),
          ...(provider.accountUse ? { use: accountUseRow(provider.accountUse, account.id) } : {}),
        },
      ];
    });
    const unlisted = found.filter(
      (row) => !accounts.some((account) => account.id === (row.accountId ?? DEFAULT_PROVIDER_ACCOUNT_ID)),
    );
    const order = provider.accountPool?.order;
    const rank = (row: AccountUsageProviderRow) => {
      const index = order?.indexOf(row.accountId ?? DEFAULT_PROVIDER_ACCOUNT_ID) ?? -1;
      return index < 0 ? (order?.length ?? 0) : index;
    };
    byProvider.set(
      id,
      [...listed, ...unlisted].sort((left, right) =>
        order ? rank(left) - rank(right) : Number(right.inUse ?? false) - Number(left.inUse ?? false),
      ),
    );
  }
  return [...byProvider.entries()]
    .sort(([left], [right]) => agentProviderDescriptor(left).pickerOrder - agentProviderDescriptor(right).pickerOrder)
    .flatMap(([, list]) => list)
    .filter(
      (row) =>
        row.reportsUsage && (row.windows.length > 0 || row.readFailed || row.signInRequired || row.accountName != null),
    );
}

function usageRowKey(provider: AgentProviderId, accountId: string | null): string {
  return `${provider}\u0000${accountId ?? ""}`;
}

export function accountUsageRowKey(row: AccountUsageProviderRow): string {
  return usageRowKey(row.provider, row.accountId);
}

function usageRow(
  provider: AgentProviderId,
  accountId: string | null,
  accounts: readonly ProviderAccountStatus[],
  limit: AccountUsageLimit | null,
  text: UsageText,
): AccountUsageProviderRow {
  const windowRow = (window: AccountUsageWindow, label: string): AccountUsageWindowRow => {
    const remainingPercent = usageRemainingPercent(window.usedPercent);
    return {
      label,
      remainingPercent,
      tone: usageTone(remainingPercent),
      durationMins: window.windowDurationMins,
      resetsAt: window.resetsAt,
      resetsAtLabel: formatUsageReset(window.resetsAt, text),
    };
  };
  const cursorTotal = provider === "cursor" ? limit?.tertiary : undefined;
  const reported = limit
    ? cursorTotal
      ? [cursorTotal, ...reportedUsageWindows({ primary: limit.primary, secondary: limit.secondary })]
      : reportedUsageWindows(limit)
    : [];
  const ownWindows = reported.map((window) =>
    windowRow(
      window,
      window === cursorTotal
        ? text.t("account.usage.window.total")
        : provider === "cursor" && (cursorTotal || (limit?.primary && limit.secondary))
          ? text.t(window === limit?.primary ? "account.usage.window.cursorModels" : "account.usage.window.otherModels")
          : usageWindowLabel(window.windowDurationMins, text),
    ),
  );
  const groups = limit?.groups ?? [];
  const windows =
    groups.length > 0
      ? groups.flatMap((group) => {
          const groupWindows = reportedUsageWindows(group);
          return groupWindows.map((window) => {
            const windowName = usageWindowLabel(window.windowDurationMins, text);
            const label =
              groupWindows.length > 1
                ? text.t("account.usage.window.group", { group: group.name, window: windowName })
                : group.name;
            return { ...windowRow(window, label), group: { name: group.name, window: windowName } };
          });
        })
      : ownWindows;
  const cursorSpent = ownWindows.filter(
    (_, index) => cursorTotal && reported[index] !== cursorTotal && (reported[index]?.usedPercent ?? 0) >= 100,
  );
  const ringWindows = cursorTotal
    ? cursorSpent.length
      ? cursorSpent
      : ownWindows.filter((_, index) => reported[index] === cursorTotal)
    : ownWindows.filter((_, index) => reported[index] !== limit?.tertiary);
  const binding = ringWindows.reduce<AccountUsageWindowRow | null>(
    (lowest, window) => (lowest === null || window.remainingPercent < lowest.remainingPercent ? window : lowest),
    null,
  );
  const remainingPercent = binding?.remainingPercent ?? null;
  return {
    provider,
    accountId,
    name: accounts.length
      ? `${agentProviderName(provider)} · ${providerAccountName(text.t, accounts, accountId ?? DEFAULT_PROVIDER_ACCOUNT_ID)}`
      : agentProviderName(provider),
    remainingPercent,
    tone: usageTone(remainingPercent),
    windows,
    ringWindows,
    reportsUsage: agentProviderDescriptor(provider).reportsUsage,
    sharedQuotaWith: limit?.sharedQuotaWith ?? null,
    readFailed: limit?.readFailed === true && windows.length === 0,
    signInRequired: limit?.signInRequired === true && windows.length === 0,
    ...(limit?.accountKey ? { accountKey: limit.accountKey } : {}),
  };
}

/** The same rule as the usage page: the key of the sign-in, else the email address. */
export function sameUsageAccount(left: AccountUsageProviderRow, right: AccountUsageProviderRow): boolean {
  if (left.provider !== right.provider) return false;
  if (left.accountKey && right.accountKey) return left.accountKey === right.accountKey;
  return left.email !== undefined && left.email.toLowerCase() === right.email?.toLowerCase();
}

export function usageWindowLabel(durationMins: number | null, text: UsageText = currentText()): string {
  const { t } = text;
  const window = planLimitWindowKind(durationMins);
  switch (window.kind) {
    case "limit":
      return t("account.usage.window.limit");
    case "weekly":
      return t("account.usage.window.weekly");
    case "monthly":
      return t("account.usage.window.monthly");
    case "daily":
      return t("account.usage.window.daily");
    case "fiveHour":
      return t("account.usage.window.fiveHour");
    case "hours":
      return t("account.usage.window.hours", { count: window.hours });
    case "minutes":
      return t("account.usage.window.minutes", { minutes: window.minutes });
  }
}

export function formatUsageReset(resetsAt: number | null, text: UsageText = currentText()): string | null {
  if (resetsAt === null) return null;
  const date = new Date(resetsAt * 1_000);
  if (Number.isNaN(date.getTime())) return null;
  return text.format.date(date, {
    month: "short",
    day: "numeric",
    hour: "numeric",
    minute: "2-digit",
  });
}

export function formatUsageResetIn(
  resetsAt: number | null,
  nowMs: number,
  text: UsageText = currentText(),
): string | null {
  if (resetsAt === null) return null;
  const remainingMs = resetsAt * 1_000 - nowMs;
  if (!Number.isFinite(remainingMs) || remainingMs <= 0) return null;
  const totalMinutes = Math.ceil(remainingMs / 60_000);
  const days = Math.floor(totalMinutes / 1_440);
  const hours = Math.floor((totalMinutes % 1_440) / 60);
  const minutes = totalMinutes % 60;
  if (days > 0) return text.t("account.usage.resetIn.days", { days, hours });
  if (hours > 0) return text.t("account.usage.resetIn.hours", { hours, minutes });
  return text.t("account.usage.resetIn.minutes", { minutes });
}

export function accountUsageRowLabel(
  row: AccountUsageProviderRow,
  text: UsageText = currentText(),
  loading = false,
): string {
  const { t } = text;
  const name = row.inUse ? `${row.name}, ${t("provider.account.inUse")}` : row.name;
  if (!row.reportsUsage) return t("account.usage.row.notReported", { name });
  if (row.remainingPercent === null) {
    if (row.signInRequired && !loading) return `${name}, ${t("account.usage.signInRequired")}`;
    return t(loading ? "account.usage.row.loading" : "account.usage.row.unavailable", { name });
  }
  const parts = [name];
  for (const window of row.windows) {
    parts.push(t("account.usage.row.window", { window: window.label, percent: window.remainingPercent }));
    if (window.resetsAtLabel) parts.push(t("account.usage.row.resets", { time: window.resetsAtLabel }));
  }
  return parts.join(", ");
}

export interface AccountUseRow {
  offered: boolean;
  /** The agents that change to this account on their next message. */
  waiting: readonly string[];
  blocked: { reason: ProviderAccountBlockReason; resetsAt: number | null } | null;
  paid: boolean;
}

export function accountUseRow(use: ProviderAccountUse, accountId: string): AccountUseRow {
  const target = use.inUse === accountId;
  return {
    offered: !target,
    waiting: target ? use.waiting : [],
    blocked: use.blocked.find((row) => row.accountId === accountId) ?? null,
    paid: use.paid.includes(accountId),
  };
}

export function accountUseReason(
  blocked: AccountUseRow["blocked"],
  now: number,
  text: UsageText = currentText(),
): string | undefined {
  if (!blocked) return undefined;
  if (blocked.reason === "signed-out") return text.t("provider.account.useSignedOut");
  if (blocked.reason === "not-ready") return text.t("provider.account.useNotReady");
  const time = formatUsageResetIn(blocked.resetsAt, now, text);
  return time ? text.t("provider.account.limitResets", { time }) : text.t("provider.account.limitReached");
}
