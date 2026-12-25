import { ProviderLogo } from "@codebot/brand";
import { agentProviderName } from "@codebot/contracts/ipc";
import type { AppTranslate } from "@codebot/i18n";
import { usagePaceRemainingPercent } from "@codebot/team-client/plan-limits";
import {
  Badge,
  Button,
  ChevronRight,
  Gauge,
  KeyRound,
  Laptop,
  Monitor,
  RefreshCw,
  RotateCcw,
  Server,
} from "@codebot/ui";
import { Dynamic, type JSX } from "@solidjs/web";
import { createEffect, createSignal, For, onCleanup, onSettled, Show, untrack } from "solid-js";
import { AccountUseAction, AccountUseStatus } from "../../components/AccountUse";
import { createScrollFades } from "../../components/createScrollFades";
import { useText } from "../../text";
import {
  type AccountUsageProviderRow,
  type AccountUsageWindowRow,
  accountUsageRowKey,
  accountUsageRowLabel,
  type ComputersUsage,
  type ComputerUsageGroup,
  formatUsageResetIn,
  sameUsageAccount,
} from "./account-usage-view";

const RESET_CLOCK_MS = 30_000;

export function AccountUsageDetails(props: {
  rows: AccountUsageProviderRow[];
  loading: boolean;
  error: string | null;
  refreshActive: boolean;
  refreshDisabled: boolean;
  onRefresh: () => void;
  onSignIn?: ((row: AccountUsageProviderRow) => void) | undefined;
  /** `computerId` is absent for this computer. */
  onUse?: ((row: AccountUsageProviderRow, computerId?: string) => void) | undefined;
  title: JSX.Element;
  computers?: ComputersUsage | undefined;
  /** The row of this computer that starts open and in view. */
  focus?: string | undefined;
}) {
  const text = useText();
  const { t } = text;
  const listed = () => props.rows.length > 0 || props.computers !== undefined;
  const empty = () => !props.loading && !listed();
  const [now, setNow] = createSignal(Date.now());
  const clock = window.setInterval(() => setNow(Date.now()), RESET_CLOCK_MS);
  onCleanup(() => window.clearInterval(clock));
  return (
    <>
      <header class="account-usage-popover-header">
        <div class="account-usage-popover-heading">
          <Gauge aria-hidden="true" />
          {props.title}
        </div>
        <Button
          variant="ghost"
          type="button"
          size="icon-sm"
          class="account-usage-refresh"
          aria-label={
            props.refreshActive
              ? t("account.usage.refreshing")
              : props.error
                ? t("common.tryAgain")
                : t("account.usage.refresh")
          }
          title={t("account.usage.refreshTitle")}
          onClick={props.onRefresh}
          disabled={props.refreshDisabled}
        >
          <RefreshCw class={props.refreshActive ? "icon-spinning" : ""} aria-hidden="true" />
        </Button>
      </header>
      <Show when={props.loading && !listed()}>
        <p class="account-usage-empty" role="status">
          {t("account.usage.loading")}
        </p>
      </Show>
      <Show when={empty()}>
        <p class="account-usage-empty" role="status">
          {t("account.usage.empty")}
        </p>
      </Show>
      <Show when={listed()}>
        <Show
          when={props.computers}
          fallback={
            <UsageList label={t("account.usage.providers")} count={props.rows.length}>
              <For each={props.rows} keyed={accountUsageRowKey}>
                {(row) => (
                  <UsageRowItem
                    row={row()}
                    rows={props.rows}
                    loading={props.loading}
                    now={now()}
                    onSignIn={props.onSignIn}
                    onUse={props.onUse}
                    focused={accountUsageRowKey(row()) === props.focus}
                  />
                )}
              </For>
            </UsageList>
          }
        >
          {(computers) => (
            // This computer is the first column, and each other computer is in the second one.
            <UsageList label={t("account.usage.providers")} count={props.rows.length} class="account-usage-columns">
              <li class="account-usage-column">
                <UsageList label={computers().thisComputer} count={props.rows.length}>
                  <ComputerBox
                    name={computers().thisComputer}
                    icon={computers().thisRemote ? computerIcon(computers().thisRemote?.platform) : Laptop}
                    online={computers().thisRemote?.online ?? true}
                  >
                    <For each={props.rows} keyed={accountUsageRowKey}>
                      {(row) => (
                        <UsageRowItem
                          row={row()}
                          rows={props.rows}
                          loading={props.loading}
                          now={now()}
                          onSignIn={props.onSignIn}
                          onUse={props.onUse}
                          focused={accountUsageRowKey(row()) === props.focus}
                          byAccount
                        />
                      )}
                    </For>
                  </ComputerBox>
                </UsageList>
              </li>
              <li class="account-usage-column">
                <UsageList
                  label={t("account.usage.providers")}
                  count={computers().others.reduce((count, group) => count + group.rows.length, 0)}
                >
                  <For each={computers().others} keyed={(group) => group.id}>
                    {(group, index) => (
                      <ComputerBox
                        name={group().name}
                        icon={computerIcon(group().platform)}
                        online={group().status !== "offline" && group().status !== "connecting"}
                      >
                        <Show when={computerNote(group(), t)}>
                          {(note) => (
                            <li class="account-usage-computer-note">
                              <span role="status">{note()}</span>
                            </li>
                          )}
                        </Show>
                        <For each={group().rows} keyed={accountUsageRowKey}>
                          {(row) => (
                            <UsageRowItem
                              row={row()}
                              rows={group().rows}
                              loading={false}
                              now={now()}
                              sameAs={sameAccountOn(computers(), props.rows, index(), row())}
                              shortOthers
                              onUse={props.onUse ? (row) => props.onUse?.(row, group().id) : undefined}
                              byAccount
                            />
                          )}
                        </For>
                      </ComputerBox>
                    )}
                  </For>
                </UsageList>
              </li>
            </UsageList>
          )}
        </Show>
      </Show>
      <Show when={props.error}>{(message) => <p class="account-usage-popover-error">{message()}</p>}</Show>
    </>
  );
}

