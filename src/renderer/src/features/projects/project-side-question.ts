import { INPUT_LIMITS } from "@codebot/contracts/input-limits";
import type { ServerSummary } from "@codebot/contracts/ipc";
import {
  SIDE_QUESTION_CAPABILITY,
  SIDE_QUESTION_THREADS_CAPABILITY,
} from "@codebot/contracts/team-protocol/side-question-v1";
import type { SideQuestionExchange } from "@codebot/ui/features/conversation/SideQuestionPanel";
import { useText } from "@codebot/ui/text";
import { createSignal } from "solid-js";
import { conversationPort } from "../conversation/conversation-port";
import { serverSupportsCapability } from "../servers/server-capabilities";

interface ProjectSideQuestionState {
  taskId: string | null;
  open: boolean;
  draft: string;
  exchanges: SideQuestionExchange[];
  error: string | null;
  focusRequest: number;
}

const EMPTY: ProjectSideQuestionState = {
  taskId: null,
  open: false,
  draft: "",
  exchanges: [],
  error: null,
  focusRequest: 0,
};

/** The BTW side question of one project chat: `/btw <question>` asks about the chat, and the answer stays out of it. */
export function createProjectSideQuestion(input: {
  agentId: () => string;
  taskId: () => string | undefined;
  server: () => ServerSummary | undefined;
}) {
  const { t, errorMessage } = useText();
  const [state, setState] = createSignal<ProjectSideQuestionState>(EMPTY);
  const available = () => {
    const server = input.server();
    return (
      input.taskId() !== undefined &&
      serverSupportsCapability(server, SIDE_QUESTION_CAPABILITY) &&
      serverSupportsCapability(server, SIDE_QUESTION_THREADS_CAPABILITY)
    );
  };
  const current = (): ProjectSideQuestionState => {
    const value = state();
    return value.taskId === (input.taskId() ?? null) ? value : EMPTY;
  };
  const update = (change: (value: ProjectSideQuestionState) => ProjectSideQuestionState) => {
    const taskId = input.taskId() ?? null;
    setState((value) => change(value.taskId === taskId ? value : { ...EMPTY, taskId }));
  };
  const asking = () => current().exchanges.at(-1)?.answer === null;

  function ask(question: string) {
    const taskId = input.taskId();
    const agentId = input.agentId();
    if (!taskId || !agentId || asking()) return;
    const earlier = current()
      .exchanges.slice(-INPUT_LIMITS.sideQuestionTurns)
      .flatMap((exchange) =>
        exchange.answer === null
          ? []
          : [
              {
                question: exchange.question.slice(0, INPUT_LIMITS.sideQuestionEarlierText),
                answer: exchange.answer.slice(0, INPUT_LIMITS.sideQuestionEarlierText),
              },
            ],
      );
    const id = crypto.randomUUID();
    update((value) => ({
      ...value,
      open: true,
      draft: "",
      error: null,
      focusRequest: value.focusRequest + 1,
      exchanges: [
        ...value.exchanges,
        { id, question, askedAt: new Date().toISOString(), answer: null, answeredAt: null },
      ],
    }));
    const settle = (change: (value: ProjectSideQuestionState) => ProjectSideQuestionState) =>
      setState((value) => (value.taskId === taskId ? change(value) : value));
    conversationPort()
      .agent.askSideQuestion({ agentId, taskId, question, earlier }, input.server()?.id)
      .then(
        (answer) =>
          settle((value) => ({
            ...value,
            exchanges: value.exchanges.map((exchange) =>
              exchange.id === id ? { ...exchange, answer, answeredAt: new Date().toISOString() } : exchange,
            ),
          })),
        (error: unknown) =>
          settle((value) => ({
            ...value,
            exchanges: value.exchanges.filter((exchange) => exchange.id !== id),
            error: errorMessage(error, t("conversation.sideQuestion.error")),
            draft: value.draft.trim() ? `${question}\n${value.draft.trim()}` : question,
            focusRequest: value.focusRequest + 1,
          })),
      );
  }

  /** `/btw <question>`: asks now; `/btw` alone opens the panel. */
  function command(text: string) {
    const question = text.trim();
    if (!question || current().draft.trim() || asking()) {
      update((value) => ({
        ...value,
        open: true,
        draft: question ? (value.draft.trim() ? `${value.draft.trim()}\n${question}` : question) : value.draft,
        focusRequest: value.focusRequest + 1,
      }));
      return;
    }
    ask(question);
  }

  return {
    available,
    state: current,
    ask,
    command,
    setDraft: (draft: string) => update((value) => ({ ...value, draft })),
    close: () => update((value) => ({ ...value, open: false })),
  };
}
