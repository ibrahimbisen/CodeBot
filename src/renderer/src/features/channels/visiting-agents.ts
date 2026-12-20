import { NO_VISITING_AGENTS, type VisitingAgents, type VisitingAgentsInput } from "@codebot/contracts/visiting-agents";
import { currentText } from "@codebot/ui/text";
import { createStore } from "solid-js";
import type { GroupChatApi } from "./group-chat-port";

export type VisitingResult = { ok: true } | { ok: false; message: string };

export function createVisitingAgents(env: {
  api: () => GroupChatApi | undefined;
  current: () => boolean;
  scopeKey: () => string;
  ready: () => boolean;
  tooOld?: () => boolean;
}) {
  const [state, setState] = createStore<{ chats: Record<string, VisitingAgents> }>({ chats: {} });
  const send = () => (env.ready() ? env.api()?.visiting : undefined);
  const turns = new Map<string, number>();

  async function act(input: VisitingAgentsInput): Promise<VisitingResult> {
    const call = send();
    const { channelId } = input;
    if (!call) return { ok: false, message: currentText().t("visiting-agents.failed") };
    const account = env.scopeKey();
    const turn = (turns.get(channelId) ?? 0) + 1;
    turns.set(channelId, turn);
    try {
      const answer = await call(input);
      if (env.current() && account === env.scopeKey() && turns.get(channelId) === turn)
        setState((draft) => {
          draft.chats[channelId] = answer;
        });
      return { ok: true };
    } catch (error) {
      const text = currentText();
      return { ok: false, message: text.errorDetails(error, text.t("visiting-agents.failed")).message };
    }
  }

  return {
    supported: () => send() !== undefined,
    tooOld: () => env.api()?.visiting !== undefined && env.tooOld?.() === true,
    of: (channelId: string): VisitingAgents => state.chats[channelId] ?? NO_VISITING_AGENTS,
    ownAgents: () => env.api()?.ownAgents?.() ?? Promise.resolve([]),
    load: async (channelId: string): Promise<void> => {
      if (send()) await act({ channelId, action: "list" });
    },
    act,
    changed: (channelId: string) => {
      if (state.chats[channelId] && send()) void act({ channelId, action: "list" });
    },
  };
}

export type VisitingAgentsStore = ReturnType<typeof createVisitingAgents>;