function UsageList(props: { label: string; count: number; class?: string; children: JSX.Element }) {
  const fades = createScrollFades();
  onCleanup(() => fades.stop());
  createEffect(
    () => props.count,
    () => fades.remeasure(),
  );
  return (
    <ul
      class={["account-usage-providers", props.class, fades.classes()]}
      aria-label={props.label}
      ref={(element) => fades.bind(element)}
      onScroll={fades.measure}
    >
      {props.children}
    </ul>
  );
}

function computerIcon(platform: "darwin" | "win32" | "linux" | undefined) {
  return platform === "darwin" ? Monitor : Server;
}

function computerNote(group: ComputerUsageGroup, t: AppTranslate): string | undefined {
  if (group.status === "offline")
    return t(group.rows.length > 0 ? "usage.allAccounts.offlineKept" : "usage.allAccounts.offline");
  if (group.status === "connecting") return t("usage.allAccounts.connecting");
  if (group.rows.length > 0) return undefined;
  if (group.status === "loading") return t("account.usage.loading");
  return t(group.status === "failed" ? "account.usage.readFailed" : "account.usage.empty");
}

/** The name of the first computer above this one that has the same account. */
function sameAccountOn(
  computers: ComputersUsage,
  thisRows: readonly AccountUsageProviderRow[],
  index: number,
  row: AccountUsageProviderRow,
): string | undefined {
  const above = [{ name: computers.thisComputer, rows: thisRows }, ...computers.others.slice(0, index)];
  return above.find((computer) => computer.rows.some((other) => sameUsageAccount(other, row)))?.name;
}

function ComputerBox(props: { name: string; icon: typeof Server; online: boolean; children: JSX.Element }) {
  return (
    <li class="account-usage-box">
      <div class="account-usage-computer">
        <Dynamic component={props.icon} aria-hidden="true" />
        <span>{props.name}</span>
        <span class="account-usage-computer-dot" data-online={props.online ? "" : undefined} aria-hidden="true" />
      </div>
      <ul class="account-usage-accounts" aria-label={props.name}>
        {props.children}
      </ul>
    </li>
  );
}

