import { INPUT_LIMITS } from "@codebot/contracts/input-limits";
import type { MachineMetric, MachineMetrics, ServerConnectionState } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import {
  AppWindow,
  Badge,
  Button,
  ConfirmDialog,
  DropdownMenu,
  Field,
  Gpu,
  IconButton,
  Input,
  LabelTooltip,
  LabelTooltipTrigger,
  Monitor,
  Progress,
  RefreshCw,
  Settings,
  SlidingTabs,
} from "@codebot/ui";
import { MACHINE_METRIC_ICONS, MACHINE_METRIC_LABELS } from "@codebot/ui/features/files/machine-metric";
import { RemoteStreamMenuItems } from "@codebot/ui/features/remote-desktop/RemoteStreamMenu";
import type { RemoteStreamSettings } from "@codebot/ui/features/remote-desktop/remote-stream-settings";
import { ServerMark } from "@codebot/ui/features/servers/ServerRail";
import { MenuMark } from "@codebot/ui/features/sidebar/SidebarFilterMenu";
import { PageHeader, type PageHeaderFrame } from "@codebot/ui/features/window/PageHeader";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createSignal, createStore, For, Match, Show, Switch } from "solid-js";
import { ComputerUsageView } from "./ComputerUsageView";
import { COMPUTER_USAGE_METRICS, type ComputerUsageMetric } from "./computer-usage-model";
import {
  COMPUTER_PLATFORM_TEXT,
  COMPUTER_STATS_SHOWN,
  type ComputerRow,
  type ComputerStats,
  computerStatLines,
  connectionPathText,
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
  agentPicture?: ((serverId: string, agentId: string) => string | null) | undefined;
  onBack: () => void;
  onOpen: (serverId: string, trigger: HTMLElement) => void;
  onOpenWindow?: ((serverId: string) => void) | undefined;
  onTurnOn: () => void;
  onCheckAgain: () => void;
  onUsageHandoff: (serverId: string, on: boolean) => void;
  onSettingsOpen: (serverId: string) => void;
  onRename: (serverId: string, name: string) => Promise<void>;
  onRemoteDesktopAllowed: (serverId: string, on: boolean) => void;
  streamSettings: (serverId: string) => RemoteStreamSettings;
  onStreamSettings: (serverId: string, settings: RemoteStreamSettings) => void;
  onOpenSettings: (serverId: string, trigger: HTMLElement | null) => void;
  onRemove: (serverId: string, trigger: HTMLElement | null) => void;
  onUpdate?: (serverId: string) => void;
  onRestart?: (serverId: string, trigger: HTMLElement | null) => void;
}

const STATE_TEXT = {
  online: "remoteDesktop.computers.state.online",
  connecting: "remoteDesktop.computers.state.connecting",
  offline: "remoteDesktop.computers.state.offline",
  error: "remoteDesktop.computers.state.error",
  incompatible: "remoteDesktop.computers.state.incompatible",
} as const satisfies Record<ServerConnectionState, AppTextKey>;

const METRIC_TEXT = {
  cpu: "remoteDesktop.computers.usage.cpu",
  memory: "remoteDesktop.computers.usage.memory",
} as const satisfies Record<ComputerUsageMetric, AppTextKey>;

type StatKind = MachineMetric | "gpu";

interface StatLine {
  kind: StatKind;
  percent: number | null;
  detail: string | null;
}

