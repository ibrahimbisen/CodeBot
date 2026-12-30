import type {
  AgentBackgroundProcess,
  BackgroundProcess,
  ConversationSubagent,
  SubagentTranscript,
} from "@codebot/contracts/ipc";
import type { AppTranslate } from "@codebot/i18n";
import { UNLISTED_BACKGROUND_KIND } from "@codebot/team-client/background-commands";
import {
  ArrowLeft,
  Badge,
  Bot,
  Button,
  ChevronRight,
  Popover,
  Server,
  SquareTerminal,
  TriangleAlert,
} from "@codebot/ui";
import {
  createClock,
  StepGlyph,
  SUBAGENT_STATE_LABEL,
  SubagentStatus,
  timeOf,
  useDuration,
} from "@codebot/ui/features/conversation/Subagents";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createEffect, createSignal, createUniqueId, For, onCleanup, type ParentProps, Show } from "solid-js";
import { effortLabelKey } from "../../components/provider-model-options";
import { RunningSubagents } from "./RunningSubagents";
import { branchRuns, buildSubagentTree, descendantsOf, type SubagentNode, subagentModelName } from "./subagent-tree";

const SUBAGENT_STEP_PREVIEW = 6;
const GENERAL_AGENT_TYPE = "general-purpose";

export interface BackgroundActivityProps {
  subagents: readonly ConversationSubagent[];
  subagentsRunning?: number | undefined;
  subagentThread?: ((subagentId: string) => string | undefined) | undefined;
  processes: readonly AgentBackgroundProcess[];
  programs?: readonly BackgroundProcess[] | undefined;
  /**
   * Stops these subagents (one and the helpers under it). Give it only when the provider can stop one subagent.
   * A subagent that `canStopSubagent` refuses has no Stop button.
   */
  onStopSubagents?: ((subagents: readonly ConversationSubagent[]) => Promise<void>) | undefined;
  /** Which subagents can be stopped. The default is those with a `taskId`. */
  canStopSubagent?: ((subagent: ConversationSubagent) => boolean) | undefined;
  /** Stops one background command. Give it only when the provider can stop one. */
  onStopProcess?: ((process: AgentBackgroundProcess) => Promise<void>) | undefined;
  /** Reads the saved transcript of a subagent. Give it only when the provider keeps one. */
  readTranscript?: ((subagent: ConversationSubagent) => Promise<SubagentTranscript>) | undefined;
}

type Timed = Pick<ConversationSubagent, "startedAt" | "endedAt">;

function elapsed(item: Timed, now: number): number {
  return timeOf(item.endedAt, now) - timeOf(item.startedAt, now);
}

function runningCount(items: readonly { status: string }[]): number {
  return items.filter((item) => item.status === "running").length;
}

