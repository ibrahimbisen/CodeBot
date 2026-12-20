import { AGENT_NOTIFICATION_LEVELS_CAPABILITY } from "@codebot/contracts/team-protocol/agent-notification-levels-v1";
import type { ParentProps } from "solid-js";
import { useAgentActions } from "../agents/agent-actions";
import { useAgents } from "../agents/agents-context";
import { useServers } from "../servers/servers-context";
import { ChatMuteProvider } from "./chat-mute-context";

/** Gives the settings page of a chat the mute of this app (desktop). */
export function DesktopChatMute(props: ParentProps) {
  const { mutedAgentIds } = useAgents();
  const { setAgentMuted } = useAgentActions();
  const { activeServerSupportsCapability } = useServers();
  return (
    <ChatMuteProvider
      value={{
        supported: () => activeServerSupportsCapability(AGENT_NOTIFICATION_LEVELS_CAPABILITY),
        muted: (chatId) => mutedAgentIds().has(chatId),
        setMuted: (chatId, muted, until) => void setAgentMuted(chatId, muted, until),
      }}
    >
      {props.children}
    </ChatMuteProvider>
  );
}
