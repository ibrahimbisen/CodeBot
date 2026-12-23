import { NO_VISITING_AGENTS, type VisitingAgents, type VisitingAgentsInput } from "@codebot/contracts/visiting-agents";
import type { AgentProfile } from "@codebot/ui/data";
import { currentText } from "@codebot/ui/text";
import { createStore } from "solid-js";
import { lookProfile } from "./agent-look-profile";
import type { GroupChatApi, OwnAgent } from "./group-chat-port";

export type VisitingResult = { ok: true } | { ok: false; message: string };

export function createVisitingAgents(env: {
  api: () => GroupChatApi | undefined;
  current: () => boolean;
  scopeKey: () => string;
  ready: () => boolean;
  tooOld?: () => boolean;
}) {
  const [state, setState] = createStore<{ chats: Record<string, VisitingAgents>; own: OwnAgent[] }>({
    chats: {},
    own: [],
  });
  const send = () => (env.ready() ? env.api()?.visiting : undefined);
  const turns = new Map<string, number>();

  async function ownAgents(): Promise<OwnAgent[]> {
    const account = env.scopeKey();
    const own = await (env.api()?.ownAgents?.() ?? Promise.resolve([]));
    if (env.current() && account === env.scopeKey())
      setState((draft) => {
        draft.own = own;
      });
    return own;
  }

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
      if (answer.agents.some((agent) => agent.mine)) void ownAgents().catch(() => undefined);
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
    ownAgents,
    loaded: (channelId: string): boolean => state.chats[channelId] !== undefined,
    profile: (channelId: string, agentId: string, name?: string): AgentProfile => {
      const chat = state.chats[channelId];
      const agent = chat?.agents.find((entry) => entry.agentId === agentId);
      const mine = agent?.mine && state.own.find((entry) => entry.id === agent.mine?.localAgentId);
      const look = mine?.look ?? agent?.look ?? chat?.former?.find((entry) => entry.agentId === agentId)?.look;
      return lookProfile(agentId, name ?? agent?.name ?? "", look);
    },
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