function statLines(
  metrics: MachineMetrics,
  format: ReturnType<typeof useText>["format"],
  t: ReturnType<typeof useText>["t"],
): StatLine[] {
  return computerStatLines(metrics).map((line) => {
    if (line.kind === "memory") {
      const { memoryTotalBytes: total, memoryAvailableBytes: free } = metrics;
      return {
        kind: "memory",
        percent: line.percent,
        detail:
          total !== null && free !== null
            ? t("files.machine.memoryDetail", {
                used: format.fileSize(Math.max(0, total - free)),
                total: format.fileSize(total),
              })
            : null,
      };
    }
    if (line.kind === "disk") {
      const space =
        line.free !== null
          ? t("remoteDesktop.computers.stats.diskFree", {
              free: format.diskSize(line.free),
              total: format.diskSize(line.total),
            })
          : null;
      const detail =
        line.name !== null && space !== null
          ? t("remoteDesktop.computers.stats.driveDetail", { name: line.name, space })
          : (space ?? line.name);
      return { kind: "disk", percent: line.percent, detail };
    }
    return { kind: line.kind, percent: line.percent, detail: line.name };
  });
}

function StatIcon(props: { kind: StatKind }): JSX.Element {
  return (
    <Show
      when={props.kind !== "gpu" ? props.kind : null}
      fallback={<Gpu class="computers-page-stat-icon" aria-hidden="true" />}
    >
      {(metric) => {
        const Icon = MACHINE_METRIC_ICONS[metric()];
        return <Icon class="computers-page-stat-icon" />;
      }}
    </Show>
  );
}

function statLabel(kind: StatKind): AppTextKey {
  return kind === "gpu" ? "remoteDesktop.computers.stats.gpu" : MACHINE_METRIC_LABELS[kind];
}

const LOADING_STATS: readonly StatKind[] = ["cpu", "gpu", "memory", "disk"];

/** CPU and GPUs in the left column, memory and drives in the right one. */
function statSide(kind: StatKind): "compute" | "storage" {
  return kind === "cpu" || kind === "gpu" ? "compute" : "storage";
}

export function ComputerStatsView(props: { stats: ComputerStats | null }): JSX.Element {
  const { t, format } = useText();
  const [expanded, setExpanded] = createSignal(false);
  return (
    <Switch>
      <Match when={props.stats?.kind === "reading" ? props.stats.metrics : null}>
        {(metrics) => {
          const lines = () => statLines(metrics(), format, t);
          const hidden = () => Math.max(0, lines().length - COMPUTER_STATS_SHOWN);
          return (
            <div class="computers-page-stats">
              <For each={expanded() ? lines() : lines().slice(0, COMPUTER_STATS_SHOWN)}>
                {(line) => {
                  const value = () => {
                    const current = line.percent;
                    return current === null ? t("files.machine.unknown") : format.percent(current / 100);
                  };
                  return (
                    <div class="computers-page-stat" data-side={statSide(line.kind)}>
                      <span class="computers-page-stat-label">
                        <StatIcon kind={line.kind} />
                        {t(statLabel(line.kind))}
                      </span>
                      <Progress
                        class="computers-page-stat-bar"
                        value={line.percent ?? 0}
                        aria-label={t(statLabel(line.kind))}
                        getValueLabel={() => t("files.machine.used", { percent: value() })}
                      />
                      <span class="computers-page-stat-value">{value()}</span>
                      <Show when={line.detail}>
                        {(detail) => (
                          <span class="computers-page-stat-detail" title={detail()}>
                            {detail()}
                          </span>
                        )}
                      </Show>
                    </div>
                  );
                }}
              </For>
              <Show when={hidden() > 0}>
                <Button
                  variant="link"
                  size="xs"
                  class="computers-page-stats-more"
                  aria-expanded={expanded() ? "true" : "false"}
                  onClick={() => setExpanded(!expanded())}
                >
                  {expanded()
                    ? t("remoteDesktop.computers.stats.less")
                    : t("remoteDesktop.computers.stats.more", { count: format.number(hidden()) })}
                </Button>
              </Show>
            </div>
          );
        }}
      </Match>
      <Match when={props.stats?.kind === "loading"}>
        <div
          class="computers-page-stats"
          data-loading=""
          role="status"
          aria-label={t("remoteDesktop.computers.stats.loading")}
        >
          <For each={LOADING_STATS}>
            {(kind) => (
              <div class="computers-page-stat" data-side={statSide(kind)} aria-hidden="true">
                <span class="computers-page-stat-label">
                  <StatIcon kind={kind} />
                  {t(statLabel(kind))}
                </span>
                <Progress class="computers-page-stat-bar" value={0} />
                <span class="computers-page-stat-value">–</span>
              </div>
            )}
          </For>
        </div>
      </Match>
      <Match when={props.stats?.kind === "update"}>
        <p class="computers-page-stats-note">{t("remoteDesktop.computers.stats.update")}</p>
      </Match>
      <Match when={props.stats?.kind === "admin-only"}>
        <p class="computers-page-stats-note">{t("remoteDesktop.computers.stats.adminOnly")}</p>
      </Match>
      <Match when={props.stats?.kind === "read-failed"}>
        <p class="computers-page-stats-note">{t("remoteDesktop.computers.stats.readFailed")}</p>
      </Match>
      <Match when={props.stats?.kind === "unavailable"}>
        <p class="computers-page-stats-note">{t("remoteDesktop.computers.stats.unavailable")}</p>
      </Match>
    </Switch>
  );
}

