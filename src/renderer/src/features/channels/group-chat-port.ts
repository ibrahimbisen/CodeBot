import type { ChannelTypingInput, CodeBotDesktopApi, SetChannelPeopleInput, TeamPerson } from "@codebot/contracts/ipc";

export type GroupChatEvent =
  | { type: "typing"; channelId: string; memberId: string; typing: boolean }
  | { type: "people-changed"; channelId: string };

export interface GroupChatApi {
  listPeople: () => Promise<TeamPerson[]>;
  setPeople: (input: SetChannelPeopleInput) => Promise<{ channelId: string; revision: number }>;
  setTyping: (input: ChannelTypingInput) => Promise<void>;
  subscribe: (listener: (event: GroupChatEvent) => void) => () => void;
}

interface GroupChatDesktopApi {
  listTeamPeople: GroupChatApi["listPeople"];
  setChannelPeople: GroupChatApi["setPeople"];
  setChannelTyping: GroupChatApi["setTyping"];
  onGroupChatEvent: GroupChatApi["subscribe"];
}

function hasGroupChat(agent: CodeBotDesktopApi["agent"]): agent is CodeBotDesktopApi["agent"] & GroupChatDesktopApi {
  return (
    "listTeamPeople" in agent &&
    typeof agent.listTeamPeople === "function" &&
    "setChannelPeople" in agent &&
    typeof agent.setChannelPeople === "function" &&
    "setChannelTyping" in agent &&
    typeof agent.setChannelTyping === "function" &&
    "onGroupChatEvent" in agent &&
    typeof agent.onGroupChatEvent === "function"
  );
}

export function desktopGroupChat(api: CodeBotDesktopApi): GroupChatApi | undefined {
  const agent = api.agent;
  if (!hasGroupChat(agent)) return undefined;
  return {
    listPeople: () => agent.listTeamPeople(),
    setPeople: (input) => agent.setChannelPeople(input),
    setTyping: (input) => agent.setChannelTyping(input),
    subscribe: (listener) => agent.onGroupChatEvent(listener),
  };
}
