import { AGENT_DOCK_LIMITS, type AgentDockMessage, type AgentDockSeatRef } from "@codebot/contracts/ipc";
import type { AgentMessage } from "@codebot/ui/data";
import { isDockMessage } from "@codebot/ui/features/agent-dock/AgentDockChat";
import { toAgentMessages } from "../../app-message-projection";
import {
  channelConversationRows,
  channelMessageHasContent,
  channelWorkingTurns,
} from "../channels/channel-conversation-rows";
import { dockMessage, withStepAnswers } from "./agent-dock-messages";
import type { AgentDockPort } from "./agent-dock-port";

export interface AgentDockHistory {
  messages: AgentDockMessage[];
  working: boolean;
}

export interface AgentDockHistoryRequest {
  serverId: string;
  seat: AgentDockSeatRef;
  taskId: string | undefined;
  ownSenderIds: ReadonlySet<string>;
  localize: (text: string) => string;
}

export async function readAgentDockHistory(
  port: Pick<AgentDockPort, "agent">,
  request: AgentDockHistoryRequest,
): Promise<AgentDockHistory> {
  const { serverId, seat, taskId, ownSenderIds } = request;
  const shown = (rows: readonly AgentMessage[], turns: readonly string[]): AgentDockMessage[] =>
    withStepAnswers(rows, new Set(turns), () => undefined)
      .map((row) => {
        if (row.author !== "you" || !row.senderMember || !ownSenderIds.has(row.senderMember.id)) return row;
        const { senderMember: _own, ...own } = row;
        return own;
      })
      .filter(isDockMessage)
      .slice(-AGENT_DOCK_LIMITS.messages)
      .map(dockMessage);

  if (seat.kind === "channel") {
    const page = await port.agent.readChannel({ channelId: seat.id }, serverId);
    const rows = channelConversationRows(page.messages.filter(channelMessageHasContent), page.tasks, request.localize);
    return {
      messages: shown(rows, channelWorkingTurns(page, new Set())),
      working: page.tasks.some((task) => task.state === "running"),
    };
  }
  const conversation = taskId
    ? await port.agent.readTask({ agentId: seat.id, taskId }, serverId)
    : await port.agent.readConversationPage({ agentId: seat.id, limit: AGENT_DOCK_LIMITS.messages }, serverId);
  const running = conversation.activeTurnId;
  return {
    messages: shown(toAgentMessages(conversation.messages, seat.id), running ? [running] : []),
    working: running !== null,
  };
}
