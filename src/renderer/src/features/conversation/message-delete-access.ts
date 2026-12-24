import type { AgentAccessLevel, AgentAccessLevels, AgentAccessSnapshot, ServerSummary } from "@codebot/contracts/ipc";
import { AGENT_ACCESS_CAPABILITY } from "@codebot/contracts/team-protocol/agent-access-v1";
import type { AgentMessage } from "@codebot/ui/data";
import { createEffect, createSignal, onCleanup } from "solid-js";
import { serverRoleCanAdminister, serverSupportsCapability } from "../servers/server-capabilities";
import { conversationPort } from "./conversation-port";
import { memberAgentLevel, publishMemberLevels } from "./project-scope";
import { PENDING_SEND_ID_PREFIX } from "./stores/pending-send-store";

export function readerCanDeleteMessage(
  message: AgentMessage,
  access: { deleteAny: boolean; isOwnSender: (senderId: string) => boolean },
): boolean {
  if (message.streaming || message.id.startsWith(PENDING_SEND_ID_PREFIX) || message.id.startsWith("ui-")) return false;
  if (access.deleteAny) return true;
  const sender = message.author === "you" ? message.senderMember : undefined;
  return sender !== undefined && access.isOwnSender(sender.id);
}

export interface AgentLevelsSource {
  levelsServerId: () => string | null;
  readLevels: (serverId: string) => Promise<AgentAccessSnapshot>;
  onLevelsChanged: (serverId: string, listener: () => void) => () => void;
}

export function createAgentLevels(source: AgentLevelsSource) {
  const [levels, setLevels] = createSignal<{ serverId: string; mine: AgentAccessLevels } | null>(null);
  createEffect(
    () => source.levelsServerId(),
    (serverId) => {
      setLevels(null);
      if (serverId === null) return;
      let active = true;
      const read = () => {
        source.readLevels(serverId).then(
          (access) => {
            if (active) setLevels({ serverId, mine: access.mine });
          },
          () => undefined,
        );
      };
      read();
      const stop = source.onLevelsChanged(serverId, read);
      return () => {
        active = false;
        stop();
      };
    },
  );
  return (agentId: string): AgentAccessLevel | undefined => {
    const known = levels();
    return known !== null && known.serverId === source.levelsServerId() ? known.mine[agentId] : undefined;
  };
}

export function createMemberLevels(source: AgentLevelsSource): void {
  onCleanup(publishMemberLevels(createAgentLevels(source)));
}

export const desktopAgentLevels: Pick<AgentLevelsSource, "readLevels" | "onLevelsChanged"> = {
  readLevels: (serverId) => conversationPort().hostAdmin.getAgentAccess(serverId),
  onLevelsChanged: (serverId, listener) =>
    conversationPort().agent.onScopedEvent((scoped) => {
      if (scoped.serverId === serverId && scoped.event.type === "agent-access-changed") listener();
    }),
};

export function desktopMemberLevels(server: () => ServerSummary | undefined): AgentLevelsSource {
  return {
    levelsServerId: () => {
      const current = server();
      return current?.kind === "remote" &&
        !serverRoleCanAdminister(current) &&
        serverSupportsCapability(current, AGENT_ACCESS_CAPABILITY)
        ? current.id
        : null;
    },
    ...desktopAgentLevels,
  };
}

export function deletesAnyMessageOf(server: ServerSummary | undefined, agentId: string | undefined): boolean {
  return server?.kind !== "remote" || serverRoleCanAdminister(server) || memberAgentLevel(agentId) === "manage";
}