function UsageRowItem(props: {
  row: AccountUsageProviderRow;
  /** The rows of the same computer. */
  rows: readonly AccountUsageProviderRow[];
  loading: boolean;
  now: number;
  sameAs?: string | undefined;
  onSignIn?: ((row: AccountUsageProviderRow) => void) | undefined;
  onUse?: ((row: AccountUsageProviderRow) => void) | undefined;
  byAccount?: boolean;
  focused?: boolean;
  /** One line for each account that is not in use, until a click opens it. */
  shortOthers?: boolean;
}) {
  const text = useText();
  const { t, format } = text;
  const name = () =>
    props.byAccount && props.row.accountName
      ? `${agentProviderName(props.row.provider)} · ${props.row.accountName}`
      : props.row.name;
  const [opened, setOpened] = createSignal(false);
  // The account in use shows its full lines; without one, the first account of the provider does.
  const short = () => {
    if (!props.shortOthers || opened()) return false;
    const accounts = props.rows.filter((other) => other.provider === props.row.provider);
    const chosen = (other: AccountUsageProviderRow) => other.inUse === true || Boolean(other.use?.waiting.length);
    const full = accounts.some(chosen) ? chosen(props.row) : accounts[0]?.accountId === props.row.accountId;
    return accounts.length > 1 && !full;
  };
  let item: HTMLLIElement | undefined;
  // Read here: the prop is a conditional, which a read in `onSettled` cannot make.
  const focused = untrack(() => props.focused);
  onSettled(() => {
    if (focused) window.requestAnimationFrame(() => item && showInList(item));
  });
  const sameNote = () => (
    <Show when={props.sameAs}>
      {(computer) => (
        <span class="account-usage-provider-same">{t("usage.allAccounts.alsoOn", { servers: computer() })}</span>
      )}
    </Show>
  );
  const status = () => (
    <span
      class="account-usage-provider-meta"
      data-sign-in={props.row.signInRequired && !props.loading ? "" : undefined}
    >
      <Show when={props.row.signInRequired && !props.loading}>
        <KeyRound aria-hidden="true" />
      </Show>
      {!props.row.reportsUsage
        ? t("account.usage.providerNotReported")
        : props.loading
          ? t("account.usage.window.limit")
          : props.row.signInRequired
            ? t("provider.status.signInRequired")
            : props.row.readFailed
              ? t("account.usage.readFailed")
              : t("account.usage.notReported")}
    </span>
  );
  const signInButton = () => (
    <Show
      when={
        props.row.signInRequired &&
        (props.row.accountId === null || props.row.accountSignIn) &&
        !props.loading &&
        props.onSignIn
      }
    >
      {(signIn) => (
        <Button
          variant="outline"
          size="sm"
          type="button"
          class="account-usage-sign-in"
          aria-label={t("account.usage.signInTo", { name: props.row.name })}
          onClick={() => signIn()(props.row)}
        >
          {t("account.usage.signIn")}
        </Button>
      )}
    </Show>
  );
  const use = () => {
    const state = props.row.use;
    if (!state || state.blocked) return state;
    const spent = props.row.windows.find(
      (window) => window.remainingPercent <= 0 && (window.resetsAt ?? 0) * 1_000 > props.now,
    );
    return spent ? { ...state, blocked: { reason: "limit" as const, resetsAt: spent.resetsAt } } : state;
  };
  const useControls = () => (
    <Show when={use()}>
      {(state) => (
        <>
          <AccountUseStatus use={state()} />
          <Show when={props.onUse}>
            {(onUse) => (
              <AccountUseAction use={state()} name={props.row.name} now={props.now} onUse={() => onUse()(props.row)} />
            )}
          </Show>
        </>
      )}
    </Show>
  );
  return (
    <li
      class="account-usage-provider"
      aria-label={accountUsageRowLabel(props.row, text, props.loading)}
      ref={(element) => {
        item = element;
      }}
    >
      <ProviderLogo provider={props.row.provider} class="account-usage-provider-logo" />
      <Show
        when={short()}
        fallback={
          <>
            <span class="account-usage-provider-title">
              <strong class="account-usage-provider-name">{name()}</strong>
              <Show when={props.row.inUse}>
                <Badge variant="success-light">{t("provider.account.inUse")}</Badge>
              </Show>
            </span>
            {sameNote()}
            <Show
              when={props.row.windows.length > 0}
              fallback={
                <span class="account-usage-provider-status">
                  {status()}
                  {signInButton()}
                </span>
              }
            >
              <AccountUsageWindowList windows={props.row.windows} now={props.now} lines />
            </Show>
            {useControls()}
          </>
        }
      >
        <Show
          when={lowestWindow(props.row.windows)}
          fallback={
            <span class="account-usage-provider-status">
              <strong class="account-usage-provider-name" title={name()}>
                {props.row.accountName ?? name()}
              </strong>
              {status()}
              {signInButton()}
            </span>
          }
        >
          {(window) => (
            <Button
              variant="ghost"
              type="button"
              class="account-usage-provider-short"
              aria-expanded="false"
              onClick={() => setOpened(true)}
            >
              <strong class="account-usage-provider-name" title={name()}>
                {props.row.accountName ?? name()}
              </strong>
              <span class="account-usage-window" data-usage-tone={window().tone}>
                {/* The first limit is the one for all models. A lower one is named, in the place of the bar. */}
                <Show
                  when={window().remainingPercent < (props.row.windows[0]?.remainingPercent ?? 0)}
                  fallback={<UsageBar window={window()} percent={window().remainingPercent} now={props.now} />}
                >
                  <span class="account-usage-window-label">{window().label}</span>
                </Show>
                <strong class="account-usage-window-remaining">
                  {t("account.usage.window.remaining", {
                    percent: format.percent(window().remainingPercent / 100),
                  })}
                </strong>
                <span class="account-usage-window-reset">
                  <Show when={formatUsageResetIn(window().resetsAt, props.now, text)}>
                    {(left) => (
                      <>
                        <RotateCcw aria-hidden="true" />
                        {left()}
                      </>
                    )}
                  </Show>
                </span>
              </span>
              <ChevronRight aria-hidden="true" />
            </Button>
          )}
        </Show>
        {sameNote()}
        {useControls()}
      </Show>
    </li>
  );
}

