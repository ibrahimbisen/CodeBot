import type { ProviderAccountUse } from "@codebot/contracts/ipc";
import { Button } from "@codebot/ui";
import { Show } from "solid-js";
import { type AccountUseRow, accountUseReason } from "../features/account/account-usage-view";
import { useText } from "../text";

export function AccountUseStatus(props: { use: AccountUseRow }) {
  const { t, format } = useText();
  const names = () =>
    props.use.waiting.length > 0
      ? t("provider.account.switchingAgents", { agents: format.list(props.use.waiting) })
      : undefined;
  return (
    <Show when={props.use.waiting.length > 0}>
      <span class="account-use-status" role="status" title={names()}>
        {t("provider.account.switching", { count: props.use.waiting.length })}
      </span>
    </Show>
  );
}

export function AccountUseAction(props: {
  use: AccountUseRow;
  name: string;
  now: number;
  disabled?: boolean | undefined;
  onUse: () => void;
}) {
  const text = useText();
  const reason = () => accountUseReason(props.use.blocked, props.now, text);
  return (
    <Show when={props.use.offered}>
      <span class="account-use-action">
        <Show when={reason()}>{(value) => <span class="account-use-reason">{value()}</span>}</Show>
        <Button
          type="button"
          variant="outline"
          size="sm"
          class="account-use-button"
          aria-label={
            reason()
              ? `${text.t("provider.account.useLabel", { name: props.name })}. ${reason()}`
              : text.t("provider.account.useLabel", { name: props.name })
          }
          disabled={props.disabled === true || reason() !== undefined}
          onClick={props.onUse}
        >
          {text.t("provider.account.use")}
        </Button>
      </span>
    </Show>
  );
}

export function accountSwitchedText(
  t: ReturnType<typeof useText>["t"],
  name: string,
  use: ProviderAccountUse | undefined,
): { title: string; description: string | undefined } {
  const moved = use?.moved ?? 0;
  const fixed = use?.fixed ?? 0;
  return {
    title:
      moved > 0 ? t("provider.account.switched", { count: moved, name }) : t("provider.account.switchedNone", { name }),
    description: fixed > 0 ? t("provider.account.switchedFixed", { count: fixed }) : undefined,
  };
}
