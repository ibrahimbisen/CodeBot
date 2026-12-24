import type { AccountUsage, AgentStatus, HostProviderAccounts, ServerSummary } from "@codebot/contracts/ipc";
import {
  type AccountUsageProviderRow,
  accountUsageCardRows,
  accountUsageProviderRows,
} from "@codebot/ui/features/account/account-usage-view";
import { currentText } from "@codebot/ui/text";
import { withHostAccounts } from "../agents/host-provider-accounts";

export function ownOtherComputers(
  servers: readonly ServerSummary[],
  activeServerId: string | undefined,
): ServerSummary[] {
  const activeLocal = servers.some((server) => server.id === activeServerId && server.kind === "local");
  return servers.filter((server) => {
    if (server.id === activeServerId || server.hidden === true) return false;
    if (server.kind === "local") return !activeLocal;
    return server.role === "owner" && server.thisComputer !== true;
  });
}

/** `null`: the computer answers, so its usage can be read. */
export function unreadComputerStatus(server: ServerSummary): "connecting" | "offline" | null {
  if (server.kind === "local" || server.state === "online") return null;
  return server.state === "connecting" ? "connecting" : "offline";
}

export function computerName(server: ServerSummary, servers: readonly ServerSummary[]): string {
  if (server.kind !== "local") return server.name;
  return servers.find((other) => other.thisComputer === true)?.name ?? currentText().t("app.host.thisComputer");
}

export function computerUsageRows(
  status: AgentStatus,
  usage: AccountUsage,
  hostAccounts: HostProviderAccounts | null,
  accountUsage: AccountUsage | null,
  text = currentText(),
): AccountUsageProviderRow[] {
  const signIns = accountUsage?.signIns ?? usage.limits.filter((limit) => limit.accountId === undefined);
  const added = usage.limits.filter((limit) => limit.accountId !== undefined);
  const merged = { limits: [...signIns, ...(accountUsage?.limits ?? added)] };
  const { providers } = withHostAccounts(status, hostAccounts);
  const rows = accountUsageProviderRows(merged, providers, text).filter(
    (row) =>
      row.reportsUsage && (row.windows.length > 0 || row.readFailed || row.signInRequired || row.accountId !== null),
  );
  return accountUsageCardRows(rows, providers, text);
}