function ComputerSettingsMenu(props: {
  computer: ComputerRow;
  view: ComputersPageViewProps;
  onRename: (trigger: HTMLElement | null) => void;
}): JSX.Element {
  const { t } = useText();
  const id = () => props.computer.server.id;
  const triggerId = () => `computer-settings-${id()}`;
  const trigger = () => document.getElementById(triggerId());
  const settings = () => props.computer.settings;
  return (
    <DropdownMenu.Root
      placement="bottom-end"
      gutter={4}
      onOpenChange={(open: boolean) => {
        if (open) props.view.onSettingsOpen(id());
      }}
    >
      <DropdownMenu.Trigger
        as={IconButton}
        id={triggerId()}
        size="icon-sm"
        variant="ghost"
        label={t("remoteDesktop.computers.settings.button", { name: props.computer.server.name })}
      >
        <Settings aria-hidden="true" />
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content
          aria-label={t("remoteDesktop.computers.settings.button", { name: props.computer.server.name })}
        >
          <Show when={settings().canRename}>
            <DropdownMenu.Item onSelect={() => props.onRename(trigger())}>
              <span>{t("remoteDesktop.computers.settings.rename")}</span>
            </DropdownMenu.Item>
          </Show>
          <Show when={settings().remoteDesktopAllowed !== null}>
            <DropdownMenu.CheckboxItem
              checked={settings().remoteDesktopAllowed === true}
              closeOnSelect={false}
              onChange={(on: boolean) => props.view.onRemoteDesktopAllowed(id(), on)}
            >
              <MenuMark on={settings().remoteDesktopAllowed === true} />
              <span>{t("remoteDesktop.computers.settings.remoteDesktop")}</span>
            </DropdownMenu.CheckboxItem>
          </Show>
          <Show when={settings().usageHandoff !== null}>
            <DropdownMenu.CheckboxItem
              checked={settings().usageHandoff === true}
              closeOnSelect={false}
              onChange={(on: boolean) => props.view.onUsageHandoff(id(), on)}
            >
              <MenuMark on={settings().usageHandoff === true} />
              <span>{t("remoteDesktop.computers.usageHandoff.label")}</span>
            </DropdownMenu.CheckboxItem>
          </Show>
          <Show when={settings().streamSettings}>
            <DropdownMenu.Separator />
            <RemoteStreamMenuItems
              settings={props.view.streamSettings(id())}
              onChange={(next) => props.view.onStreamSettings(id(), next)}
            />
          </Show>
          <Show when={settings().canOpenSettings || settings().canRemove}>
            <DropdownMenu.Separator />
          </Show>
          <Show when={props.computer.update?.canRestart && props.view.onRestart}>
            <DropdownMenu.Item onSelect={() => props.view.onRestart?.(id(), trigger())}>
              <span>{t("remoteDesktop.computers.settings.restart")}</span>
            </DropdownMenu.Item>
          </Show>
          <Show when={settings().canOpenSettings}>
            <DropdownMenu.Item onSelect={() => props.view.onOpenSettings(id(), trigger())}>
              <span>{t("remoteDesktop.computers.settings.serverSettings")}</span>
            </DropdownMenu.Item>
          </Show>
          <Show when={settings().canRemove}>
            <DropdownMenu.Item class="ui-action-menu-danger" onSelect={() => props.view.onRemove(id(), trigger())}>
              <span>{t("remoteDesktop.computers.settings.remove")}</span>
            </DropdownMenu.Item>
          </Show>
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  );
}

