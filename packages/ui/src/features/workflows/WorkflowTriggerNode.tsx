import type { AppTranslate } from "@codebot/i18n";
import {
  type RoutineScheduleDraft,
  routineScheduleFromDraft,
  routineScheduleToDraft,
} from "@codebot/team-client/routine-schedule-draft";
import {
  Bot,
  Button,
  CalendarClock,
  CopyButton,
  Hash,
  MessageSquare,
  MousePointerClick,
  Play,
  toast,
  Webhook,
  Zap,
} from "@codebot/ui";
import { createSignal, Show, untrack } from "solid-js";
import { useText } from "../../text";
import { RoutineSchedulePicker } from "../conversation/RoutineSchedulePicker";
import { RoutineWebhookSecretField } from "../conversation/RoutineWebhookEndpoint";
import { AnswerAction, AnswerProblems } from "./workflow-answer-parts";
import { useBoard } from "./workflow-board";
import { DISCORD_TRIGGER_DEFAULTS, DiscordIcon, DiscordTriggerRows } from "./workflow-discord-parts";
import { GITHUB_TRIGGER_DEFAULTS, GitHubIcon, GitHubTriggerRows, useGitHubTriggerReady } from "./workflow-github-parts";
import { knownTimeZone, localTimeZone, newTriggerSchedule, stableJson } from "./workflow-history";
import {
  asString,
  type Choice,
  NodeShell,
  NodeToolbar,
  oneOf,
  useField,
  useLocked,
  useStepRun,
  useTextField,
} from "./workflow-node-parts";
import { InputRow, SettingRow, SettingRows, SettingsFoot, StaticRow } from "./workflow-setting-rows";
import { SLACK_TRIGGER_DEFAULTS, SlackIcon, SlackTriggerRows } from "./workflow-slack-parts";
import { TELEGRAM_TRIGGER_DEFAULTS, TelegramIcon, TelegramTriggerRows } from "./workflow-telegram-parts";

type TriggerType = "schedule" | "manual" | "webhook" | "message" | "github" | "discord" | "telegram" | "slack";

const TRIGGERS = (t: AppTranslate): readonly Choice<TriggerType>[] => [
  {
    value: "schedule",
    label: t("workflow.trigger.type.schedule"),
    icon: () => <CalendarClock aria-hidden="true" />,
  },
  {
    value: "manual",
    label: t("workflow.trigger.type.manual"),
    icon: () => <MousePointerClick aria-hidden="true" />,
  },
  { value: "webhook", label: t("workflow.trigger.type.webhook"), icon: () => <Webhook aria-hidden="true" /> },
  {
    value: "message",
    label: t("workflow.trigger.type.message"),
    icon: () => <MessageSquare aria-hidden="true" />,
  },
  { value: "github", label: t("workflow.trigger.type.github"), icon: () => <GitHubIcon /> },
  { value: "discord", label: t("workflow.trigger.type.discord"), icon: () => <DiscordIcon /> },
  { value: "telegram", label: t("workflow.trigger.type.telegram"), icon: () => <TelegramIcon /> },
  { value: "slack", label: t("workflow.trigger.type.slack"), icon: () => <SlackIcon /> },
];

const TRIGGER_TYPES: readonly TriggerType[] = [
  "schedule",
  "manual",
  "webhook",
  "message",
  "github",
  "discord",
  "telegram",
  "slack",
];

const HOST_TYPES: readonly TriggerType[] = ["github", "discord", "telegram", "slack"];

const TRIGGER_DEFAULTS: Partial<Record<TriggerType, Record<string, string>>> = {
  github: GITHUB_TRIGGER_DEFAULTS,
  discord: DISCORD_TRIGGER_DEFAULTS,
  telegram: TELEGRAM_TRIGGER_DEFAULTS,
  slack: SLACK_TRIGGER_DEFAULTS,
};

const agentKey = (id: string) => JSON.stringify(["agent", id]);
const channelKey = (id: string) => JSON.stringify(["channel", id]);