export function BackgroundActivityPanel(props: BackgroundActivityProps) {
  const { t } = useText();
  const programs = () => props.programs ?? [];
  const now = createClock(() => runningCount(props.subagents) + runningCount(props.processes) + programs().length > 0);
  const finishedProcesses = () => props.processes.some((process) => process.status !== "running");
  const tree = () => buildSubagentTree(props.subagents);
  const [folds, setFolds] = createSignal<Readonly<Record<string, boolean>>>({});
  const [transcriptOf, setTranscriptOf] = createSignal<string | undefined>();
  const transcriptSubagent = () => props.subagents.find((subagent) => subagent.id === transcriptOf());
  const treeContext: SubagentTreeContext = {
    now,
    isOpen: (node) => folds()[node.subagent.id] ?? branchRuns(node),
    toggle: (node) => setFolds({ ...folds(), [node.subagent.id]: !(folds()[node.subagent.id] ?? branchRuns(node)) }),
    setOpen: (node, open) => setFolds({ ...folds(), [node.subagent.id]: open }),
    thread: (id) => props.subagentThread?.(id),
    canStop: (subagent) => (props.canStopSubagent ? props.canStopSubagent(subagent) : Boolean(subagent.taskId)),
    stop: props.onStopSubagents ? (subagents) => props.onStopSubagents?.(subagents) ?? Promise.resolve() : undefined,
    openTranscript: props.readTranscript ? (subagent) => setTranscriptOf(subagent.id) : undefined,
    titleOf: (id) => {
      const found = props.subagents.find((subagent) => subagent.id === id);
      return found ? found.title || found.agentType || found.id : undefined;
    },
  };
  return (
    <div class="background-activity">
      <Show when={transcriptSubagent()}>
        {(subagent) => (
          <SubagentTranscriptView
            subagent={subagent()}
            read={props.readTranscript}
            now={now()}
            onBack={() => setTranscriptOf(undefined)}
          />
        )}
      </Show>
      <Show when={!transcriptSubagent()}>
        <Show
          when={props.subagents.length + props.processes.length + programs().length > 0}
          fallback={
            <div class="background-activity-empty" role="status">
              <span class="background-activity-empty-mark" aria-hidden="true">
                <Bot />
              </span>
              <p class="background-activity-empty-title">{t("agent.background.emptyTitle")}</p>
              <p class="background-activity-empty-body">{t("agent.background.emptyBody")}</p>
            </div>
          }
        >
          <div class="background-activity-sections">
            <Show when={props.subagents.length > 0}>
              <ActivitySection
                title={t("agent.background.subagents")}
                running={props.subagentsRunning ?? runningCount(props.subagents)}
                icon={<Bot aria-hidden="true" />}
                bare
              >
                <SubagentBranch nodes={tree()} context={treeContext} root />
              </ActivitySection>
            </Show>
            <Show when={props.processes.length > 0}>
              <ActivitySection
                title={t("agent.background.processes")}
                running={runningCount(props.processes)}
                icon={<SquareTerminal aria-hidden="true" />}
              >
                <For each={props.processes} keyed={(process) => process.id}>
                  {(process) => <ProcessItem process={process()} now={now()} stop={props.onStopProcess} />}
                </For>
              </ActivitySection>
            </Show>
            <Show when={programs().length > 0}>
              <ActivitySection
                title={t("agent.background.programs")}
                running={programs().length}
                icon={<Server aria-hidden="true" />}
              >
                <For each={programs()} keyed={(program) => program.id}>
                  {(program) => <ProgramItem program={program()} now={now()} />}
                </For>
              </ActivitySection>
            </Show>
          </div>
          <Show when={finishedProcesses()}>
            <p class="background-activity-note">{t("agent.background.kept")}</p>
          </Show>
        </Show>
      </Show>
    </div>
  );
}

function ActivitySection(props: ParentProps<{ title: string; running: number; icon: JSX.Element; bare?: boolean }>) {
  const { t } = useText();
  const headingId = createUniqueId();
  return (
    <section class="background-activity-section" aria-labelledby={headingId}>
      <h3 class="background-activity-heading" id={headingId}>
        {props.icon}
        <span>{props.title}</span>
        <Show when={props.running > 0}>
          <Badge variant="info-light" class="background-activity-count">
            {t("agent.background.running", { count: props.running })}
          </Badge>
        </Show>
      </h3>
      <Show when={props.bare} fallback={<ul class="background-activity-list">{props.children}</ul>}>
        {props.children}
      </Show>
    </section>
  );
}

function ActivityItem(
  props: ParentProps<{
    status: ConversationSubagent["status"];
    title: string;
    detail: string;
    mono?: boolean;
    time: string;
  }>,
) {
  const { t } = useText();
  const [open, setOpen] = createSignal(false);
  const detailsId = createUniqueId();
  const state = () => t(SUBAGENT_STATE_LABEL[props.status]).toLocaleLowerCase();
  return (
    <li class="background-activity-item" data-open={open() ? "" : undefined}>
      <Button
        type="button"
        variant="ghost"
        class="background-activity-row"
        aria-expanded={open() ? "true" : "false"}
        aria-controls={open() ? detailsId : undefined}
        aria-label={t("agent.background.details", { title: props.title, state: state() })}
        onClick={() => setOpen(!open())}
      >
        <SubagentStatus status={props.status} />
        <span class="background-activity-row-copy">
          <span class="background-activity-row-title" dir="auto">
            {props.title}
          </span>
          <Show when={props.detail}>
            <span
              class={["background-activity-row-detail", { "background-activity-mono": props.mono === true }]}
              dir={props.mono ? "ltr" : "auto"}
            >
              {props.detail}
            </span>
          </Show>
        </span>
        <span class="background-activity-time">{props.time}</span>
        <ChevronRight class="background-activity-chevron" aria-hidden="true" />
      </Button>
      <Show when={open()}>
        <div class="background-activity-details" id={detailsId}>
          {props.children}
        </div>
      </Show>
    </li>
  );
}