interface RenameState {
  serverId: string | null;
  name: string;
  error: string | null;
  trigger: HTMLElement | null;
}

function RenameDialog(props: {
  state: RenameState;
  onName: (name: string) => void;
  onCancel: () => void;
  onSave: () => Promise<void>;
}): JSX.Element {
  const { t } = useText();
  return (
    <ConfirmDialog
      open={props.state.serverId !== null}
      tone="default"
      initialFocus="field"
      title={t("remoteDesktop.computers.rename.title")}
      confirmLabel={t("remoteDesktop.computers.rename.save")}
      error={props.state.error ?? undefined}
      restoreFocusTarget={props.state.trigger}
      onCancel={props.onCancel}
      onConfirm={props.onSave}
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          void props.onSave();
        }}
      >
        <Field label={t("remoteDesktop.computers.rename.label")}>
          <Input
            value={props.state.name}
            maxlength={INPUT_LIMITS.serverName}
            autocomplete="off"
            spellcheck={false}
            onValueChange={props.onName}
          />
        </Field>
      </form>
    </ConfirmDialog>
  );
}

export function ComputersPageView(props: ComputersPageViewProps): JSX.Element {
  const { t, errorMessage } = useText();
  const [rename, setRename] = createStore<RenameState>({ serverId: null, name: "", error: null, trigger: null });
  const [metric, setMetric] = createSignal<ComputerUsageMetric>("cpu");
  const online = () => props.computers.filter((computer) => computer.server.state === "online").length;

  /** "Updating… 40%", "Restarting…", or the connection state with the CodeBot version ("Online · v0.80.250"). */
  function stateText(computer: ComputerRow): string {
    const update = computer.update;
    if (update?.stage === "restarting") return t("remoteDesktop.computers.update.restarting");
    if (update?.stage === "updating")
      return update.progress === null
        ? t("remoteDesktop.computers.update.updating")
        : t("remoteDesktop.computers.update.updatingProgress", { percent: update.progress });
    const state = t(STATE_TEXT[computer.server.state]);
    return computer.server.state === "online" && update?.version
      ? t("remoteDesktop.computers.update.stateWithVersion", { state, version: update.version })
      : state;
  }

  function startRename(computer: ComputerRow, trigger: HTMLElement | null): void {
    setRename((state) => {
      state.serverId = computer.server.id;
      state.name = computer.server.name;
      state.error = null;
      state.trigger = trigger;
    });
  }

  function closeRename(): void {
    setRename((state) => {
      state.serverId = null;
      state.error = null;
    });
  }

  async function saveRename(): Promise<void> {
    const serverId = rename.serverId;
    if (!serverId) return;
    const name = rename.name.trim();
    const problem =
      name.length < INPUT_LIMITS.serverNameMin
        ? t("server.settings.nameTooShort", { limit: INPUT_LIMITS.serverNameMin })
        : name.length > INPUT_LIMITS.serverName
          ? t("server.settings.nameTooLong", { limit: INPUT_LIMITS.serverName })
          : null;
    if (problem) {
      setRename((state) => {
        state.error = problem;
      });
      return;
    }
    try {
      await props.onRename(serverId, name);
      closeRename();
    } catch (error) {
      setRename((state) => {
        state.error = errorMessage(error, t("remoteDesktop.computers.rename.failed"));
      });
    }
  }

  return (
    <section class="computers-page" aria-label={t("remoteDesktop.computers.title")}>
      <PageHeader title={t("remoteDesktop.computers.title")} onBack={props.onBack} frame={props.frame} />
      <div class="computers-page-body">
        <div class="computers-page-toolbar">
          <p class="computers-page-summary" role="status">
            {t("remoteDesktop.computers.summary", { count: props.computers.length, online: online() })}
          </p>
          <Show when={props.computers.some((computer) => computer.usage)}>
            <SlidingTabs.Root
              class="computers-page-metric"
              value={metric()}
              onChange={(value) => {
                const next = COMPUTER_USAGE_METRICS.find((candidate) => candidate === value);
                if (next) setMetric(next);
              }}
            >
              <SlidingTabs.List aria-label={t("remoteDesktop.computers.usage.metric")}>
                <For each={COMPUTER_USAGE_METRICS}>
                  {(item) => <SlidingTabs.Trigger value={item}>{t(METRIC_TEXT[item])}</SlidingTabs.Trigger>}
                </For>
              </SlidingTabs.List>
            </SlidingTabs.Root>
          </Show>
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
                        <span
                          class="computers-page-state"
                          data-state={computer().update?.stage ?? computer().server.state}
                          aria-live="polite"
                        >
                          {stateText(computer())}
                        </span>
                        <Show when={connectionPathText(computer().server)}>
                          {(path) => (
                            <>
                              <span aria-hidden="true">·</span>
                              <span>{t(path())}</span>
                            </>
                          )}
                        </Show>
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
                      <Show when={computer().stats?.kind !== "admin-only" || !computer().usage}>
                        <ComputerStatsView stats={computer().stats} />
                      </Show>
                      <Show when={computer().usage}>
                        {(usage) => (
                          <ComputerUsageView
                            name={computer().server.name}
                            state={usage()}
                            metric={metric()}
                            picture={(agentId) => props.agentPicture?.(computer().server.id, agentId) ?? null}
                          />
                        )}
                      </Show>
                    </div>
                    <div class="computers-page-row-actions">
                      <div class="computers-page-row-buttons">
                        <Show when={computer().update?.canUpdate && props.onUpdate}>
                          <Button
                            size="sm"
                            onClick={() => props.onUpdate?.(computer().server.id)}
                            aria-label={t("remoteDesktop.computers.update.button", { name: computer().server.name })}
                          >
                            <RefreshCw aria-hidden="true" />
                            {t("remoteDesktop.computers.update.action")}
                          </Button>
                        </Show>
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
                        <Show when={props.onOpenWindow && computer().block === null}>
                          <LabelTooltip placement="bottom" content={t("remoteDesktop.window.open")}>
                            <LabelTooltipTrigger
                              as={IconButton}
                              size="icon-sm"
                              variant="ghost"
                              label={t("remoteDesktop.window.open")}
                              onClick={() => props.onOpenWindow?.(computer().server.id)}
                            >
                              <AppWindow aria-hidden="true" />
                            </LabelTooltipTrigger>
                          </LabelTooltip>
                        </Show>
                        <ComputerSettingsMenu
                          computer={computer()}
                          view={props}
                          onRename={(trigger) => startRename(computer(), trigger)}
                        />
                      </div>
                      <Show when={computer().block}>
                        {(block) => (
                          <span class="computers-page-reason" id={reasonId()}>
                            {t(REMOTE_DESKTOP_BLOCK_TEXT[block()])}
                          </span>
                        )}
                      </Show>
                    </div>
                  </div>
                </li>
              );
            }}
          </For>
        </ul>
      </div>
      <RenameDialog
        state={rename}
        onName={(name) =>
          setRename((state) => {
            state.name = name;
            state.error = null;
          })
        }
        onCancel={closeRename}
        onSave={saveRename}
      />
    </section>
  );
}
