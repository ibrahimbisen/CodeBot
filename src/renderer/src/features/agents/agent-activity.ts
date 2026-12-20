import { CONVERSATION_SUBAGENTS_ITEM_TYPE } from "@codebot/contracts/ipc";
import { computeAgentAvatarMoods } from "@codebot/ui/features/agents/agent-avatar-mood";
import { computeSidebarAgentStates } from "@codebot/ui/features/sidebar/sidebar-agent-states";
import type { SidebarAgentState } from "@codebot/ui/features/sidebar/sidebar-types";
import { createMemo } from "solid-js";
import { useTurns } from "../../turns";
import { useAgentTasks } from "../agent-tasks/agent-tasks-context";
import { useConversation } from "../conversation/conversation-context";
import { attentionByAgent, keepEqualRecord } from "./agent-runtime-snapshot";
import { agentThreadAttention } from "./agent-thread-attention";
import { useAgents } from "./agents-context";
import { runningProcessCounts } from "./background-activity";
import {
  conversationSubagentCount,
  type RunningSubagentsInput,
  runningSubagentCounts,
  type SubagentConversation,
  type SubagentList,
} from "./running-subagents";

export function createAgentActivity() {
  const { agentList, mutedAgentIds } = useAgents();
  const {
    activeTurns,
    subagentTurns,
    backgroundProcesses,
    queues,
    failedTurns,
    usageLimits,
    pendingPrompts,
    pendingApprovals,
    approvals,
  } = useTurns();
  const { unreadReplies, recentReplies } = useConversation();
  const agentTasks = useAgentTasks();
  const subagentInput = useSubagentInput();

  const workingTurns = createMemo((previous?: Record<string, string | null>) => {
    const turns = { ...activeTurns() };
    const subagents = subagentTurns();
    for (const agent of agentList()) {
      const running = agentTasks.snapshot(agent.id)?.tasks.find((task) => task.state === "running");
      if (running && !turns[agent.id]) turns[agent.id] = running.activeTurnId ?? running.id;
      const subagentTurn = subagents?.[agent.id];
      if (subagentTurn && !turns[agent.id]) turns[agent.id] = subagentTurn;
    }
    return keepPrevious(previous, turns);
  });

  const agentStates = createMemo((previous?: Record<string, SidebarAgentState>) =>
    keepPrevious(
      previous,
      computeSidebarAgentStates({
        agentIds: agentList().map((agent) => agent.id),
        activeTurns: workingTurns(),
        queues: queues(),
        unreadReplies: unreadReplies(),
        unreadThreadReplies: agentTasks.unreadTotals(),
        recentReplies: recentReplies(),
        ...agentThreadAttention({ agents: agentList(), pendingPrompts: pendingPrompts(), approvals: approvals() }),
        failedTurns: failedTurns(),
        usageLimits: usageLimits(),
        mutedAgentIds: mutedAgentIds(),
      }),
    ),
  );

  const agentMoods = createMemo((previous?: ReturnType<typeof computeAgentAvatarMoods>) =>
    keepPrevious(
      previous,
      computeAgentAvatarMoods({
        agentIds: agentList().map((agent) => agent.id),
        activeTurns: workingTurns(),
        queues: queues(),
        failedTurns: failedTurns(),
        pendingPrompts: attentionByAgent(pendingPrompts(), agentList()),
        pendingApprovals: pendingApprovals(),
        recentReplies: recentReplies(),
      }),
    ),
  );

  const agentSubagents = createMemo((previous?: Record<string, number>) =>
    keepPrevious(
      previous,
      runningSubagentCounts(
        subagentInput(),
        agentList().map((agent) => agent.id),
      ),
    ),
  );

  const agentProcesses = createMemo((previous?: Record<string, number>) =>
    keepPrevious(previous, runningProcessCounts(backgroundProcesses())),
  );

  return { workingTurns, agentStates, agentMoods, agentSubagents, agentProcesses };
}

function useSubagentInput(): () => RunningSubagentsInput {
  const { activeTurns, subagentTurns, subagentCounts, subagentThreadCounts, backgroundWork } = useTurns();
  const agentTasks = useAgentTasks();
  const lists = useSubagentLists();
  return () => ({
    subagentTurns: subagentTurns(),
    reported: subagentCounts(),
    reportedThreads: subagentThreadCounts(),
    activeTurns: activeTurns(),
    backgroundWork: backgroundWork(),
    lists,
    tasks: (agentId) => agentTasks.snapshot(agentId)?.tasks,
  });
}

export function useRunningSubagents() {
  const input = useSubagentInput();
  return {
    total: (agentId: string): number | undefined => runningSubagentCounts(input(), [agentId])[agentId],
    of: (agentId: string, conversation: SubagentConversation): number | undefined =>
      conversationSubagentCount(input(), agentId, conversation),
  };
}

export function useSubagentLists(): (agentId: string, taskId?: string | null) => Iterable<SubagentList> {
  const { conversations } = useConversation();
  const agentTasks = useAgentTasks();
  return function* subagentLists(agentId, taskId) {
    if (!taskId)
      for (const message of conversations[agentId]?.messages ?? []) {
        if (message.kind === "subagents") yield message.subagents;
      }
    if (taskId === null) return;
    for (const task of agentTasks.snapshot(agentId)?.tasks ?? []) {
      if (taskId !== undefined && task.id !== taskId) continue;
      for (const message of agentTasks.conversation(task.id)?.messages ?? []) {
        if (message.itemType === CONVERSATION_SUBAGENTS_ITEM_TYPE) yield message.subagents;
      }
    }
  };
}

function keepPrevious<Value>(
  previous: Record<string, Value> | undefined,
  next: Record<string, Value>,
): Record<string, Value> {
  return previous ? keepEqualRecord(previous, next) : next;
}
