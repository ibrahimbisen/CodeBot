import { leadingAddress } from "@codebot/contracts/chat-tag-references";
import { findModelOption } from "@codebot/ui/components/provider-accounts";
import { agentsNeedConfirm, agentToConfirm, confirmMessageModels } from "../model-confirm/model-confirm-state";
import type { ConversationProps, ConversationTarget } from "./conversation-types";

function receivers(props: ConversationProps, target: ConversationTarget, text: string) {
  if (!props.channel) return [props.agent, ...props.agents].filter((agent) => agent?.id === target.agentId).slice(0, 1);
  if (props.channel.group?.active() && !props.channel.group.callsAgents(text)) return [];
  const mention = leadingAddress(text).mentions[0]?.id;
  const members = props.channel.memberAgentIds();
  return props.agents.filter((agent) => (mention ? agent.id === mention : members.has(agent.id)));
}

export function chatModelConfirm(
  props: ConversationProps,
  target: ConversationTarget | undefined,
  text: string,
): (() => Promise<boolean>) | undefined {
  if (!target) return undefined;
  const agents = receivers(props, target, text).flatMap((agent) =>
    agent
      ? [
          agentToConfirm(
            agent,
            ({ provider, model }) =>
              findModelOption(
                props.memberModelOptions ?? props.modelOptions,
                props.agentStatus.providers,
                provider,
                model,
              )?.name,
          ),
        ]
      : [],
  );
  if (agentsNeedConfirm(target.serverId, agents).length === 0) return undefined;
  return () => confirmMessageModels(target.serverId, agents);
}
