import type { ChannelInvitations, ChannelInvitationsInput } from "@codebot/contracts/chat-invitations";
import type {
  AgentLook,
  ChannelGuests,
  ChannelGuestsInput,
  ChannelTypingInput,
  CodeBotDesktopApi,
  SetChannelPeopleInput,
  TeamPerson,
} from "@codebot/contracts/ipc";
import {
  VISITING_AGENT_PROVIDERS,
  type VisitingAgents,
  type VisitingAgentsInput,
} from "@codebot/contracts/visiting-agents";

export type GroupChatEvent =
  | { type: "typing"; channelId: string; memberId: string; typing: boolean }
  | { type: "people-changed"; channelId: string };

export interface OwnAgent {
  id: string;
  name: string;
  canVisit: boolean;
  look: AgentLook;
}

export async function ownAgentsForChats(api: CodeBotDesktopApi): Promise<OwnAgent[]> {
  const agents = await api.agent.listAgents("local");
  return agents.map((agent) => ({
    id: agent.id,
    name: agent.name,
    canVisit: VISITING_AGENT_PROVIDERS.some((provider) => provider === agent.provider),
    look: {
      avatarSeed: agent.avatarSeed,
      avatarHue: agent.avatarHue,
      ...(agent.avatarColor ? { avatarColor: agent.avatarColor } : {}),
      ...(agent.avatarUrl ? { avatarUrl: agent.avatarUrl } : {}),
    },
  }));
}

export interface GroupChatApi {
  listPeople: () => Promise<TeamPerson[]>;
  setPeople: (input: SetChannelPeopleInput) => Promise<{ channelId: string; revision: number }>;
  setTyping: (input: ChannelTypingInput) => Promise<void>;
  guests: (input: ChannelGuestsInput) => Promise<ChannelGuests>;
  invitations?: ((input: ChannelInvitationsInput) => Promise<ChannelInvitations>) | undefined;
  visiting?: ((input: VisitingAgentsInput) => Promise<VisitingAgents>) | undefined;
  ownAgents?: (() => Promise<OwnAgent[]>) | undefined;
  subscribe: (listener: (event: GroupChatEvent) => void) => () => void;
}

export function desktopGroupChat(api: CodeBotDesktopApi, serverId: () => string): GroupChatApi {
  return {
    listPeople: () => api.servers.listPeople(serverId()),
    setPeople: (input) => api.agent.setChannelPeople(input, serverId()),
    setTyping: (input) => api.agent.channelTyping(input, serverId()),
    guests: (input) => api.agent.channelGuests(input, serverId()),
    invitations: (input) => api.agent.channelInvitations(input, serverId()),
    visiting: (input) => api.agent.channelVisitingAgents(input, serverId()),
    ownAgents: () => ownAgentsForChats(api),
    subscribe: (listener) =>
      api.agent.onScopedEvent(({ serverId: source, event }) => {
        if (source !== serverId()) return;
        if (event.type === "channel-typing") {
          listener({ type: "typing", channelId: event.channelId, memberId: event.memberId, typing: event.typing });
        } else if (event.type === "channel-people-changed") {
          listener({ type: "people-changed", channelId: event.channelId });
        }
      }),
  };
}