function DetailBlock(props: ParentProps<{ label: string }>) {
  return (
    <div class="background-activity-block">
      <span class="background-activity-label">{props.label}</span>
      {props.children}
    </div>
  );
}

interface SubagentTreeContext {
  now: () => number;
  isOpen: (node: SubagentNode) => boolean;
  toggle: (node: SubagentNode) => void;
  setOpen: (node: SubagentNode, open: boolean) => void;
  thread: (id: string) => string | undefined;
  canStop: (subagent: ConversationSubagent) => boolean;
  stop: ((subagents: readonly ConversationSubagent[]) => Promise<void>) | undefined;
  openTranscript: ((subagent: ConversationSubagent) => void) | undefined;
  titleOf: (id: string) => string | undefined;
}

const ROW_SELECTOR = "[data-subagent-row]";

function SubagentBranch(props: {
  nodes: readonly SubagentNode[];
  context: SubagentTreeContext;
  label?: string;
  root?: boolean;
}) {
  return (
    <ul
      class="background-activity-list background-activity-subagents"
      data-subagent-root={props.root ? "" : undefined}
      aria-label={props.label}
    >
      <For each={props.nodes} keyed={(node) => node.subagent.id}>
        {(node) => <SubagentTreeItem node={node()} context={props.context} />}
      </For>
    </ul>
  );
}

function moveFocus(from: HTMLElement, where: "next" | "previous" | "first" | "last") {
  const root = from.closest("[data-subagent-root]");
  const rows = Array.from(root?.querySelectorAll<HTMLElement>(ROW_SELECTOR) ?? []);
  const at = rows.indexOf(from);
  const target = { next: rows[at + 1], previous: rows[at - 1], first: rows[0], last: rows.at(-1) }[where];
  target?.focus();
}

function parentRow(from: HTMLElement): HTMLElement | undefined {
  const list = from.closest("li")?.parentElement;
  return list?.closest("li")?.querySelector<HTMLElement>(ROW_SELECTOR) ?? undefined;
}

function effortName(t: AppTranslate, effort: string | undefined): string | undefined {
  const key = effortLabelKey(effort);
  return key && t(key);
}