function MessageTriggerRows(props: { id: string; locked: boolean }) {
  const board = useBoard();
  const { t } = useText();
  const [agentId] = useField<string>(() => props.id, "agentId", "", asString);
  const [channelId] = useField<string>(() => props.id, "channelId", "", asString);
  const [words, setWords] = useTextField(() => props.id, "text", "");
  const agents = (): Choice<string>[] =>
    board.catalogs().agents.map((agent) => ({
      value: agentKey(agent.id),
      label: agent.name,
      icon: () => <Bot aria-hidden="true" />,
    }));
  const channels = (): Choice<string>[] =>
    (board.catalogs().channels ?? []).map((channel) => ({
      value: channelKey(channel.id),
      label: channel.name,
      icon: () => <Hash aria-hidden="true" />,
    }));
  const groups = () => [
    ...(agents().length > 0 ? [{ label: t("workflow.trigger.message.agents"), choices: agents() }] : []),
    ...(channels().length > 0 ? [{ label: t("workflow.trigger.message.channels"), choices: channels() }] : []),
  ];
  const value = () => (channelId() ? channelKey(channelId()) : agentId() ? agentKey(agentId()) : "");
  const choose = (key: string) => {
    if (agents().some((choice) => choice.value === key)) {
      const agent = board.catalogs().agents.find((candidate) => agentKey(candidate.id) === key);
      if (agent) board.setFields(props.id, { agentId: agent.id, channelId: "" });
      return;
    }
    const channel = board.catalogs().channels?.find((candidate) => channelKey(candidate.id) === key);
    if (channel) board.setFields(props.id, { channelId: channel.id, agentId: "" });
  };
  return (
    <>
      <SettingRow
        name={t("workflow.trigger.message.gets")}
        value={value()}
        choices={groups().flatMap((group) => group.choices)}
        groups={groups()}
        placeholder={t("workflow.trigger.message.choose")}
        disabled={props.locked}
        onChange={choose}
      />
      <InputRow
        name={t("workflow.trigger.message.contains")}
        value={words()}
        placeholder={t("workflow.trigger.message.containsPlaceholder")}
        disabled={props.locked}
        onChange={setWords}
      />
    </>
  );
}

