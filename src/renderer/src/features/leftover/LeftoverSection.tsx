import { ProviderLogo } from "@codebot/brand";
import { agentProviderName } from "@codebot/contracts/agent-providers";
import type {
  ClientAgentSummary,
  CodeBotDesktopApi,
  LeftoverAccount,
  LeftoverOverview,
  LeftoverSettings,
  LeftoverWindow,
} from "@codebot/contracts/ipc";
import { LEFTOVER_LIMITS } from "@codebot/contracts/ipc";
import { LEFTOVER_LIMITS_CAPABILITY } from "@codebot/contracts/team-protocol/leftover-limits-v1";
import { usageTone } from "@codebot/team-client/plan-limits";
import {
  Badge,
  Button,
  Field,
  Heading,
  ListChecks,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  SettingsSection,
  SliderField,
  SlidersHorizontal,
  SwitchField,
  Textarea,
} from "@codebot/ui";
import { AccountUsageWindowList } from "@codebot/ui/features/account/AccountUsageDetails";
import { type AccountUsageWindowRow, formatUsageReset } from "@codebot/ui/features/account/account-usage-view";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, createUniqueId, For, onSettled, Show, untrack } from "solid-js";
import { agentsShownFirst } from "../agents/agents-shown-first";
import { serverSupportsCapability } from "../servers/server-capabilities";
import { useServers } from "../servers/servers-context";

export interface LeftoverPort {
  leftover: CodeBotDesktopApi["leftover"];
  agent: Pick<CodeBotDesktopApi["agent"], "listAgents" | "listHiddenAgents" | "onScopedEvent">;
}

function leftoverPort(): LeftoverPort {
  return window.codebot;
}

type LeftoverPanelName = "settings" | "jobs";

const REFRESH_MS = 5 * 60_000;
const CLOCK_MS = 30_000;

export function LeftoverSection(props: { serverId: string; port?: LeftoverPort }) {
  const { servers } = useServers();
  const supported = createMemo(() =>
    serverSupportsCapability(
      servers().find((server) => server.id === props.serverId),
      LEFTOVER_LIMITS_CAPABILITY,
    ),
  );
  return (
    <Show when={supported()}>
      <LeftoverPanel serverId={props.serverId} port={props.port ?? leftoverPort()} />
    </Show>
  );
}