function SubagentTreeItem(props: { node: SubagentNode; context: SubagentTreeContext }) {
  const { t } = useText();
  const duration = useDuration();
  const [showDetails, setShowDetails] = createSignal(false);
  const detailsId = createUniqueId();
  const subagent = () => props.node.subagent;
  const open = () => props.context.isOpen(props.node);
  const helpers = () => descendantsOf(props.node);
  const hasHelpers = () => props.node.children.length > 0;
  const failedHelpers = () => helpers().filter((helper) => helper.status === "failed").length;
  const waitingFor = () =>
    props.node.children.filter((child) => child.subagent.status === "running" && !child.subagent.background).length;
  const title = () => subagent().title || subagent().agentType || subagent().id;
  const state = () => t(SUBAGENT_STATE_LABEL[subagent().status]);
  const parentTitle = () => (subagent().parentId ? props.context.titleOf(subagent().parentId ?? "") : undefined);
  const kind = () => (subagent().agentType === GENERAL_AGENT_TYPE ? null : subagent().agentType);
  const activity = () => {
    const item = subagent();
    if (item.status === "failed") return item.error ?? "";
    if (item.status === "running" && waitingFor() > 0) return t("agent.background.waitingFor", { count: waitingFor() });
    const last = item.status === "stopped" ? undefined : item.steps.at(-1)?.text;
    return last ?? (item.status === "stopped" ? state() : "");
  };
  const detail = () =>
    [
      subagentModelName(subagent().model),
      effortName(t, subagent().effort),
      props.context.thread(subagent().id),
      kind(),
      activity(),
    ]
      .filter(Boolean)
      .join(" · ");
  const helpersLabel = () =>
    failedHelpers() > 0
      ? t("agent.background.helpersFailed", { count: helpers().length, failed: failedHelpers() })
      : t("agent.background.helpers", { count: helpers().length });
  const onKeyDown = (event: KeyboardEvent) => {
    const row = event.currentTarget;
    if (!(row instanceof HTMLElement)) return;
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const rtl = getComputedStyle(row).direction === "rtl";
    const key =
      event.key === "ArrowRight"
        ? rtl
          ? "ArrowLeft"
          : "ArrowRight"
        : event.key === "ArrowLeft"
          ? rtl
            ? "ArrowRight"
            : "ArrowLeft"
          : event.key;
    if (key === "ArrowDown") moveFocus(row, "next");
    else if (key === "ArrowUp") moveFocus(row, "previous");
    else if (key === "Home") moveFocus(row, "first");
    else if (key === "End") moveFocus(row, "last");
    else if (key === "ArrowRight" && hasHelpers()) {
      if (!open()) props.context.setOpen(props.node, true);
      else moveFocus(row, "next");
    } else if (key === "ArrowLeft") {
      if (hasHelpers() && open()) props.context.setOpen(props.node, false);
      else parentRow(row)?.focus();
    } else return;
    event.preventDefault();
  };
  return (
    <li
      class="background-activity-item background-activity-subagent"
      data-open={showDetails() ? "" : undefined}
      data-level={props.node.level}
      style={{ "--subagent-level": props.node.level - 1 }}
    >
      <div class="background-activity-subagent-line">
        <Show
          when={hasHelpers()}
          fallback={<span class="background-activity-fold background-activity-fold-spacer" aria-hidden="true" />}
        >
          <Button
            type="button"
            variant="ghost"
            class="background-activity-fold"
            aria-expanded={open() ? "true" : "false"}
            aria-label={t(open() ? "agent.background.hideHelpers" : "agent.background.showHelpers", { title: title() })}
            onClick={() => props.context.toggle(props.node)}
          >
            <ChevronRight aria-hidden="true" />
          </Button>
        </Show>
        <Button
          type="button"
          variant="ghost"
          class="background-activity-row"
          data-subagent-row=""
          data-state={subagent().status}
          aria-expanded={showDetails() ? "true" : "false"}
          aria-controls={showDetails() ? detailsId : undefined}
          onClick={() => setShowDetails(!showDetails())}
          onKeyDown={onKeyDown}
        >
          <SubagentStatus status={subagent().status} />
          <span class="background-activity-row-copy">
            <span class="background-activity-row-title" dir="auto">
              {title()}
            </span>
            <Show when={detail()}>
              <span class="background-activity-row-detail" dir="auto">
                {detail()}
              </span>
            </Show>
          </span>
          <span class="background-activity-row-side">
            <span class="background-activity-time">{duration(elapsed(subagent(), props.context.now()))}</span>
            <Show when={hasHelpers() && !open()}>
              <span class="background-activity-pill" data-failed={failedHelpers() > 0 ? "" : undefined}>
                {helpersLabel()}
              </span>
            </Show>
          </span>
        </Button>
      </div>
      <Show when={showDetails()}>
        <SubagentDetails
          id={detailsId}
          node={props.node}
          context={props.context}
          parentTitle={parentTitle()}
          kind={kind()}
          hasRunningHelpers={helpers().some((helper) => helper.status === "running")}
        />
      </Show>
      <Show when={hasHelpers() && open()}>
        <SubagentBranch
          nodes={props.node.children}
          context={props.context}
          label={t("agent.background.helpersOf", { title: title() })}
        />
      </Show>
    </li>
  );
}

