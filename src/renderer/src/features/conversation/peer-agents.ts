import type { PeerAgent } from "@codebot/contracts/ipc";
import type { AgentMessage, AgentProfile, ComposerAgent } from "@codebot/ui/data";
import { currentText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal } from "solid-js";

type MentionAgent = AgentProfile & Pick<ComposerAgent, "peer">;

function peerProfile(self: AgentProfile, id: string, name: string, server: string): AgentProfile {
  return {
    ...self,
    id,
    name: currentText().t("chat.peer.agentOnServer", { agent: name, server }),
    title: "",
    description: "",
    avatarSeed: id,
    avatarHue: null,
    avatarColor: null,
    chatColor: undefined,
    avatarUrl: null,
    threadId: null,
    preview: "",
    time: "",
  };
}

export function peerMentionAgents(listed: readonly PeerAgent[], self: AgentProfile | undefined): MentionAgent[] {
  if (!self) return [];
  return listed.map((agent) => ({
    ...peerProfile(self, agent.id, agent.name, agent.server),
    title: agent.title,
    description: agent.description,
    peer: { name: agent.name, server: agent.server, online: agent.online },
  }));
}

export function withPeerAgents(
  agents: AgentProfile[],
  messages: readonly AgentMessage[],
  self: AgentProfile | undefined,
  listed: readonly PeerAgent[] = [],
): AgentProfile[] {
  if (!self) return agents;
  const peers = new Map<string, AgentProfile>();
  for (const agent of listed) peers.set(agent.id, peerProfile(self, agent.id, agent.name, agent.server));
  for (const message of messages) {
    for (const peer of message.exchange?.peers ?? []) {
      peers.set(peer.id, peerProfile(self, peer.id, peer.name, peer.server));
    }
  }
  return peers.size ? [...agents, ...peers.values()] : agents;
}

export function createPeerAgentList(chat: () => { serverId: string; agentId: string } | undefined) {
  const [listed, setListed] = createSignal<{ serverId: string; agents: PeerAgent[] }>({ serverId: "", agents: [] });
  const key = createMemo(() => {
    const current = chat();
    return current ? JSON.stringify([current.serverId, current.agentId]) : "";
  });
  let requests = 0;
  const load = (serverId: string) => {
    const request = ++requests;
    window.codebot.agent.listPeerAgents(serverId).then(
      ({ agents }) => {
        if (request === requests) setListed({ serverId, agents });
      },
      () => {
        if (request === requests) setListed({ serverId, agents: [] });
      },
    );
  };
  createEffect(key, () => {
    const current = chat();
    if (current) load(current.serverId);
  });
  return {
    agents: (): PeerAgent[] => (listed().serverId === chat()?.serverId ? listed().agents : []),
    refresh: () => {
      const current = chat();
      if (current) load(current.serverId);
    },
  };
}

export function isPeerAgentId(agentId: string): boolean {
  return agentId.includes("@");
}