export function TriggerNode(props: {
  id: string;
  trigger?: TriggerType;
  connectionId?: string;
  placeId?: string;
  webhookUrl?: string | undefined;
  nextRun?: string | undefined;
  scheduleProblem?: boolean | undefined;
}) {
  const board = useBoard();
  const { t, format, errorMessage } = useText();
  const [trigger, setTrigger] = useField<TriggerType>(
    () => props.id,
    "trigger",
    untrack(() => props.trigger ?? "schedule"),
    oneOf(TRIGGER_TYPES),
  );
  const chooseTrigger = (value: TriggerType) => {
    const defaults = TRIGGER_DEFAULTS[value];
    const fromOther = trigger() !== value && HOST_TYPES.includes(trigger());
    if (!defaults || (board.field(props.id, "event") !== undefined && !fromOther)) return setTrigger(value);
    board.setFields(props.id, { trigger: value, ...defaults });
  };
  const offered = (type: TriggerType) => {
    const triggers = board.features()?.triggers;
    if (type === trigger()) return true;
    return HOST_TYPES.includes(type) ? triggers?.includes(type) === true : (triggers?.includes(type) ?? true);
  };
  const [edited, setEdited] = createSignal<RoutineScheduleDraft>();
  const schedule = () => {
    const saved = board.schedule(props.id) ?? newTriggerSchedule();
    const draft = edited();
    return draft && stableJson(routineScheduleFromDraft(draft)) === stableJson(saved)
      ? draft
      : routineScheduleToDraft(saved);
  };
  const changeSchedule = (draft: RoutineScheduleDraft) => {
    setEdited(draft);
    board.setSchedule(props.id, routineScheduleFromDraft(draft));
  };
  const [secret, setSecret] = createSignal<string | null>(null);
  const [creating, setCreating] = createSignal(false);
  const [created, setCreated] = createSignal(false);
  const rotate = async () => {
    const make = board.rotateWebhookSecret;
    if (!make) return;
    setSecret(await make(props.id));
    setCreated(true);
  };
  const create = () => {
    setCreating(true);
    rotate()
      .catch((cause: unknown) => toast.error(errorMessage(cause, t("routine.webhook.regenerateFailed"))))
      .finally(() => setCreating(false));
  };
  const [locked, setLocked] = useLocked(() => props.id);
  const run = useStepRun(untrack(() => props.id));
  const githubReady = useGitHubTriggerReady(() => props.id);
  const isGitHub = () => trigger() === "github";
  const runLabel = () => {
    if (isGitHub()) return t("workflow.trigger.runLastEvent");
    return trigger() === "manual" ? t("workflow.trigger.runWorkflow") : t("workflow.trigger.runNow");
  };
  const start = () => {
    if (isGitHub()) return board.github()?.runLastEvent(props.id);
    return board.runFrom ? board.runFrom(props.id) : run.start();
  };
  const nextRun = () => {
    if (!props.nextRun) return undefined;
    const timeZone = knownTimeZone(board.field(props.id, "timezone"));
    const shown = timeZone && timeZone !== localTimeZone() ? timeZone : undefined;
    return format.date(new Date(props.nextRun), {
      weekday: "short",
      day: "numeric",
      month: "short",
      hour: "2-digit",
      minute: "2-digit",
      ...(shown ? { timeZone: shown, timeZoneName: "short" } : {}),
    });
  };
  return (
    <NodeShell
      action={
        <Button
          class="wfn-run"
          fullWidth
          loading={run.running()}
          loadingLabel={t("workflow.node.running")}
          disabled={locked() || board.running() || (isGitHub() && !githubReady())}
          onClick={start}
        >
          {runLabel()}
          <Play aria-hidden="true" />
        </Button>
      }
      id={props.id}
      label={t("workflow.trigger.title")}
      icon={<Zap aria-hidden="true" />}
      kind="trigger"
      output="text"
      style={{ "--wfn-width": "320px" }}
      toolbar={
        <NodeToolbar id={props.id} name={t("workflow.trigger.name")} locked={locked()} onLock={setLocked}>
          <Show when={trigger() === "webhook"}>
            <AnswerAction id={props.id} field="answer" locked={locked()} />
          </Show>
        </NodeToolbar>
      }
    >
      <SettingRows
        head={
          <SettingRow
            name={t("workflow.trigger.type")}
            value={trigger()}
            choices={TRIGGERS(t).filter((choice) => offered(choice.value))}
            disabled={locked()}
            onChange={chooseTrigger}
          />
        }
      >
        <Show when={trigger() === "schedule"}>
          <div class="wfn-settings-block">
            <RoutineSchedulePicker
              schedule={schedule()}
              density="card"
              disabled={locked()}
              onChange={changeSchedule}
              onEditEnd={board.endScheduleEdit}
            />
          </div>
          <Show when={props.scheduleProblem}>
            <SettingsFoot>
              <StaticRow name={t("workflow.trigger.scheduleProblemName")}>
                <span class="wfn-row-text">{t("workflow.trigger.scheduleProblem")}</span>
              </StaticRow>
            </SettingsFoot>
          </Show>
          <Show when={nextRun()}>
            {(time) => (
              <SettingsFoot>
                <StaticRow name={t("workflow.trigger.nextRunName")}>
                  <span class="wfn-row-text">{time()}</span>
                </StaticRow>
              </SettingsFoot>
            )}
          </Show>
        </Show>
        <Show when={trigger() === "webhook" ? props.webhookUrl : undefined}>
          {(url) => (
            <div class="wfn-row" data-static="">
              <span class="wfn-row-name">{t("workflow.trigger.webhook.address")}</span>
              <code class="wfn-row-value wfn-row-code">{url()}</code>
              <CopyButton value={url()} iconOnly label={t("workflow.trigger.copyWebhook")} />
            </div>
          )}
        </Show>
        <Show when={trigger() === "webhook" && !props.webhookUrl && created()}>
          <StaticRow name={t("workflow.trigger.webhook.address")}>
            <span class="wfn-row-text">{t("routine.webhook.urlPendingOffline")}</span>
          </StaticRow>
        </Show>
        <Show when={trigger() === "webhook" && board.rotateWebhookSecret}>
          <Show
            when={props.webhookUrl || secret() || created()}
            fallback={
              <Button
                size="sm"
                variant="secondary"
                loading={creating()}
                loadingLabel={t("workflow.trigger.webhook.creating")}
                disabled={locked()}
                onClick={create}
              >
                {t("workflow.trigger.webhook.create")}
              </Button>
            }
          >
            <div class="wfn-settings-block">
              <RoutineWebhookSecretField
                secret={secret()}
                onSecretDismiss={() => setSecret(null)}
                onRegenerateSecret={rotate}
              />
            </div>
          </Show>
        </Show>
        <Show when={trigger() === "webhook"}>
          <AnswerProblems id={props.id} />
        </Show>
        <Show when={trigger() === "message"}>
          <MessageTriggerRows id={props.id} locked={locked()} />
        </Show>
        <Show when={isGitHub()}>
          <GitHubTriggerRows id={props.id} locked={locked()} />
        </Show>
        <Show when={trigger() === "discord"}>
          <DiscordTriggerRows id={props.id} locked={locked()} />
        </Show>
        <Show when={trigger() === "telegram"}>
          <TelegramTriggerRows id={props.id} locked={locked()} />
        </Show>
        <Show when={trigger() === "slack"}>
          <SlackTriggerRows id={props.id} locked={locked()} />
        </Show>
      </SettingRows>
    </NodeShell>
  );
}