function lowestWindow(windows: readonly AccountUsageWindowRow[]): AccountUsageWindowRow | undefined {
  return windows.reduce<AccountUsageWindowRow | undefined>(
    (lowest, window) => (!lowest || window.remainingPercent < lowest.remainingPercent ? window : lowest),
    undefined,
  );
}

/** Scrolls the list of the pop-up, and nothing else, so the whole row shows below the computer name. */
function showInList(row: HTMLElement): void {
  let list = row.closest<HTMLElement>(".account-usage-providers");
  // In a narrow window the two columns scroll as one, so the list around the column is the one that scrolls.
  while (list && list.scrollHeight <= list.clientHeight)
    list = list.parentElement?.closest<HTMLElement>(".account-usage-providers") ?? null;
  if (!list) return;
  const head = row.closest(".account-usage-box")?.querySelector<HTMLElement>(".account-usage-computer");
  const rowBox = row.getBoundingClientRect();
  const listBox = list.getBoundingClientRect();
  const above = list.scrollTop + rowBox.top - listBox.top - (head?.offsetHeight ?? 0);
  const below = list.scrollTop + rowBox.bottom - listBox.top - list.clientHeight;
  list.scrollTop = Math.min(above, Math.max(list.scrollTop, below));
}

function UsageBar(props: { window: AccountUsageWindowRow; percent: number; now: number; used?: boolean }) {
  return (
    <span class="account-usage-window-bar" aria-hidden="true">
      <span class="account-usage-window-fill" style={{ "inline-size": `${props.percent}%` }} />
      <Show
        when={!props.used && usagePaceRemainingPercent(props.window.durationMins, props.window.resetsAt, props.now)}
      >
        {(pace) => <span class="account-usage-window-pace" style={{ "inset-inline-start": `${pace()}%` }} />}
      </Show>
    </span>
  );
}

export function AccountUsageWindowList(props: {
  windows: readonly AccountUsageWindowRow[];
  now: number;
  measure?: "left" | "used";
  /** The pop-up: a group with one window is one line with the name of the group. */
  lines?: boolean;
}) {
  const text = useText();
  const { t } = text;
  const used = () => props.measure === "used";
  const shownPercent = (row: AccountUsageWindowRow) =>
    used() ? Math.max(0, 100 - row.remainingPercent) : row.remainingPercent;
  const oneLine = (row: AccountUsageWindowRow) =>
    props.lines === true && props.windows.filter((other) => other.group?.name === row.group?.name).length === 1
      ? row.group?.name
      : undefined;
  return (
    <span class="account-usage-windows">
      <For each={props.windows}>
        {(usageWindow, index) => (
          <>
            <Show
              when={
                usageWindow.group &&
                !oneLine(usageWindow) &&
                props.windows[index() - 1]?.group?.name !== usageWindow.group.name
                  ? usageWindow.group.name
                  : undefined
              }
            >
              {(groupName) => <span class="account-usage-window-group">{groupName()}</span>}
            </Show>
            <span class="account-usage-window" data-usage-tone={usageWindow.tone}>
              <span class="account-usage-window-label" title={usageWindow.label}>
                {oneLine(usageWindow) ?? usageWindow.group?.window ?? usageWindow.label}
              </span>
              <UsageBar window={usageWindow} percent={shownPercent(usageWindow)} now={props.now} used={used()} />
              <strong class="account-usage-window-remaining">
                {t(used() ? "account.usage.window.used" : "account.usage.window.remaining", {
                  percent: text.format.percent(shownPercent(usageWindow) / 100),
                })}
              </strong>
              <span
                class="account-usage-window-reset"
                title={
                  usageWindow.resetsAtLabel
                    ? t("account.usage.resetsAt", { time: usageWindow.resetsAtLabel })
                    : undefined
                }
              >
                <Show when={props.lines && formatUsageResetIn(usageWindow.resetsAt, props.now, text)}>
                  <RotateCcw aria-hidden="true" />
                </Show>
                {used() && usageWindow.resetsAtLabel
                  ? t("account.usage.resetsAt", { time: usageWindow.resetsAtLabel })
                  : formatUsageResetIn(usageWindow.resetsAt, props.now, text)}
              </span>
            </span>
          </>
        )}
      </For>
    </span>
  );
}
