import type { AgentMessage, AgentProfile } from "@codebot/ui/data";
import { currentText } from "@codebot/ui/text";

export function withPeerAgents(
  agents: AgentProfile[],
  messages: readonly AgentMessage[],
  self: AgentProfile | undefined,
): AgentProfile[] {
  if (!self) return agents;
  const peers = new Map<string, AgentProfile>();
  for (const message of messages) {
    for (const peer of message.exchange?.peers ?? []) {
      peers.set(peer.id, {
        ...self,
        id: peer.id,
        name: currentText().t("chat.peer.agentOnServer", { agent: peer.name, server: peer.server }),
        title: "",
        description: "",
        avatarSeed: peer.id,
        avatarHue: null,
        avatarColor: null,
        chatColor: undefined,
        avatarUrl: null,
        threadId: null,
        preview: "",
        time: "",
      });
    }
  }
  return peers.size ? [...agents, ...peers.values()] : agents;
}

export function isPeerAgentId(agentId: string): boolean {
  return agentId.includes("@");
}