function SubagentDetails(props: {
  id: string;
  node: SubagentNode;
  context: SubagentTreeContext;
  parentTitle: string | undefined;
  kind: string | null;
  hasRunningHelpers: boolean;
}) {
  const { t } = useText();
  const [stopping, setStopping] = createSignal(false);
  const [failure, setFailure] = createSignal("");
  const subagent = () => props.node.subagent;
  const lastText = () => subagent().steps.findLast((step) => step.kind === "text")?.text ?? "";
  const steps = () => subagent().steps.slice(-SUBAGENT_STEP_PREVIEW);
  const canStop = () =>
    props.context.stop !== undefined && subagent().status === "running" && props.context.canStop(subagent());
  const canOpen = () => props.context.openTranscript !== undefined && Boolean(subagent().taskId);
  const facts = () =>
    [
      [t("agent.background.model"), subagentModelName(subagent().model)],
      [t("agent.background.effort"), effortName(t, subagent().effort)],
      [t("agent.background.type"), props.kind],
      [t("agent.background.startedBy"), props.parentTitle],
    ].filter((fact): fact is [string, string] => Boolean(fact[1]));
  const stop = async () => {
    const targets = [
      ...descendantsOf(props.node)
        .filter((helper) => helper.status === "running")
        .reverse(),
      subagent(),
    ].filter((target) => props.context.canStop(target));
    setStopping(true);
    setFailure("");
    try {
      await props.context.stop?.(targets);
    } catch (error) {
      setFailure(error instanceof Error ? error.message : String(error));
    } finally {
      setStopping(false);
    }
  };
  return (
    <div class="background-activity-details" id={props.id}>
      <Show when={subagent().prompt}>
        {(prompt) => (
          <DetailBlock label={t("agent.background.task")}>
            <p class="background-activity-text background-activity-clamp" dir="auto">
              {prompt()}
            </p>
          </DetailBlock>
        )}
      </Show>
      <Show when={facts().length > 0}>
        <dl class="background-activity-facts">
          <For each={facts()} keyed={(fact) => fact[0]}>
            {(fact) => (
              <div class="background-activity-fact">
                <dt>{fact()[0]}</dt>
                <dd dir="auto">{fact()[1]}</dd>
              </div>
            )}
          </For>
        </dl>
      </Show>
      <Show when={subagent().status !== "running" && lastText()}>
        {(text) => (
          <DetailBlock label={t("agent.background.result")}>
            <p class="background-activity-text" dir="auto">
              {text()}
            </p>
          </DetailBlock>
        )}
      </Show>
      <Show when={subagent().status === "running" && steps().length > 0}>
        <DetailBlock label={t("agent.background.stepsNow")}>
          <ol class="background-activity-steps">
            <For each={steps()} keyed={(step) => step.id}>
              {(step) => (
                <li class="background-activity-step">
                  <StepGlyph kind={step().kind} class="background-activity-step-glyph" />
                  <span dir={step().kind === "command" ? "ltr" : "auto"}>{step().text}</span>
                </li>
              )}
            </For>
          </ol>
        </DetailBlock>
      </Show>
      <Show when={subagent().error}>
        {(error) => (
          <p class="background-activity-error">
            <TriangleAlert aria-hidden="true" />
            {error()}
          </p>
        )}
      </Show>
      <Show when={canOpen() || canStop()}>
        <div class="background-activity-actions">
          <Show when={canOpen()}>
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => props.context.openTranscript?.(subagent())}
            >
              {t("agent.background.openTranscript")}
            </Button>
          </Show>
          <Show when={canStop()}>
            <Button
              type="button"
              variant="destructive-ghost"
              size="sm"
              class="background-activity-stop"
              disabled={stopping()}
              onClick={() => void stop()}
            >
              {stopping()
                ? t("agent.background.stopping")
                : props.hasRunningHelpers
                  ? t("agent.background.stopWithHelpers")
                  : t("agent.background.stop")}
            </Button>
          </Show>
        </div>
        <Show when={failure()}>
          <p class="background-activity-error" role="alert">
            <TriangleAlert aria-hidden="true" />
            {t("agent.background.stopFailed", { error: failure() })}
          </p>
        </Show>
      </Show>
    </div>
  );
}

const TRANSCRIPT_REFRESH_MS = 2_000;
const TRANSCRIPT_READ_LIMIT_MS = 30_000;

