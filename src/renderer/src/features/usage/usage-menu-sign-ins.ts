import { type AgentProviderId, type AgentProviderStatus, agentProviderDescriptor } from "@codebot/contracts/ipc";
import type { AccountUsageProviderRow } from "@codebot/ui/features/account/account-usage-view";

export function usageMenuSignIns(menu: {
  row: AccountUsageProviderRow;
  rows: readonly AccountUsageProviderRow[];
  providers: readonly AgentProviderStatus[];
  agentProviders: readonly string[];
  canConnect: (provider: AgentProviderId) => boolean;
}): AgentProviderStatus[] {
  const ofRing = new Set<string>([
    menu.row.provider,
    ...menu.rows.filter((row) => row.sharedQuotaWith === menu.row.provider).map((row) => row.provider),
  ]);
  const setUp = new Set<string>([...ofRing, ...menu.rows.map((row) => row.provider), ...menu.agentProviders]);
  return menu.providers
    .filter(
      (provider) =>
        provider.off !== true &&
        (provider.state === "sign-in-required" || (menu.row.signInRequired && provider.id === menu.row.provider)) &&
        setUp.has(provider.id) &&
        agentProviderDescriptor(provider.id).externalSignIn !== true &&
        menu.canConnect(provider.id),
    )
    .sort((left, right) => Number(ofRing.has(right.id)) - Number(ofRing.has(left.id)));
}
