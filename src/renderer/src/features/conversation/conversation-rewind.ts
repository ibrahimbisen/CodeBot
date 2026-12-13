import { checkpointBeforeMessage, type ExplorerCheckpoint } from "@codebot/contracts/ipc";
import type { AgentMessage } from "@codebot/ui/data";
import type { ExplorerPort } from "../explorer/explorer-port";
import { PENDING_SEND_ID_PREFIX } from "./stores/pending-send-store";

export interface ConversationRewindPlan {
  checkpoint: ExplorerCheckpoint | null;
}

export interface ConversationRewind {
  plan: (message: AgentMessage) => Promise<ConversationRewindPlan>;
  run: (message: AgentMessage, plan: ConversationRewindPlan) => Promise<void>;
}

export interface ConversationRewindOptions {
  agentId: () => string | undefined;
  serverId: () => string;
  messages: () => readonly AgentMessage[];
  port: () => ExplorerPort;
  deleteMessage: (agentId: string, messageId: string) => Promise<void>;
}

export function canRewindToMessage(message: AgentMessage): boolean {
  return message.author === "you" && !message.streaming && !message.id.startsWith(PENDING_SEND_ID_PREFIX);
}

export function createConversationRewind(options: ConversationRewindOptions): ConversationRewind {
  return {
    async plan(message) {
      const agentId = options.agentId();
      if (!agentId) return { checkpoint: null };
      const list = await options.port().listCheckpoints({ agentId }, options.serverId());
      return { checkpoint: list.state === "ready" ? checkpointBeforeMessage(list.checkpoints, message) : null };
    },
    async run(message, plan) {
      const agentId = options.agentId();
      if (!agentId) return;
      const messages = options.messages();
      const start = messages.findIndex((candidate) => candidate.id === message.id);
      if (start === -1) return;
      if (plan.checkpoint)
        await options.port().restoreCheckpoint({ scope: { agentId }, id: plan.checkpoint.id }, options.serverId());
      const removed = messages
        .slice(start)
        .filter((candidate) => !candidate.id.startsWith(PENDING_SEND_ID_PREFIX))
        .reverse();
      for (const candidate of removed) await options.deleteMessage(agentId, candidate.id);
    },
  };
}
