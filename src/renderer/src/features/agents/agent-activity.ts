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
import { runningSubagentCounts, type SubagentList } from "./running-subagents";

export function createAgentActivity() {
  const { agentList } = useAgents();
  const {
    activeTurns,
    subagentTurns,
    subagentCounts,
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
  const subagentLists = useSubagentLists();

  const workingTurns = createMemo((previous?: Record<string, string | null>) => {
    const turns = { ...activeTurns() };
    const subagents = subagentTurns();
    for (const agent of agentList()) {
      const running = agentTasks.snapshot(agent.id)?.tasks.find((task) => task.state === "running");
      if (running && !turns[agent.id]) turns[agent.id] = running.activeTurnId ?? running.id;
      const subagentTurn = subagents[agent.id];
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
      runningSubagentCounts({
        agentIds: agentList().map((agent) => agent.id),
        subagentTurns: subagentTurns(),
        reported: subagentCounts(),
        lists: subagentLists,
        runningThreads: (agentId) =>
          agentTasks.snapshot(agentId)?.tasks.filter((task) => task.origin === "user" && task.state === "running")
            .length ?? 0,
      }),
    ),
  );

  const agentProcesses = createMemo((previous?: Record<string, number>) =>
    keepPrevious(previous, runningProcessCounts(backgroundProcesses())),
  );

  return { workingTurns, agentStates, agentMoods, agentSubagents, agentProcesses };
}

export function useSubagentLists(): (agentId: string) => Iterable<SubagentList> {
  const { conversations } = useConversation();
  const agentTasks = useAgentTasks();
  return function* subagentLists(agentId) {
    for (const message of conversations[agentId]?.messages ?? []) {
      if (message.kind === "subagents") yield message.subagents;
    }
    for (const task of agentTasks.snapshot(agentId)?.tasks ?? []) {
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
