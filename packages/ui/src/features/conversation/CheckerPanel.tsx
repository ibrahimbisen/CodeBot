import {
  AGENT_CHECKER_LIMITS,
  type AgentChecker,
  type AgentCheckerAction,
  type AgentCheckerEndReason,
  type StartAgentCheckerInput,
} from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import { Button, Checkbox, Field, Input, NativeSelect, Textarea, X } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createStore, createUniqueId, For, Show } from "solid-js";

const QUICK_MINUTES = [5, 10, 30, 60] as const;

const ENDED_TEXT = {
  done: "conversation.checker.ended.done",
  count: "conversation.checker.ended.count",
  time: "conversation.checker.ended.time",
  stopped: "conversation.checker.ended.stopped",
  access: "conversation.checker.ended.access",
  "send-failed": "conversation.checker.ended.sendFailed",
} as const satisfies Record<AgentCheckerEndReason, AppTextKey>;

const STOP_MODES = ["hours", "count", "done"] as const;

type StopMode = (typeof STOP_MODES)[number];

export type CheckerDraft = Omit<StartAgentCheckerInput, "agentId">;

export interface CheckerPanelProps {
  agentName: string;
  checkers: readonly AgentChecker[];
  now: number;
  error: string | null;
  unsupported: string | null;
  busy: boolean;
  onStart: (draft: CheckerDraft) => void;
  onControl: (checkerId: string, action: AgentCheckerAction) => void;
  onClosePanel: () => void;
  resizer?: JSX.Element;
}

function wholeNumber(text: string, low: number, high: number): number | null {
  const value = Number(text);
  return text.trim() !== "" && Number.isInteger(value) && value >= low && value <= high ? value : null;
}

