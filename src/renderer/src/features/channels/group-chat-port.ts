import type {
  ChannelGuests,
  ChannelGuestsInput,
  ChannelTypingInput,
  CodeBotDesktopApi,
  SetChannelPeopleInput,
  TeamPerson,
} from "@codebot/contracts/ipc";

export type GroupChatEvent =
  | { type: "typing"; channelId: string; memberId: string; typing: boolean }
  | { type: "people-changed"; channelId: string };

export interface GroupChatApi {
  listPeople: () => Promise<TeamPerson[]>;
  setPeople: (input: SetChannelPeopleInput) => Promise<{ channelId: string; revision: number }>;
  setTyping: (input: ChannelTypingInput) => Promise<void>;
  guests: (input: ChannelGuestsInput) => Promise<ChannelGuests>;
  subscribe: (listener: (event: GroupChatEvent) => void) => () => void;
}

export function desktopGroupChat(api: CodeBotDesktopApi, serverId: () => string): GroupChatApi {
  return {
    listPeople: () => api.servers.listPeople(serverId()),
    setPeople: (input) => api.agent.setChannelPeople(input),
    setTyping: (input) => api.agent.channelTyping(input),
    guests: (input) => api.agent.channelGuests(input, serverId()),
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
