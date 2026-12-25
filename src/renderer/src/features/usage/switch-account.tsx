import {
  DEFAULT_PROVIDER_ACCOUNT_ID,
  type ProviderAccountUse,
  type UseProviderAccountInput,
} from "@codebot/contracts/ipc";
import { CirclePlus, ConfirmDialog, toast } from "@codebot/ui";
import { accountSwitchedText } from "@codebot/ui/components/AccountUse";
import type { AccountUsageProviderRow } from "@codebot/ui/features/account/account-usage-view";
import { useText } from "@codebot/ui/text";
import { createSignal } from "solid-js";

interface Choice {
  row: AccountUsageProviderRow;
  computerId: string | undefined;
}

/** The "Use this account" button of the usage pop-up. An account that is billed per request asks first. */
export function createSwitchAccount(
  use: (input: UseProviderAccountInput, computerId: string | undefined) => Promise<ProviderAccountUse | undefined>,
) {
  const text = useText();
  const [asking, setAsking] = createSignal<Choice | null>(null);
  const nameOf = (row: AccountUsageProviderRow) => row.accountName ?? row.name;
  async function apply({ row, computerId }: Choice, acceptCost: boolean): Promise<void> {
    const name = nameOf(row);
    try {
      const result = await use(
        {
          provider: row.provider,
          accountId: row.accountId ?? DEFAULT_PROVIDER_ACCOUNT_ID,
          ...(acceptCost ? { acceptCost: true } : {}),
        },
        computerId,
      );
      const switched = accountSwitchedText(text.t, name, result);
      toast.success(switched.title, switched.description ? { description: switched.description } : {});
    } catch (error) {
      toast.error(text.errorMessage(error, text.t("provider.account.switchFailed", { name })));
    }
  }
  const nameOfAsked = () => {
    const choice = asking();
    return choice ? nameOf(choice.row) : "";
  };
  return {
    choose(row: AccountUsageProviderRow, computerId?: string): void {
      const choice = { row, computerId };
      if (row.use?.paid) setAsking(choice);
      else void apply(choice, false);
    },
    dialog: () => (
      <ConfirmDialog
        open={asking() !== null}
        tone="default"
        icon={<CirclePlus aria-hidden="true" />}
        title={text.t("provider.account.useTitle", {
          name: nameOfAsked(),
        })}
        description={text.t("provider.account.payPerUse")}
        confirmLabel={text.t("provider.account.use")}
        initialFocus="cancel"
        onCancel={() => setAsking(null)}
        onConfirm={() => {
          const choice = asking();
          setAsking(null);
          if (choice) void apply(choice, true);
        }}
      />
    ),
  };
}
