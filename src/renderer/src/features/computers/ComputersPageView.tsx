import type { MachineMetric, ServerConnectionState } from "@codebot/contracts/ipc";
import { machineMetricPercent } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import { Badge, Button, Monitor, Progress, RefreshCw, SwitchField } from "@codebot/ui";
import { MACHINE_METRIC_ICONS, MACHINE_METRIC_LABELS } from "@codebot/ui/features/files/machine-metric";
import { ServerMark } from "@codebot/ui/features/servers/ServerRail";
import { PageHeader, type PageHeaderFrame } from "@codebot/ui/features/window/PageHeader";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch } from "solid-js";
import {
  COMPUTER_PLATFORM_TEXT,
  type ComputerRow,
  type ComputerStats,
  REMOTE_DESKTOP_BLOCK_TEXT,
} from "./computers-model";

export interface ComputersPageViewProps {
  computers: readonly ComputerRow[];
  remoteDesktopOn: boolean;
  canTurnOn: boolean;
  turningOn: boolean;
  checking: boolean;
  opening: string | null;
  frame?: PageHeaderFrame | undefined;
  onBack: () => void;
  onOpen: (serverId: string, trigger: HTMLElement) => void;
  onTurnOn: () => void;
  onCheckAgain: () => void;
  onUsageHandoff: (serverId: string, on: boolean) => void;
}

const STATE_TEXT = {
  online: "remoteDesktop.computers.state.online",
  connecting: "remoteDesktop.computers.state.connecting",
  offline: "remoteDesktop.computers.state.offline",
  error: "remoteDesktop.computers.state.error",
  incompatible: "remoteDesktop.computers.state.incompatible",
} as const satisfies Record<ServerConnectionState, AppTextKey>;

const STATS_METRICS = ["cpu", "memory"] as const satisfies readonly MachineMetric[];

function ComputerStatsView(props: { stats: ComputerStats | null }): JSX.Element {
  const { t, format } = useText();
  return (
    <Switch>
      <Match when={props.stats?.kind === "reading" ? props.stats.metrics : null}>
        {(metrics) => (
          <div class="computers-page-stats">
            <For each={STATS_METRICS}>
              {(metric) => {
                const Icon = MACHINE_METRIC_ICONS[metric];
                const percent = () => machineMetricPercent(metrics(), metric);
                const value = () => {
                  const current = percent();
                  return current === null ? t("files.machine.unknown") : format.percent(current / 100);
                };
                return (
                  <div class="computers-page-stat">
                    <span class="computers-page-stat-label">
                      <Icon class="computers-page-stat-icon" />
                      {t(MACHINE_METRIC_LABELS[metric])}
                    </span>
                    <Progress
                      class="computers-page-stat-bar"
                      value={percent() ?? 0}
                      aria-label={t(MACHINE_METRIC_LABELS[metric])}
                      getValueLabel={() => t("files.machine.used", { percent: value() })}
                    />
                    <span class="computers-page-stat-value">{value()}</span>
                  </div>
                );
              }}
            </For>
          </div>
        )}
      </Match>
      <Match when={props.stats?.kind === "admin-only"}>
        <p class="computers-page-stats-note">{t("remoteDesktop.computers.stats.adminOnly")}</p>
      </Match>
      <Match when={props.stats?.kind === "unavailable"}>
        <p class="computers-page-stats-note">{t("remoteDesktop.computers.stats.unavailable")}</p>
      </Match>
    </Switch>
  );
}

