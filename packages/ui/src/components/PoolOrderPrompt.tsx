import { type AgentProviderId, DEFAULT_PROVIDER_ACCOUNT_ID, type ProviderAccountPool } from "@codebot/contracts/ipc";
import { Button, ChevronDown, ChevronUp, Dialog, GripVertical, IconButton, X } from "@codebot/ui";
import { createEffect, createSignal, For, onCleanup, Show } from "solid-js";
import { type AccountUsageProviderRow, formatUsageResetIn } from "../features/account/account-usage-view";
import { useText } from "../text";
import {
  type ProviderAccountActions,
  type ProviderPickerAccount,
  poolAccounts,
  providerAccountName,
} from "./provider-accounts";

export interface PoolOrderPromptProps {
  provider: AgentProviderId;
  accounts: readonly ProviderPickerAccount[];
  pool: ProviderAccountPool | undefined;
  actions: ProviderAccountActions | undefined;
  usage?: readonly AccountUsageProviderRow[] | undefined;
  /** The person opened it to change the order. */
  open?: boolean | undefined;
  onClose?: (() => void) | undefined;
  /** The one of the whole window: it asks only while no page with the accounts shows its own. */
  fallback?: boolean | undefined;
  onError: (error: unknown) => void;
}

// How many prompts of pages are mounted.
const [inPlace, setInPlace] = createSignal(0);

/**
 * "Which account should be used first?". It opens by itself while the server asks (after a further account was added),
 * and when the person wants to change the order.
 */