function SubagentTranscriptView(props: {
  subagent: ConversationSubagent;
  read: ((subagent: ConversationSubagent) => Promise<SubagentTranscript>) | undefined;
  now: number;
  onBack: () => void;
}) {
  const { t } = useText();
  const duration = useDuration();
  const [transcript, setTranscript] = createSignal<SubagentTranscript | undefined>();
  const [failure, setFailure] = createSignal("");
  const running = () => props.subagent.status === "running";
  let request = 0;
  let firstWanted = 1;
  let readingSince: number | undefined;
  const forgetReads = () => {
    firstWanted = request + 1;
    readingSince = undefined;
  };
  const load = () => {
    if (readingSince !== undefined && Date.now() - readingSince < TRANSCRIPT_READ_LIMIT_MS) return;
    const read = props.read?.(props.subagent);
    if (!read) return;
    const current = ++request;
    readingSince = Date.now();
    const settle = (show: () => void) => {
      if (current < firstWanted) return;
      firstWanted = current + 1;
      if (current === request) readingSince = undefined;
      show();
    };
    read.then(
      (value) =>
        settle(() => {
          setTranscript(value);
          setFailure("");
        }),
      (error: unknown) => settle(() => setFailure(error instanceof Error ? error.message : String(error))),
    );
  };
  createEffect(
    () => [props.subagent.id, running()] as const,
    ([, live]) => {
      load();
      const timer = live ? window.setInterval(load, TRANSCRIPT_REFRESH_MS) : undefined;
      return () => {
        forgetReads();
        if (timer !== undefined) window.clearInterval(timer);
      };
    },
  );
  onCleanup(forgetReads);
  const title = () => props.subagent.title || props.subagent.agentType || props.subagent.id;
  return (
    <section class="background-activity-transcript" aria-label={t("agent.background.transcript")}>
      <div class="background-activity-transcript-head">
        <Button type="button" variant="ghost" size="sm" onClick={props.onBack}>
          <ArrowLeft aria-hidden="true" />
          {t("agent.background.transcriptBack")}
        </Button>
      </div>
      <div class="background-activity-transcript-body">
        <div class="background-activity-transcript-title">
          <SubagentStatus status={props.subagent.status} />
          <span class="background-activity-row-title" dir="auto">
            {title()}
          </span>
          <span class="background-activity-time">{duration(elapsed(props.subagent, props.now))}</span>
        </div>
        <Show when={failure() && !transcript()}>
          <p class="background-activity-error" role="alert">
            <TriangleAlert aria-hidden="true" />
            {t("agent.background.transcriptFailed", { error: failure() })}
          </p>
        </Show>
        <Show when={!failure() && !transcript()}>
          <p class="background-activity-text background-activity-muted" role="status">
            {t("agent.background.transcriptLoading")}
          </p>
        </Show>
        <Show when={transcript()}>
          {(value) => (
            <>
              <Show when={value().omitted > 0 || value().partial}>
                <p class="background-activity-note-inline" role="note">
                  {value().omitted > 0
                    ? t("agent.background.transcriptOmitted", { count: value().omitted })
                    : t("agent.background.transcriptPartial")}
                </p>
              </Show>
              <Show when={value().task}>
                {(task) => (
                  <DetailBlock label={t("agent.background.task")}>
                    <p class="background-activity-text" dir="auto">
                      {task()}
                    </p>
                  </DetailBlock>
                )}
              </Show>
              <Show
                when={value().steps.length > 0}
                fallback={
                  <p class="background-activity-text background-activity-muted">
                    {t("agent.background.transcriptEmpty")}
                  </p>
                }
              >
                <ol class="background-activity-steps background-activity-transcript-steps">
                  <For each={value().steps} keyed={(step) => step.id}>
                    {(step) => (
                      <li class="background-activity-step">
                        <StepGlyph kind={step().kind} class="background-activity-step-glyph" />
                        <span dir={step().kind === "command" ? "ltr" : "auto"}>{step().text}</span>
                      </li>
                    )}
                  </For>
                </ol>
              </Show>
              <Show when={!running() && value().answer}>
                {(answer) => (
                  <DetailBlock label={t("agent.background.answer")}>
                    <p class="background-activity-text" dir="auto">
                      {answer()}
                    </p>
                  </DetailBlock>
                )}
              </Show>
            </>
          )}
        </Show>
      </div>
    </section>
  );
}

