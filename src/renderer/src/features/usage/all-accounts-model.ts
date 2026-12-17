import {
  type AccountUsage,
  type AccountUsageLimit,
  type AgentProviderId,
  type AgentProviderStatus,
  type AgentStatus,
  agentProviderDescriptor,
  agentProviderName,
  DEFAULT_PROVIDER_ACCOUNT_ID,
  type HostBorrowStatus,
  type HostProviderAccounts,
  isAgentProvider,
  type LeftoverAccount,
  type LeftoverOverview,
  type ProviderAccountState,
  type ServerSummary,
} from "@codebot/contracts/ipc";
import { providerAccountName } from "@codebot/ui/components/provider-accounts";
import { type AccountUsageWindowRow, accountUsageProviderRows } from "@codebot/ui/features/account/account-usage-view";
import type { TextValue } from "@codebot/ui/text";
import { withHostAccounts } from "../agents/host-provider-accounts";

type UsageText = Pick<TextValue, "t" | "format">;

export type ListedAccountState = "signed-in" | "signed-out" | "checking" | "failed" | "unchecked";

export interface ListedAccount {
  key: string;
  provider: AgentProviderId;
  name: string;
  state: ListedAccountState;
  windows: AccountUsageWindowRow[];
  readAt: number | null;
  accountKey: string | null;
  email: string | null;
}

export interface ServerAccounts {
  accounts: ListedAccount[];
  outdated: boolean;
  ownOnly: boolean;
}

export interface HostReading {
  status: AgentStatus;
  usage: AccountUsage;
  accounts: HostProviderAccounts | null;
  accountUsage: AccountUsage | null;
}

export function listedServers(servers: readonly ServerSummary[]): ServerSummary[] {
  const local = servers.some((server) => server.kind === "local");
  return servers.filter((server) => server.hidden !== true && !(local && server.thisComputer === true));
}

function usageWindows(limit: AccountUsageLimit | undefined, text: UsageText): AccountUsageWindowRow[] {
  return limit ? (accountUsageProviderRows({ limits: [limit] }, undefined, text)[0]?.windows ?? []) : [];
}

function accountState(state: ProviderAccountState, limit: AccountUsageLimit | undefined): ListedAccountState {
  if (state === "signed-out" || limit?.signInRequired) return "signed-out";
  if (state === "error") return "unchecked";
  if (limit?.readFailed) return "failed";
  return state === "connected" ? "signed-in" : "checking";
}

function ownSignInState(
  provider: AgentProviderStatus,
  limit: AccountUsageLimit | undefined,
): ListedAccountState | null {
  switch (provider.state) {
    case "available":
      return accountState("connected", limit);
    case "sign-in-required":
      return "signed-out";
    case "checking":
      return limit ? "checking" : null;
    case "error":
      return limit || provider.email ? "unchecked" : null;
    default:
      return null;
  }
}

export function hostAccountsList(reading: HostReading, text: UsageText): ListedAccount[] {
  const providers = withHostAccounts(reading.status, reading.accounts).providers ?? [];
  const signIns = reading.accountUsage?.signIns ?? reading.usage.limits;
  const added = [...(reading.accountUsage?.limits ?? []), ...reading.usage.limits];
  return providers
    .flatMap((provider): ListedAccount[] => {
      if (provider.off || provider.id === "opencode" || !isAgentProvider(provider.id)) return [];
      const accounts = provider.accounts ?? [];
      const listed = (
        accountId: string,
        name: string,
        email: string | null,
        limit: AccountUsageLimit | undefined,
        state: ListedAccountState,
      ): ListedAccount => ({
        key: `${provider.id}:${accountId}`,
        provider: provider.id,
        name,
        state,
        windows: usageWindows(limit, text),
        readAt: limit?.readAt ?? null,
        accountKey: limit?.accountKey ?? null,
        email,
      });
      const ownLimit = signIns.find((limit) => limit.id === provider.id && limit.accountId === undefined);
      const ownState = ownSignInState(provider, ownLimit);
      const own = accounts.find((account) => account.id === DEFAULT_PROVIDER_ACCOUNT_ID);
      const email = own?.email ?? provider.email ?? null;
      const ownName =
        own && (own.label || own.email || accounts.length > 1)
          ? providerAccountName(text.t, accounts, own.id)
          : (email ?? agentProviderName(provider.id));
      return [
        ...(ownState ? [listed(DEFAULT_PROVIDER_ACCOUNT_ID, ownName, email, ownLimit, ownState)] : []),
        ...accounts
          .filter((account) => account.id !== DEFAULT_PROVIDER_ACCOUNT_ID)
          .map((account) => {
            const limit = added.find((candidate) => candidate.id === provider.id && candidate.accountId === account.id);
            return listed(
              account.id,
              providerAccountName(text.t, accounts, account.id),
              account.email,
              limit,
              accountState(account.state, limit),
            );
          }),
      ];
    })
    .sort(byProvider);
}