export function PoolOrderPrompt(props: PoolOrderPromptProps) {
  const [answered, setAnswered] = createSignal(false);
  const members = () => poolAccounts(props.accounts, props.pool, props.provider);
  const asked = () => Boolean(props.actions?.setPool && props.actions.orderSupported && props.pool?.ask);
  createEffect(
    () => Boolean(props.pool?.ask),
    (ask) => {
      if (!ask) setAnswered(false);
    },
  );
  createEffect(
    () => Boolean(props.fallback),
    (fallback) => {
      if (fallback) return;
      setInPlace((count) => count + 1);
      return () => setInPlace((count) => count - 1);
    },
  );
  const open = () =>
    members().length > 1 && (Boolean(props.open) || (asked() && !answered() && !(props.fallback && inPlace() > 0)));
  const answer = (enabled: boolean, order?: readonly string[]) => {
    setAnswered(true);
    props.onClose?.();
    const leftOut = props.pool?.leftOut ?? [];
    void props.actions?.setPool?.(props.provider, enabled, leftOut, order).catch((error: unknown) => {
      setAnswered(false);
      props.onError(error);
    });
  };
  // Closing without an answer ends the question and leaves the pool and its order as they are.
  const dismiss = () => {
    if (asked()) answer(true, []);
    else props.onClose?.();
  };
  return (
    <Dialog.Root
      open={open()}
      onOpenChange={(next: boolean) => {
        if (!next && open()) dismiss();
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="ui-confirm-dialog-overlay">
          <Dialog.Content as="section" class="ui-dialog-content pool-order">
            <PoolOrderForm
              provider={props.provider}
              accounts={props.accounts}
              members={members()}
              paid={props.pool?.payPerUse ?? []}
              usage={props.usage}
              onSave={(order) => answer(true, order)}
              onSkip={() => answer(false)}
              onClose={dismiss}
            />
          </Dialog.Content>
        </Dialog.Overlay>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

const CLOCK_MS = 30_000;

function PoolOrderForm(props: {
  provider: AgentProviderId;
  accounts: readonly ProviderPickerAccount[];
  members: readonly ProviderPickerAccount[];
  paid: readonly string[];
  usage: readonly AccountUsageProviderRow[] | undefined;
  onSave: (order: string[]) => void;
  onSkip: () => void;
  onClose: () => void;
}) {
  const { t } = useText();
  const [moved, setMoved] = createSignal<readonly string[]>([]);
  const [dragged, setDragged] = createSignal<string | null>(null);
  const [now, setNow] = createSignal(Date.now());
  const timer = window.setInterval(() => setNow(Date.now()), CLOCK_MS);
  onCleanup(() => window.clearInterval(timer));
  const rows = () => {
    const rank = (id: string) => {
      const index = moved().indexOf(id);
      return index < 0 ? moved().length : index;
    };
    return [...props.members].sort((left, right) => rank(left.id) - rank(right.id));
  };
  const move = (id: string, to: number) => {
    const ids = rows().map((account) => account.id);
    const from = ids.indexOf(id);
    if (from < 0 || to < 0 || to >= ids.length || from === to) return;
    ids.splice(from, 1);
    ids.splice(to, 0, id);
    setMoved(ids);
  };
  const detail = (account: ProviderPickerAccount): string => {
    if (account.state === "signed-out" || account.state === "error") return t("provider.account.orderSignIn");
    if (props.paid.includes(account.id)) return t("provider.account.payPerUse");
    const reading = props.usage?.find(
      (row) => row.provider === props.provider && (row.accountId ?? DEFAULT_PROVIDER_ACCOUNT_ID) === account.id,
    );
    const percent = reading?.remainingPercent;
    if (percent === null || percent === undefined) return "";
    const window = reading?.ringWindows.find((candidate) => candidate.remainingPercent === percent);
    const time = formatUsageResetIn(window?.resetsAt ?? null, now());
    return time
      ? t("provider.account.orderLeftResets", { percent, time })
      : t("provider.account.orderLeft", { percent });
  };
  return (
    <>
      <header class="pool-order-header">
        <Dialog.Title as="h2" class="pool-order-title">
          {t("provider.account.orderTitle")}
        </Dialog.Title>
        <IconButton label={t("common.close")} variant="ghost" onClick={props.onClose}>
          <X />
        </IconButton>
      </header>
      <Dialog.Description class="pool-order-description">{t("provider.account.orderDescription")}</Dialog.Description>
      <ol class="pool-order-list">
        <For each={rows()} keyed={(account) => account.id}>
          {(account, index) => {
            const name = () => providerAccountName(t, props.accounts, account().id);
            return (
              <li
                class={["pool-order-row", { "pool-order-row-dragged": dragged() === account().id }]}
                draggable="true"
                onDragStart={(event: DragEvent) => {
                  event.dataTransfer?.setData("text/plain", account().id);
                  setDragged(account().id);
                }}
                onDragOver={(event: DragEvent) => {
                  const source = dragged();
                  if (source === null) return;
                  event.preventDefault();
                  move(source, index());
                }}
                onDrop={(event: DragEvent) => event.preventDefault()}
                onDragEnd={() => setDragged(null)}
              >
                <GripVertical class="pool-order-grip" aria-hidden="true" />
                <span class="pool-order-number" aria-hidden="true">
                  {index() + 1}
                </span>
                <span class="pool-order-account">
                  <span class="pool-order-name">{name()}</span>
                  <Show when={detail(account())}>{(text) => <span class="pool-order-detail">{text()}</span>}</Show>
                </span>
                <IconButton
                  label={t("provider.account.moveUp", { name: name() })}
                  variant="ghost"
                  disabled={index() === 0}
                  onClick={() => move(account().id, index() - 1)}
                >
                  <ChevronUp />
                </IconButton>
                <IconButton
                  label={t("provider.account.moveDown", { name: name() })}
                  variant="ghost"
                  disabled={index() === rows().length - 1}
                  onClick={() => move(account().id, index() + 1)}
                >
                  <ChevronDown />
                </IconButton>
              </li>
            );
          }}
        </For>
      </ol>
      <footer class="pool-order-footer">
        <Button type="button" variant="ghost" onClick={props.onSkip}>
          {t("provider.account.orderSkip")}
        </Button>
        <Button type="button" onClick={() => props.onSave(rows().map((account) => account.id))}>
          {t("provider.account.orderSave")}
        </Button>
      </footer>
    </>
  );
}