function LeftoverPanel(props: { serverId: string; port: LeftoverPort }) {
  const text = useText();
  const { t } = text;
  const [overview, setOverview] = createSignal<LeftoverOverview | null>(null);
  const [agents, setAgents] = createSignal<ClientAgentSummary[]>([]);
  const [error, setError] = createSignal<string | null>(null);
  const [busy, setBusy] = createSignal(false);
  const [prompt, setPrompt] = createSignal("");
  const [agentId, setAgentId] = createSignal<string | null>(null);
  const [now, setNow] = createSignal(Date.now());
  const [shownPanel, setShownPanel] = createSignal<LeftoverPanelName | null>(null);
  const settingsPanelId = `leftover-settings-${createUniqueId()}`;
  const jobsPanelId = `leftover-jobs-${createUniqueId()}`;
  let generation = 0;

  async function load(): Promise<void> {
    const request = ++generation;
    const serverId = props.serverId;
    try {
      const [next, listed, hidden] = await Promise.all([
        props.port.leftover.overview(serverId),
        props.port.agent.listAgents(serverId).catch(() => []),
        props.port.agent.listHiddenAgents(serverId).catch(() => ({ agents: [] })),
      ]);
      if (request !== generation) return;
      setOverview(next);
      setAgents(agentsShownFirst(listed, new Set(hidden.agents.map((entry) => entry.agentId))));
      setError(null);
    } catch (failure) {
      if (request === generation) setError(text.errorMessage(failure, t("usage.leftover.loadFailed")));
    }
  }

  async function run(action: () => Promise<LeftoverOverview>): Promise<boolean> {
    setBusy(true);
    try {
      setOverview(await action());
      setError(null);
      return true;
    } catch (failure) {
      setError(text.errorMessage(failure, t("usage.leftover.saveFailed")));
      return false;
    } finally {
      setBusy(false);
    }
  }

  function save(change: Partial<LeftoverSettings>): void {
    const current = overview()?.settings;
    if (!current) return;
    void run(() => props.port.leftover.saveSettings({ ...current, ...change }, props.serverId));
  }

  createEffect(
    () => props.serverId,
    () => {
      setOverview(null);
      void load();
    },
  );
  onSettled(() => {
    const refresh = window.setInterval(() => void load(), REFRESH_MS);
    const clock = window.setInterval(() => setNow(Date.now()), CLOCK_MS);
    const unsubscribe = props.port.agent.onScopedEvent(({ serverId, event }) => {
      if (serverId === props.serverId && event.type === "leftover-reminder") void load();
    });
    return () => {
      generation++;
      window.clearInterval(refresh);
      window.clearInterval(clock);
      unsubscribe();
    };
  });

  const windowRow = (label: string, window: LeftoverWindow): AccountUsageWindowRow => ({
    label,
    remainingPercent: window.leftPercent,
    tone: usageTone(window.leftPercent),
    durationMins: window.windowMinutes,
    resetsAt: window.resetsAt,
    resetsAtLabel: formatUsageReset(window.resetsAt, text),
  });
  const accountWindows = (account: LeftoverAccount) => [
    { label: t("account.usage.window.fiveHour"), window: account.fiveHour },
    { label: t("account.usage.window.weekly"), window: account.weekly },
  ];
  const agentName = (id: string) => agents().find((agent) => agent.id === id)?.name ?? id;
  const chosenAgent = () => agentId() ?? agents()[0]?.id ?? null;
  const settings = () => overview()?.settings;
  const jobCount = () => overview()?.jobs.length ?? 0;
  const jobsAsking = () => overview()?.jobs.some((job) => job.state === "asking") === true;
  const toggle = (panel: LeftoverPanelName): void => {
    setShownPanel((current) => (current === panel ? null : panel));
  };

  return (
    <SettingsSection
      class="leftover-section"
      title={t("usage.leftover.title")}
      description={t("usage.leftover.description")}
      actions={
        <Show when={overview()}>
          <Show when={settings()}>
            <Button
              size="sm"
              variant={shownPanel() === "settings" ? "secondary" : "ghost"}
              aria-expanded={shownPanel() === "settings" ? "true" : "false"}
              aria-controls={settingsPanelId}
              data-leftover-toggle="settings"
              onClick={() => toggle("settings")}
            >
              <SlidersHorizontal aria-hidden="true" />
              {t("usage.leftover.settings.open")}
            </Button>
          </Show>
          <Button
            size="sm"
            variant={shownPanel() === "jobs" ? "secondary" : "ghost"}
            aria-expanded={shownPanel() === "jobs" ? "true" : "false"}
            aria-controls={jobsPanelId}
            data-leftover-toggle="jobs"
            onClick={() => toggle("jobs")}
          >
            <ListChecks aria-hidden="true" />
            {t("usage.leftover.jobs.open")}
            <Show when={jobCount() > 0}>
              <Badge variant={jobsAsking() ? "success-light" : "secondary"}>{text.format.number(jobCount())}</Badge>
            </Show>
          </Button>
        </Show>
      }
    >
      <Show when={error()}>
        {(message) => (
          <p class="leftover-error" role="alert">
            {message()}
          </p>
        )}
      </Show>
      <Show
        when={overview()}
        fallback={
          <p class="leftover-muted" role="status">
            {t("usage.leftover.loading")}
          </p>
        }
      >
        {(current) => (
          <>
            <ul class="leftover-people ui-card" aria-label={t("usage.leftover.people")}>
              <For each={current().people} keyed={(person) => person.personId}>
                {(person) => (
                  <li class="leftover-person">
                    <div class="leftover-person-header">
                      <span class="leftover-person-name">
                        {person().self ? t("usage.leftover.you") : person().name}
                      </span>
                      <Show when={person().hidden}>
                        <Badge variant="outline">{t("usage.leftover.hidden")}</Badge>
                      </Show>
                      <Show when={!person().hidden && person().accounts.length === 0}>
                        <span class="leftover-muted">{t("usage.leftover.noAccounts")}</span>
                      </Show>
                    </div>
                    <Show when={!person().hidden && person().accounts.length > 0}>
                      <ul class="leftover-accounts">
                        <For each={person().accounts} keyed={(account) => `${account.provider}:${account.accountId}`}>
                          {(account) => (
                            <li class="leftover-account" data-matches={account().matchesRule ? "" : undefined}>
                              <ProviderLogo provider={account().provider} class="leftover-account-logo" />
                              <span class="leftover-account-name">
                                <span class="leftover-account-label">
                                  {account().label ?? agentProviderName(account().provider)}
                                </span>
                                <Show when={account().matchesRule}>
                                  <Badge variant="success-light">{t("usage.leftover.useIt")}</Badge>
                                </Show>
                              </span>
                              <For each={accountWindows(account())} keyed={false}>
                                {(entry) => (
                                  <span class="leftover-window">
                                    <Show
                                      when={entry().window}
                                      fallback={
                                        <span class="account-usage-windows">
                                          <span class="account-usage-window" data-usage-tone="neutral">
                                            <span class="account-usage-window-label">{entry().label}</span>
                                            <span class="leftover-window-missing">
                                              {t("account.usage.value.notReported")}
                                            </span>
                                          </span>
                                        </span>
                                      }
                                    >
                                      {(window) => (
                                        <AccountUsageWindowList
                                          windows={[windowRow(entry().label, window())]}
                                          now={now()}
                                        />
                                      )}
                                    </Show>
                                  </span>
                                )}
                              </For>
                            </li>
                          )}
                        </For>
                      </ul>
                    </Show>
                  </li>
                )}
              </For>
            </ul>
            <Show when={shownPanel() === "settings" && settings()}>
              {(own) => (
                <div id={settingsPanelId} class="leftover-panel ui-card">
                  <Heading as="h4" size="sm" class="leftover-panel-title">
                    {t("usage.leftover.settings.title")}
                  </Heading>
                  <div class="leftover-sliders">
                    <RuleSlider
                      label={t("usage.leftover.settings.minLeft")}
                      value={own().minLeftPercent}
                      range={LEFTOVER_LIMITS.minLeftPercent}
                      disabled={busy()}
                      format={(value) => text.format.percent(value / 100)}
                      onCommit={(value) => save({ minLeftPercent: value })}
                    />
                    <RuleSlider
                      label={t("usage.leftover.settings.resetWithin")}
                      value={own().resetWithinHours}
                      range={LEFTOVER_LIMITS.resetWithinHours}
                      disabled={busy()}
                      format={(value) => t("usage.leftover.settings.hours", { count: value })}
                      onCommit={(value) => save({ resetWithinHours: value })}
                    />
                    <RuleSlider
                      label={t("usage.leftover.settings.floor")}
                      description={t("usage.leftover.settings.floorDescription")}
                      value={own().floorPercent}
                      range={LEFTOVER_LIMITS.floorPercent}
                      disabled={busy()}
                      format={(value) => text.format.percent(value / 100)}
                      onCommit={(value) => save({ floorPercent: value })}
                    />
                  </div>
                  <SwitchField
                    label={t("usage.leftover.settings.auto")}
                    description={t("usage.leftover.settings.autoDescription")}
                    checked={own().jobMode === "auto"}
                    disabled={busy()}
                    onChange={(checked) => save({ jobMode: checked ? "auto" : "ask" })}
                  />
                  <SwitchField
                    label={t("usage.leftover.settings.hide")}
                    description={t("usage.leftover.settings.hideDescription")}
                    checked={own().hidden}
                    disabled={busy()}
                    onChange={(checked) => save({ hidden: checked })}
                  />
                </div>
              )}
            </Show>
            <Show when={shownPanel() === "jobs"}>
              <div id={jobsPanelId} class="leftover-panel ui-card">
                <div class="leftover-panel-copy">
                  <Heading as="h4" size="sm" class="leftover-panel-title">
                    {t("usage.leftover.jobs.title")}
                  </Heading>
                  <p class="leftover-muted">{t("usage.leftover.jobs.description")}</p>
                </div>
                <Show
                  when={current().jobs.length > 0}
                  fallback={<p class="leftover-muted">{t("usage.leftover.jobs.empty")}</p>}
                >
                  <ul class="leftover-job-list" aria-label={t("usage.leftover.jobs.title")}>
                    <For each={current().jobs} keyed={(job) => job.id}>
                      {(job) => (
                        <li class="leftover-job">
                          <span class="leftover-job-copy">
                            <span class="leftover-job-prompt">{job().prompt}</span>
                            <span class="leftover-muted">
                              {agentName(job().agentId)} ·{" "}
                              {job().state === "asking"
                                ? t("usage.leftover.jobs.asking")
                                : t("usage.leftover.jobs.waiting")}
                            </span>
                          </span>
                          <Button
                            size="sm"
                            variant={job().state === "asking" ? "default" : "outline"}
                            disabled={busy()}
                            onClick={() =>
                              void run(() => props.port.leftover.startJob({ jobId: job().id }, props.serverId))
                            }
                          >
                            {t("usage.leftover.jobs.start")}
                          </Button>
                          <Button
                            size="sm"
                            variant="ghost"
                            disabled={busy()}
                            onClick={() =>
                              void run(() => props.port.leftover.removeJob({ jobId: job().id }, props.serverId))
                            }
                          >
                            {t("usage.leftover.jobs.remove")}
                          </Button>
                        </li>
                      )}
                    </For>
                  </ul>
                </Show>
                <form
                  class="leftover-job-form"
                  onSubmit={(event) => {
                    event.preventDefault();
                    const target = chosenAgent();
                    const text = prompt().trim();
                    if (!target || !text) return;
                    void run(() => props.port.leftover.addJob({ prompt: text, agentId: target }, props.serverId)).then(
                      (added) => {
                        if (added) setPrompt("");
                      },
                    );
                  }}
                >
                  <Field label={t("usage.leftover.jobs.prompt")}>
                    <Textarea
                      rows={2}
                      value={prompt()}
                      maxlength={LEFTOVER_LIMITS.prompt}
                      placeholder={t("usage.leftover.jobs.promptPlaceholder")}
                      onValueChange={setPrompt}
                    />
                  </Field>
                  <div class="leftover-job-form-row">
                    <Select<string>
                      options={agents().map((agent) => agent.id)}
                      value={chosenAgent() ?? undefined}
                      onChange={(value) => {
                        if (value) setAgentId(value);
                      }}
                      itemComponent={(itemProps) => (
                        <SelectItem item={itemProps.item}>{agentName(itemProps.item.rawValue)}</SelectItem>
                      )}
                    >
                      <SelectTrigger size="sm" aria-label={t("usage.leftover.jobs.agent")}>
                        <SelectValue<string>>{(selection) => agentName(selection.selectedOption())}</SelectValue>
                      </SelectTrigger>
                      <SelectContent />
                    </Select>
                    <Button type="submit" size="sm" disabled={busy() || !prompt().trim() || !chosenAgent()}>
                      {t("usage.leftover.jobs.add")}
                    </Button>
                  </div>
                </form>
                <Show when={current().started.length > 0}>
                  <div class="leftover-started">
                    <Heading as="h4" size="sm" class="leftover-panel-title">
                      {t("usage.leftover.jobs.started")}
                    </Heading>
                    <ul class="leftover-job-list">
                      <For each={current().started} keyed={(job) => job.id}>
                        {(job) => (
                          <li class="leftover-job">
                            <span class="leftover-job-copy">
                              <span class="leftover-job-prompt">{job().prompt}</span>
                              <span class="leftover-muted">
                                {agentName(job().agentId)} · {agentProviderName(job().provider)} ·{" "}
                                {text.format.date(new Date(job().startedAt), {
                                  weekday: "short",
                                  hour: "numeric",
                                  minute: "2-digit",
                                })}
                              </span>
                            </span>
                          </li>
                        )}
                      </For>
                    </ul>
                  </div>
                </Show>
              </div>
            </Show>
          </>
        )}
      </Show>
    </SettingsSection>
  );
}

function RuleSlider(props: {
  label: string;
  description?: string;
  value: number;
  range: { minimum: number; maximum: number };
  disabled: boolean;
  format: (value: number) => string;
  onCommit: (value: number) => void;
}) {
  const [draft, setDraft] = createSignal(untrack(() => props.value));
  createEffect(
    () => props.value,
    (value) => {
      setDraft(value);
    },
  );
  return (
    <SliderField
      label={props.label}
      description={props.description}
      value={draft()}
      minValue={props.range.minimum}
      maxValue={props.range.maximum}
      disabled={props.disabled}
      formatValue={props.format}
      onChange={setDraft}
      onChangeEnd={(value) => {
        if (value !== props.value) props.onCommit(value);
      }}
    />
  );
}
