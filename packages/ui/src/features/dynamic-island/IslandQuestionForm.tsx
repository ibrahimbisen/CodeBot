import type { DynamicIslandQuestionItem } from "@codebot/contracts/ipc";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createMemo, createStore, For, Show } from "solid-js";
import { Badge } from "../../badge";
import { Button } from "../../button";
import { GrowingTextarea, isPlainEnter, questionOptionLabel } from "../../components/GrowingTextarea";
import { Check } from "../../icons";
import { Spinner } from "../../surface";

export interface IslandQuestionFormProps {
  questions: DynamicIslandQuestionItem[];
  inlineReply: boolean;
  onAnswer: (answers: Record<string, string[]>) => boolean | Promise<boolean> | undefined;
  replyField: (props: { label: string; onSend: (text: string) => boolean | Promise<boolean> }) => JSX.Element;
}

interface QuestionFormState {
  picks: Record<string, string[]>;
  drafts: Record<string, string>;
  sending: boolean;
}

export function islandQuestionsAnswerable(questions: DynamicIslandQuestionItem[], inlineReply: boolean): boolean {
  return (
    questions.length > 0 &&
    questions.every((question) => !question.isSecret && (Boolean(question.options?.length) || inlineReply))
  );
}

export function IslandQuestionForm(props: IslandQuestionFormProps): JSX.Element {
  const { t } = useText();
  const [state, setState] = createStore<QuestionFormState>({ picks: {}, drafts: {}, sending: false });
  const answerable = createMemo(() => islandQuestionsAnswerable(props.questions, props.inlineReply));
  const quick = () => props.questions.length === 1 && props.questions[0]?.multiSelect !== true;

  function answerOf(question: DynamicIslandQuestionItem): string[] {
    const typed = state.drafts[question.id]?.trim() ?? "";
    const picked = state.picks[question.id] ?? [];
    if (!question.multiSelect) return typed ? [typed] : picked.slice(0, 1);
    const labels = (question.options ?? []).map((option) => option.label).filter((label) => picked.includes(label));
    return typed ? [...labels, typed] : labels;
  }

  const ready = () => answerable() && props.questions.every((question) => answerOf(question).length > 0);

  async function send(answers: Record<string, string[]>): Promise<boolean> {
    if (state.sending || !answerable()) return false;
    setState((draft) => {
      draft.sending = true;
    });
    try {
      return (await props.onAnswer(answers)) !== false;
    } catch {
      return false;
    } finally {
      setState((draft) => {
        draft.sending = false;
      });
    }
  }

  function submit(): void {
    if (!ready()) return;
    void send(Object.fromEntries(props.questions.map((question) => [question.id, answerOf(question)])));
  }

  function choose(question: DynamicIslandQuestionItem, label: string): void {
    if (!answerable() || state.sending) return;
    if (quick()) {
      setState((draft) => {
        draft.picks[question.id] = [label];
      });
      void send({ [question.id]: [label] });
      return;
    }
    setState((draft) => {
      const picked = draft.picks[question.id] ?? [];
      if (question.multiSelect) {
        const at = picked.indexOf(label);
        draft.picks[question.id] = at === -1 ? [...picked, label] : picked.filter((entry) => entry !== label);
        return;
      }
      draft.picks[question.id] = picked[0] === label ? [] : [label];
      draft.drafts[question.id] = "";
    });
  }

  function type(question: DynamicIslandQuestionItem, value: string): void {
    setState((draft) => {
      draft.drafts[question.id] = value;
      if (!question.multiSelect && value.trim()) draft.picks[question.id] = [];
    });
  }

  function isPicked(question: DynamicIslandQuestionItem, label: string): boolean {
    if (!question.multiSelect && state.drafts[question.id]?.trim()) return false;
    return state.picks[question.id]?.includes(label) ?? false;
  }

  const showHeader = (question: DynamicIslandQuestionItem) =>
    question.header.trim() !== "" &&
    question.header !== t("island.question.defaultHeader") &&
    question.header !== question.question;

  const fieldLabel = (question: DynamicIslandQuestionItem) =>
    t(question.options?.length ? "island.reply.answerPlaceholderWithOptions" : "island.reply.answerPlaceholder");

  return (
    <div class="island-question-form" data-island-motion-content>
      <For each={props.questions}>
        {(question) => (
          <section class="island-question" aria-label={question.question}>
            <Show when={showHeader(question)}>
              <Badge variant="secondary" class="island-question-header">
                {question.header}
              </Badge>
            </Show>
            <p class="island-question-text">{question.question}</p>
            <Show when={question.detail}>{(detail) => <p class="island-question-detail">{detail()}</p>}</Show>
            <Show when={question.multiSelect && answerable()}>
              <p class="island-question-detail">{t("prompt.question.chooseAll")}</p>
            </Show>
            <Show when={answerable() && question.options?.length}>
              <ul
                class="island-question-options"
                aria-label={t("island.question.suggestedAnswers")}
                data-mode={quick() ? "quick" : question.multiSelect ? "multiple" : "single"}
              >
                <For each={question.options ?? []}>
                  {(option) => {
                    const label = () => questionOptionLabel(option.label);
                    const picked = () => isPicked(question, option.label);
                    return (
                      <li>
                        <Button
                          variant="ghost"
                          class="island-question-option"
                          data-selected={picked() ? "" : undefined}
                          aria-pressed={quick() ? undefined : picked() ? "true" : "false"}
                          aria-label={t("island.question.option", {
                            label: option.label,
                            description: option.description,
                          })}
                          disabled={state.sending}
                          onClick={() => choose(question, option.label)}
                        >
                          <Show when={!quick()}>
                            <span class="island-question-option-mark" aria-hidden="true">
                              <Show when={picked()}>
                                <Check />
                              </Show>
                            </span>
                          </Show>
                          <span class="island-question-option-copy">
                            <span class="island-question-option-label">
                              <strong>{label().text}</strong>
                              <Show when={label().recommended}>
                                <Badge variant="success-light" class="island-question-recommended">
                                  {t("prompt.question.recommended")}
                                </Badge>
                              </Show>
                            </span>
                            <Show when={option.description && option.description !== option.label}>
                              <small>{option.description}</small>
                            </Show>
                          </span>
                          <Show when={quick() && picked() && state.sending}>
                            <Spinner size="sm" />
                          </Show>
                        </Button>
                      </li>
                    );
                  }}
                </For>
              </ul>
            </Show>
            <Show when={answerable() && props.inlineReply}>
              <Show
                when={!quick()}
                fallback={props.replyField({
                  label: fieldLabel(question),
                  onSend: (text) => send({ [question.id]: [text] }),
                })}
              >
                <div class="dynamic-island-reply island-question-own-answer">
                  <GrowingTextarea
                    size="sm"
                    class="dynamic-island-reply-input"
                    value={state.drafts[question.id] ?? ""}
                    onValueChange={(value) => type(question, value)}
                    onKeyDown={(event) => {
                      if (!isPlainEnter(event)) return;
                      event.preventDefault();
                      submit();
                    }}
                    placeholder={fieldLabel(question)}
                    aria-label={fieldLabel(question)}
                    readonly={state.sending}
                    autocomplete="off"
                  />
                </div>
              </Show>
            </Show>
          </section>
        )}
      </For>
      <Show when={answerable() && !quick()}>
        <Button size="sm" class="island-question-submit" disabled={!ready()} loading={state.sending} onClick={submit}>
          {t("island.question.send")}
        </Button>
      </Show>
    </div>
  );
}
