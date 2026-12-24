import type { LocalModelServerStatus } from "@codebot/contracts/ipc";
import { localModelServerDisplayUrl } from "@codebot/contracts/ipc";
import { Button, Dialog, Heading, IconButton, Progress, RefreshCw, Settings, Text, X } from "@codebot/ui";
import { createMemo, For, Show } from "solid-js";
import { useText } from "../../text";
import type { AccountUsageProviderRow } from "../account/account-usage-view";
import { UsageProviderMark } from "../usage/UsageProviderMark";
import { MachineStatusDetails, machineFacts } from "./MachineStatus";
import {
  type StatusMachineEntry,
  type StatusProviderEntry,
  statusMachineEntries,
  statusProviderEntry,
} from "./status-model";

export interface StatusDetailViewProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  providerRows: readonly AccountUsageProviderRow[];
  machines: readonly LocalModelServerStatus[];
  refreshing: boolean;
  onRefresh: () => void;
  onManageMachines?: (() => void) | undefined;
}

export function StatusDetailView(props: StatusDetailViewProps) {
  const { t } = useText();
  const providers = createMemo(() => props.providerRows.map(statusProviderEntry));
  const machines = createMemo(() => statusMachineEntries(props.machines));
  return (
    <Dialog.Root open={props.open} onOpenChange={props.onOpenChange}>
      <Dialog.Portal>
        <Dialog.Overlay class="status-detail-backdrop">
          <Dialog.Content as="section" class="status-detail">
            <header class="status-detail-header">
              <div class="status-detail-heading">
                <Dialog.Title class="status-detail-title">{t("statusBar.detail.title")}</Dialog.Title>
                <Dialog.Description class="status-detail-description">
                  {t("statusBar.detail.description")}
                </Dialog.Description>
              </div>
              <div class="status-detail-actions">
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={props.refreshing}
                  onClick={() => props.onRefresh()}
                >
                  <RefreshCw aria-hidden="true" />
                  {props.refreshing ? t("statusBar.detail.refreshing") : t("statusBar.detail.refresh")}
                </Button>
                <IconButton
                  label={t("statusBar.detail.close")}
                  variant="ghost"
                  onClick={() => props.onOpenChange(false)}
                >
                  <X />
                </IconButton>
              </div>
            </header>
            <div class="status-detail-body">
              <section class="status-detail-section" aria-labelledby="status-detail-providers">
                <Heading as="h3" size="sm" id="status-detail-providers">
                  {t("statusBar.detail.providers")}
                </Heading>
                <Show
                  when={providers().length > 0}
                  fallback={<Text tone="muted">{t("statusBar.detail.noProviders")}</Text>}
                >
                  <ul class="status-detail-list">
                    <For each={providers()}>{(entry) => <ProviderCard entry={entry} />}</For>
                  </ul>
                </Show>
              </section>
              <section class="status-detail-section" aria-labelledby="status-detail-machines">
                <div class="status-detail-section-head">
                  <Heading as="h3" size="sm" id="status-detail-machines">
                    {t("statusBar.detail.machines")}
                  </Heading>
                  <Show when={props.onManageMachines}>
                    {(manage) => (
                      <Button type="button" variant="ghost" size="sm" onClick={() => manage()()}>
                        <Settings aria-hidden="true" />
                        {t("statusBar.detail.manage")}
                      </Button>
                    )}
                  </Show>
                </div>
                <Show
                  when={machines().length > 0}
                  fallback={<Text tone="muted">{t("statusBar.detail.noMachines")}</Text>}
                >
                  <ul class="status-detail-list">
                    <For each={machines()}>{(entry) => <MachineCard entry={entry} />}</For>
                  </ul>
                </Show>
              </section>
            </div>
          </Dialog.Content>
        </Dialog.Overlay>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function ProviderCard(props: { entry: StatusProviderEntry }) {
  const { t, format } = useText();
  const row = () => props.entry.row;
  return (
    <li class="status-card status-provider-card">
      <div class="status-card-head">
        <UsageProviderMark provider={row().provider} />
        <span class="status-card-name">{row().name}</span>
      </div>
      <Show
        when={row().windows.length > 0}
        fallback={
          <Text tone="muted" variant="caption">
            {row().reportsUsage ? t("statusBar.detail.unavailable") : t("statusBar.detail.notReported")}
          </Text>
        }
      >
        <ul class="status-window-list">
          <For each={row().windows}>
            {(window) => (
              <li class="status-window" data-tone={window.tone}>
                <span class="status-window-name">{window.label}</span>
                <Progress
                  class="status-window-bar"
                  value={window.remainingPercent}
                  aria-label={t("statusBar.limit.leftOf", {
                    name: window.label,
                    percent: format.percent(window.remainingPercent / 100),
                  })}
                />
                <span class="status-window-value">
                  {t("statusBar.limit.left", { percent: format.percent(window.remainingPercent / 100) })}
                </span>
                <Show when={window.resetsAtLabel}>
                  {(label) => <span class="status-window-reset">{t("statusBar.limit.resets", { time: label() })}</span>}
                </Show>
              </li>
            )}
          </For>
        </ul>
      </Show>
    </li>
  );
}

function MachineCard(props: { entry: StatusMachineEntry }) {
  const { t } = useText();
  const status = () => props.entry.status;
  const stateLabel = () =>
    status().state === "online"
      ? t("statusBar.machine.online")
      : status().state === "offline"
        ? t("statusBar.machine.offline")
        : t("statusBar.machine.unknown");
  const facts = () => machineFacts(status(), t).join(" · ");
  return (
    <li class="status-card status-machine-card" data-tone={props.entry.tone}>
      <div class="status-card-head">
        <span class="status-machine-dot" data-tone={props.entry.tone} aria-hidden="true" />
        <span class="status-card-name">{status().name}</span>
        <span class="status-machine-state">{stateLabel()}</span>
      </div>
      <Text tone="muted" variant="caption" class="status-machine-url">
        {localModelServerDisplayUrl(status().baseUrl)}
      </Text>
      <Show when={facts()}>
        <Text tone="muted" variant="caption">
          {facts()}
        </Text>
      </Show>
      <MachineStatusDetails status={status()} />
    </li>
  );
}