function byProvider(left: ListedAccount, right: ListedAccount): number {
  return agentProviderDescriptor(left.provider).pickerOrder - agentProviderDescriptor(right.provider).pickerOrder;
}

export function memberAccountsList(
  sharing: HostBorrowStatus | null,
  leftover: LeftoverOverview | null,
  text: UsageText,
): ListedAccount[] {
  const readings = leftover?.people.find((person) => person.self)?.accounts ?? [];
  const states = new Map(sharing?.accounts.map((account) => [`${account.provider}:${account.accountId}`, account]));
  const keys = new Set([...states.keys(), ...readings.map((account) => `${account.provider}:${account.accountId}`)]);
  return [...keys]
    .flatMap((key): ListedAccount[] => {
      const account = states.get(key);
      const reading = readings.find((candidate) => `${candidate.provider}:${candidate.accountId}` === key);
      const provider = account?.provider ?? reading?.provider;
      if (provider === undefined || !isAgentProvider(provider)) return [];
      return [
        {
          key,
          provider,
          name: account?.label ?? reading?.label ?? agentProviderName(provider),
          state: accountState(account?.state ?? "connected", undefined),
          windows: usageWindows(reading && leftoverLimit(reading), text),
          readAt: null,
          accountKey: null,
          email: null,
        },
      ];
    })
    .sort(byProvider);
}

function leftoverLimit(account: LeftoverAccount): AccountUsageLimit {
  const usageWindow = (window: LeftoverAccount["weekly"]) =>
    window && {
      usedPercent: 100 - window.leftPercent,
      windowDurationMins: window.windowMinutes,
      resetsAt: window.resetsAt,
    };
  return { id: account.provider, primary: usageWindow(account.fiveHour), secondary: usageWindow(account.weekly) };
}

function sameAccount(left: ListedAccount, right: ListedAccount): boolean {
  if (left.provider !== right.provider) return false;
  if (left.accountKey && right.accountKey) return left.accountKey === right.accountKey;
  return left.email !== null && left.email.toLowerCase() === right.email?.toLowerCase();
}

export interface PlacedAccount {
  serverId: string;
  account: ListedAccount;
}

export function otherServersWith(placed: readonly PlacedAccount[], serverId: string, account: ListedAccount): string[] {
  return [
    ...new Set(
      placed
        .filter((other) => other.serverId !== serverId && sameAccount(other.account, account))
        .map((other) => other.serverId),
    ),
  ];
}

export function signedInAccountCount(placed: readonly PlacedAccount[]): number {
  const counted: ListedAccount[] = [];
  const signedIn = placed
    .map((entry) => entry.account)
    .filter((account) => account.state !== "signed-out" && account.state !== "unchecked");
  for (const account of signedIn.sort((left, right) => Number(!left.accountKey) - Number(!right.accountKey)))
    if (!counted.some((other) => sameAccount(other, account))) counted.push(account);
  return counted.length;
}
