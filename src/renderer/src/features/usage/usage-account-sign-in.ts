import type { AgentProviderId } from "@codebot/contracts/ipc";
import { isApiKeyAccount, type ProviderAccountActions } from "@codebot/ui/components/provider-accounts";
import type { AccountUsageProviderRow } from "@codebot/ui/features/account/account-usage-view";

export function withAccountSignIn(
  rows: readonly AccountUsageProviderRow[],
  actions: ProviderAccountActions | undefined,
): AccountUsageProviderRow[] {
  return rows.map((row) =>
    actions && row.signInRequired && row.accountId !== null && !isApiKeyAccount(row.accountId, row.provider)
      ? { ...row, accountSignIn: true }
      : row,
  );
}

export async function signInUsageRow(
  row: AccountUsageProviderRow,
  ways: {
    connectProvider: (provider: AgentProviderId) => Promise<void>;
    accounts: ProviderAccountActions | undefined;
    showHostSignIn: (provider: AgentProviderId) => void;
  },
): Promise<void> {
  if (row.accountId === null) return ways.connectProvider(row.provider);
  if (!ways.accounts) return;
  if (!ways.accounts.local) ways.showHostSignIn(row.provider);
  await ways.accounts.connect(row.provider, row.accountId);
}