function ProcessItem(props: {
  process: AgentBackgroundProcess;
  now: number;
  stop: ((process: AgentBackgroundProcess) => Promise<void>) | undefined;
}) {
  const { t } = useText();
  const [stopping, setStopping] = createSignal(false);
  const [failure, setFailure] = createSignal("");
  const stop = async () => {
    setStopping(true);
    setFailure("");
    try {
      await props.stop?.(props.process);
    } catch (error) {
      setFailure(error instanceof Error ? error.message : String(error));
    } finally {
      setStopping(false);
    }
  };
  const duration = useDuration();
  const exitCode = () =>
    props.process.exitCode === null ? null : t("agent.background.exitCode", { code: props.process.exitCode });
  const unlisted = () => props.process.kind === UNLISTED_BACKGROUND_KIND;
  const title = () =>
    unlisted() ? t("agent.background.unlistedTitle") : props.process.title || props.process.command || props.process.id;
  const detail = () => {
    const command = props.process.command && props.process.command !== title() ? props.process.command : "";
    return [command, exitCode()].filter(Boolean).join(" · ");
  };
  return (
    <ActivityItem
      status={props.process.status}
      title={title()}
      detail={detail()}
      mono={Boolean(props.process.command && props.process.command !== title())}
      time={duration(elapsed(props.process, props.now))}
    >
      <Show when={props.process.command}>
        {(command) => (
          <DetailBlock label={t("agent.background.command")}>
            <pre class="background-activity-code">{command()}</pre>
          </DetailBlock>
        )}
      </Show>
      <Show when={props.process.summary}>
        {(summary) => (
          <DetailBlock label={t("agent.background.result")}>
            <p class="background-activity-text" dir="auto">
              {summary()}
            </p>
          </DetailBlock>
        )}
      </Show>
      <Show when={props.process.status !== "running"}>
        <DetailBlock label={t("agent.background.output")}>
          <Show
            when={props.process.output}
            fallback={
              <p class="background-activity-text background-activity-muted">{t("agent.background.noOutput")}</p>
            }
          >
            {(output) => <pre class="background-activity-code background-activity-output">{output()}</pre>}
          </Show>
        </DetailBlock>
      </Show>
      <Show when={unlisted()}>
        <p class="background-activity-text background-activity-muted">{t("agent.background.unlistedNote")}</p>
      </Show>
      <Show when={props.stop !== undefined && props.process.status === "running" && !unlisted()}>
        <div class="background-activity-actions">
          <Button
            type="button"
            variant="destructive-ghost"
            size="sm"
            class="background-activity-stop"
            disabled={stopping()}
            onClick={() => void stop()}
          >
            {stopping() ? t("agent.background.stopping") : t("agent.background.stopCommand")}
          </Button>
        </div>
        <Show when={failure()}>
          <p class="background-activity-error" role="alert">
            <TriangleAlert aria-hidden="true" />
            {t("agent.background.stopCommandFailed", { error: failure() })}
          </p>
        </Show>
      </Show>
    </ActivityItem>
  );
}

function ProgramItem(props: { program: BackgroundProcess; now: number }) {
  const { t, format } = useText();
  const duration = useDuration();
  const ports = () =>
    props.program.ports.length > 0
      ? t("settings.backgroundProcesses.ports", {
          count: props.program.ports.length,
          ports: format.list(props.program.ports.map(String)),
        })
      : "";
  const pid = () => t("agent.background.pid", { pid: props.program.pid });
  return (
    <ActivityItem
      status="running"
      title={props.program.command}
      detail={[ports(), pid()].filter(Boolean).join(" · ")}
      time={duration(props.now - props.program.startedAt)}
    >
      <DetailBlock label={t("agent.background.command")}>
        <pre class="background-activity-code">{props.program.command}</pre>
      </DetailBlock>
      <p class="background-activity-text background-activity-muted">{t("agent.background.programNote")}</p>
    </ActivityItem>
  );
}

export interface BackgroundActivityButtonProps {
  subagents: number | undefined;
  processes: number;
  children: JSX.Element;
}

export function BackgroundActivityButton(props: BackgroundActivityButtonProps) {
  const { t } = useText();
  return (
    <Popover.Root placement="bottom-start" gutter={6}>
      <Popover.Trigger
        class="background-activity-trigger no-drag"
        aria-label={t("agent.background.open")}
        title={t("agent.background.open")}
      >
        <RunningSubagents count={props.subagents} processes={props.processes} />
      </Popover.Trigger>
      <BackgroundActivitySurface>{props.children}</BackgroundActivitySurface>
    </Popover.Root>
  );
}

export interface BackgroundActivityPopoverProps {
  open: boolean;
  anchor: HTMLElement | undefined;
  placement?: "right-start" | "bottom-start" | undefined;
  onClose: () => void;
  children: JSX.Element;
}

export function BackgroundActivityPopover(props: BackgroundActivityPopoverProps) {
  return (
    <Popover.Root
      open={props.open}
      onOpenChange={(open) => {
        if (!open) props.onClose();
      }}
      anchorRef={() => props.anchor}
      placement={props.placement ?? "right-start"}
      gutter={10}
    >
      <BackgroundActivitySurface>{props.children}</BackgroundActivitySurface>
    </Popover.Root>
  );
}

function BackgroundActivitySurface(props: { children: JSX.Element }) {
  const { t } = useText();
  return (
    <Popover.Portal>
      <Popover.Content class="ui-popover-menu-surface background-activity-popover">
        <Popover.Title class="background-activity-title">{t("agent.background.title")}</Popover.Title>
        {props.children}
      </Popover.Content>
    </Popover.Portal>
  );
}