export function ComputersPageView(props: ComputersPageViewProps): JSX.Element {
  const { t } = useText();
  const online = () => props.computers.filter((computer) => computer.server.state === "online").length;
  const thisComputerName = () =>
    props.computers.find((computer) => computer.thisComputer)?.server.name ?? t("remoteDesktop.computers.thisComputer");
  return (
    <section class="computers-page" aria-label={t("remoteDesktop.computers.title")}>
      <PageHeader title={t("remoteDesktop.computers.title")} onBack={props.onBack} frame={props.frame} />
      <div class="computers-page-body">
        <div class="computers-page-toolbar">
          <p class="computers-page-summary" role="status">
            {t("remoteDesktop.computers.summary", { count: props.computers.length, online: online() })}
          </p>
          <Button size="sm" variant="ghost" loading={props.checking} onClick={props.onCheckAgain}>
            <Show when={!props.checking}>
              <RefreshCw aria-hidden="true" />
            </Show>
            {t("remoteDesktop.computers.refresh")}
          </Button>
        </div>
        <Show when={!props.remoteDesktopOn}>
          <div class="computers-page-notice" role="note">
            <div class="computers-page-notice-text">
              <p class="computers-page-notice-title">{t("remoteDesktop.computers.off.title")}</p>
              <p class="computers-page-notice-description">{t("remoteDesktop.computers.off.description")}</p>
            </div>
            <Show when={props.canTurnOn}>
              <Button size="sm" loading={props.turningOn} onClick={props.onTurnOn}>
                {t("remoteDesktop.computers.off.turnOn")}
              </Button>
            </Show>
          </div>
        </Show>
        <ul class="computers-page-list" aria-label={t("remoteDesktop.computers.title")}>
          <For each={props.computers} keyed={(computer) => computer.server.id}>
            {(computer) => {
              const reasonId = () => `computer-reason-${computer().server.id}`;
              return (
                <li class="computers-page-row" data-state={computer().server.state}>
                  <div class="computers-page-row-main">
                    <span class="computers-page-mark" aria-hidden="true">
                      <ServerMark server={computer().server} />
                    </span>
                    <div class="computers-page-row-text">
                      <span class="computers-page-row-title">
                        <span class="computers-page-row-name">{computer().server.name}</span>
                        <Show when={computer().thisComputer}>
                          <Badge variant="secondary">{t("remoteDesktop.computers.thisComputer")}</Badge>
                        </Show>
                      </span>
                      <span class="computers-page-row-meta">
                        <span class="computers-page-state" data-state={computer().server.state}>
                          {t(STATE_TEXT[computer().server.state])}
                        </span>
                        <span aria-hidden="true">·</span>
                        <span>
                          {(() => {
                            const platform = computer().platform;
                            return platform
                              ? t(COMPUTER_PLATFORM_TEXT[platform])
                              : t("remoteDesktop.computers.os.unknown");
                          })()}
                        </span>
                      </span>
                      <ComputerStatsView stats={computer().stats} />
                    </div>
                    <div class="computers-page-row-actions">
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={computer().block !== null}
                        loading={props.opening === computer().server.id}
                        aria-describedby={computer().block ? reasonId() : undefined}
                        onClick={(event: MouseEvent & { currentTarget: HTMLButtonElement }) =>
                          props.onOpen(computer().server.id, event.currentTarget)
                        }
                      >
                        <Monitor aria-hidden="true" />
                        {t("remoteDesktop.computers.open")}
                      </Button>
                      <Show when={computer().block}>
                        {(block) => (
                          <span class="computers-page-reason" id={reasonId()}>
                            {t(REMOTE_DESKTOP_BLOCK_TEXT[block()])}
                          </span>
                        )}
                      </Show>
                    </div>
                  </div>
                  <Show when={!computer().thisComputer && computer().server.usageHandoff !== undefined}>
                    <SwitchField
                      class="computers-page-setting"
                      label={t("remoteDesktop.computers.usageHandoff.label")}
                      description={t("remoteDesktop.computers.usageHandoff.description", {
                        from: thisComputerName(),
                        to: computer().server.name,
                      })}
                      checked={computer().server.usageHandoff === true}
                      onChange={(checked: boolean) => props.onUsageHandoff(computer().server.id, checked)}
                    />
                  </Show>
                </li>
              );
            }}
          </For>
        </ul>
      </div>
    </section>
  );
}
