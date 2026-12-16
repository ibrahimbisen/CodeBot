import type { ConversationSubagent } from "@codebot/contracts/ipc";

export type SubagentList = readonly ConversationSubagent[] | undefined;

function countRunningSubagents(lists: Iterable<SubagentList>): number {
  const running = new Set<string>();
  for (const list of lists) {
    for (const subagent of list ?? []) if (subagent.status === "running") running.add(subagent.id);
  }
  return running.size;
}

export interface RunningSubagentsInput {
  agentIds: readonly string[];
  subagentTurns: Record<string, string>;
  reported: Record<string, number>;
  lists: (agentId: string) => Iterable<SubagentList>;
  runningThreads?: ((agentId: string) => number) | undefined;
}

export function runningSubagentCounts(input: RunningSubagentsInput): Record<string, number> {
  const counts: Record<string, number> = {};
  for (const agentId of input.agentIds) {
    const threads = input.runningThreads?.(agentId) ?? 0;
    if (input.subagentTurns[agentId])
      counts[agentId] = (input.reported[agentId] ?? countRunningSubagents(input.lists(agentId))) + threads;
    else if (threads > 0) counts[agentId] = threads;
  }
  return counts;
}