export function CheckerPanel(props: CheckerPanelProps) {
  const { t, format } = useText();
  const doneId = createUniqueId();
  const [form, setForm] = createStore<{
    message: string | null;
    minutes: string;
    mode: StopMode;
    hours: string;
    count: string;
    onDone: boolean;
  }>({ message: null, minutes: "10", mode: "hours", hours: "2", count: "12", onDone: true });
  const message = () => form.message ?? t("conversation.checker.defaultMessage");
  const minutes = () =>
    wholeNumber(form.minutes, AGENT_CHECKER_LIMITS.minIntervalMinutes, AGENT_CHECKER_LIMITS.maxIntervalMinutes);
  const hours = () => wholeNumber(form.hours, 1, AGENT_CHECKER_LIMITS.maxHours);
  const count = () => wholeNumber(form.count, 1, AGENT_CHECKER_LIMITS.maxMessages);
  const full = () =>
    props.checkers.filter((checker) => checker.status !== "ended").length >= AGENT_CHECKER_LIMITS.running;
  const draft = (): CheckerDraft | null => {
    const intervalMinutes = minutes();
    const text = message().trim();
    if (intervalMinutes === null || !text || full() || props.busy) return null;
    const base = { message: text, intervalMinutes, onDone: form.mode === "done" || form.onDone };
    if (form.mode === "done") return base;
    if (form.mode === "hours") {
      const value = hours();
      return value === null ? null : { ...base, hours: value };
    }
    const value = count();
    return value === null ? null : { ...base, count: value };
  };
  const start = (event: Event) => {
    event.preventDefault();
    const next = draft();
    if (next) props.onStart(next);
  };
  const limitNote = () => {
    if (form.mode === "done") return t("conversation.checker.doneLimit");
    if (form.mode === "count") return t("conversation.checker.countLimit");
    return t("conversation.checker.hoursLimit", { hours: AGENT_CHECKER_LIMITS.maxHours });
  };
  const state = (checker: AgentChecker) => {
    if (checker.status === "ended") return t(ENDED_TEXT[checker.endReason ?? "stopped"]);
    if (checker.status === "paused") return t("conversation.checker.paused");
    if (checker.nextAt === null) return t("conversation.checker.lastSent");
    if (checker.waiting) return t("conversation.checker.waiting");
    return t("conversation.checker.nextAt", {
      time: format.date(new Date(checker.nextAt), { hour: "numeric", minute: "2-digit" }),
    });
  };
  const sent = (checker: AgentChecker) =>
    checker.count === null
      ? t("conversation.checker.sent", { count: checker.sent })
      : t("conversation.checker.sentOf", { sent: checker.sent, count: checker.count });
  const left = (checker: AgentChecker) => {
    const total = Math.max(0, Math.ceil((Date.parse(checker.endsAt) - props.now) / 60_000));
    return total < 60
      ? t("conversation.checker.leftMinutes", { minutes: total })
      : t("conversation.checker.leftHours", { hours: Math.floor(total / 60), minutes: total % 60 });
  };
  const detail = (checker: AgentChecker) =>
    [
      t("conversation.checker.everyShort", { count: checker.intervalMinutes }),
      sent(checker),
      ...(checker.status === "running" && checker.hours !== null ? [left(checker)] : []),
      ...(checker.status !== "ended" && checker.onDone ? [t("conversation.checker.stopsOnDone")] : []),
    ].join(" · ");

  return (
    <aside id="checker-panel" class="browser-panel checker-pane" aria-label={t("conversation.sidePanel.pane.checker")}>
      {props.resizer}
      <header class="file-preview-header side-panel-pane-header">
        <h2 class="side-panel-pane-title">{t("conversation.sidePanel.pane.checker")}</h2>
        <Button
          type="button"
          variant="ghost"
          class="browser-toolbar-button side-panel-pane-close"
          aria-label={t("conversation.sidePanel.closePanel")}
          onClick={() => props.onClosePanel()}
        >
          <X class="browser-toolbar-icon" />
        </Button>
      </header>
      <div class="checker-scroll">
        <Show
          when={props.unsupported === null}
          fallback={
            <p class="checker-note" role="status">
              {props.unsupported}
            </p>
          }
        >
          <p class="checker-note">{t("conversation.checker.intro", { name: props.agentName })}</p>
          <form class="checker-form" onSubmit={start}>
            <Field label={t("conversation.checker.message")}>
              <Textarea
                rows={3}
                maxlength={AGENT_CHECKER_LIMITS.message}
                value={message()}
                onValueChange={(value) =>
                  setForm((state) => {
                    state.message = value;
                  })
                }
              />
            </Field>
            <fieldset>
              <legend>{t("conversation.checker.every")}</legend>
              <div class="checker-row">
                <For each={QUICK_MINUTES}>
                  {(value) => (
                    <Button
                      type="button"
                      size="sm"
                      variant={minutes() === value ? "default" : "secondary"}
                      aria-pressed={minutes() === value ? "true" : "false"}
                      onClick={() =>
                        setForm((state) => {
                          state.minutes = String(value);
                        })
                      }
                    >
                      {t("conversation.checker.quickMinutes", { count: value })}
                    </Button>
                  )}
                </For>
                <Input
                  class="checker-number"
                  type="number"
                  min={AGENT_CHECKER_LIMITS.minIntervalMinutes}
                  max={AGENT_CHECKER_LIMITS.maxIntervalMinutes}
                  aria-label={t("conversation.checker.minutes")}
                  invalid={minutes() === null}
                  value={form.minutes}
                  onValueChange={(value) =>
                    setForm((state) => {
                      state.minutes = value;
                    })
                  }
                />
              </div>
            </fieldset>
            <fieldset>
              <legend>{t("conversation.checker.stop")}</legend>
              <div class="checker-row">
                <NativeSelect
                  aria-label={t("conversation.checker.stop")}
                  value={form.mode}
                  onChange={(event) => {
                    const mode = STOP_MODES.find((one) => one === event.currentTarget.value);
                    if (!mode) return;
                    setForm((state) => {
                      state.mode = mode;
                    });
                  }}
                >
                  <option value="hours">{t("conversation.checker.stopHours")}</option>
                  <option value="count">{t("conversation.checker.stopCount")}</option>
                  <option value="done">{t("conversation.checker.stopDone")}</option>
                </NativeSelect>
                <Show when={form.mode === "hours"}>
                  <Input
                    class="checker-number"
                    type="number"
                    min={1}
                    max={AGENT_CHECKER_LIMITS.maxHours}
                    aria-label={t("conversation.checker.hours")}
                    invalid={hours() === null}
                    value={form.hours}
                    onValueChange={(value) =>
                      setForm((state) => {
                        state.hours = value;
                      })
                    }
                  />
                </Show>
                <Show when={form.mode === "count"}>
                  <Input
                    class="checker-number"
                    type="number"
                    min={1}
                    max={AGENT_CHECKER_LIMITS.maxMessages}
                    aria-label={t("conversation.checker.count")}
                    invalid={count() === null}
                    value={form.count}
                    onValueChange={(value) =>
                      setForm((state) => {
                        state.count = value;
                      })
                    }
                  />
                </Show>
              </div>
              <Show when={form.mode !== "done"}>
                <label class="checker-done" for={doneId}>
                  <Checkbox
                    id={doneId}
                    checked={form.onDone}
                    onChange={(event) => {
                      const checked = event.currentTarget.checked;
                      setForm((state) => {
                        state.onDone = checked;
                      });
                    }}
                  />
                  <span>{t("conversation.checker.onDone", { name: props.agentName })}</span>
                </label>
              </Show>
              <p class="checker-note">{limitNote()}</p>
            </fieldset>
            <p class="checker-note">{t("conversation.checker.busyNote")}</p>
            <Show when={full()}>
              <p class="checker-note">{t("conversation.checker.full")}</p>
            </Show>
            <Button type="submit" disabled={draft() === null}>
              {t("conversation.checker.start")}
            </Button>
          </form>
          <Show when={props.error}>
            {(error) => (
              <p class="checker-note" role="alert">
                {error()}
              </p>
            )}
          </Show>
          <Show when={props.checkers.length > 0}>
            <h3 class="checker-list-title">{t("conversation.checker.list")}</h3>
            <ul class="checker-list">
              <For each={props.checkers} keyed={(checker) => checker.id}>
                {(checker) => (
                  <li class="checker-item" data-status={checker().status}>
                    <p class="checker-item-state">{state(checker())}</p>
                    <p class="checker-item-message">{checker().message}</p>
                    <p class="checker-item-detail">{detail(checker())}</p>
                    <div class="checker-row">
                      <Show when={checker().status === "running"}>
                        <Button size="sm" variant="secondary" onClick={() => props.onControl(checker().id, "pause")}>
                          {t("conversation.checker.pause")}
                        </Button>
                      </Show>
                      <Show when={checker().status === "paused"}>
                        <Button size="sm" variant="secondary" onClick={() => props.onControl(checker().id, "resume")}>
                          {t("conversation.checker.resume")}
                        </Button>
                      </Show>
                      <Show
                        when={checker().status !== "ended"}
                        fallback={
                          <Button size="sm" variant="ghost" onClick={() => props.onControl(checker().id, "remove")}>
                            {t("conversation.checker.remove")}
                          </Button>
                        }
                      >
                        <Button size="sm" variant="destructive" onClick={() => props.onControl(checker().id, "stop")}>
                          {t("conversation.checker.stopNow")}
                        </Button>
                      </Show>
                    </div>
                  </li>
                )}
              </For>
            </ul>
          </Show>
        </Show>
      </div>
    </aside>
  );
}
