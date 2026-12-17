import type { AgentRuntimeSnapshot, AgentTask, ConversationSubagent } from "@codebot/contracts/ipc";

export type SubagentList = readonly ConversationSubagent[] | undefined;

export interface SubagentConversation {
  threadId: string | null | undefined;
  taskId: string | null;
}

function countRunningSubagents(lists: Iterable<SubagentList>): number {
  const running = new Set<string>();
  for (const list of lists) {
    for (const subagent of list ?? []) if (subagent.status === "running") running.add(subagent.id);
  }
  return running.size;
}

export function threadCountKey(agentId: string, threadId: string): string {
  return `${agentId}/${threadId}`;
}

export function reportedThreadCounts(turns: AgentRuntimeSnapshot["subagentTurns"]): Record<string, number> {
  return Object.fromEntries(
    (turns ?? []).flatMap(({ agentId, threads }) =>
      (threads ?? []).map(({ threadId, running }) => [threadCountKey(agentId, threadId), running]),
    ),
  );
}

export interface RunningSubagentsInput {
  subagentTurns: Record<string, string> | undefined;
  reported: Record<string, number>;
  reportedThreads: Record<string, number>;
  activeTurns: Record<string, string | null>;
  backgroundWork: Record<string, number>;
  lists: (agentId: string, taskId?: string | null) => Iterable<SubagentList>;
  tasks: (agentId: string) => readonly AgentTask[] | undefined;
}

function hostReportsWork(input: RunningSubagentsInput, agentId: string): boolean {
  if (input.activeTurns[agentId]) return true;
  if (input.tasks(agentId)?.some((task) => task.state === "running")) return true;
  return Object.keys(input.backgroundWork).some((key) => key === agentId || key.startsWith(`${agentId}/`));
}

export function conversationSubagentCount(
  input: RunningSubagentsInput,
  agentId: string,
  conversation: SubagentConversation,
): number | undefined {
  const { threadId, taskId } = conversation;
  if (input.subagentTurns) {
    if (!input.subagentTurns[agentId]) return undefined;
    if (Object.keys(input.reportedThreads).some((key) => key.startsWith(`${agentId}/`)))
      return threadId ? input.reportedThreads[threadCountKey(agentId, threadId)] || undefined : undefined;
  } else if (!hostReportsWork(input, agentId)) return undefined;
  return countRunningSubagents(input.lists(agentId, taskId)) || undefined;
}

function loadedCount(input: RunningSubagentsInput, agentId: string): number {
  let count = conversationSubagentCount(input, agentId, { threadId: null, taskId: null }) ?? 0;
  for (const task of input.tasks(agentId) ?? [])
    count += conversationSubagentCount(input, agentId, { threadId: task.threadId, taskId: task.id }) ?? 0;
  return count;
}

export function runningSubagentCounts(
  input: RunningSubagentsInput,
  agentIds: readonly string[],
): Record<string, number> {
  const counts: Record<string, number> = {};
  for (const agentId of agentIds) {
    if (input.subagentTurns && !input.subagentTurns[agentId]) continue;
    const count = input.reported[agentId] ?? loadedCount(input, agentId);
    if (count > 0 || input.subagentTurns) counts[agentId] = count;
  }
  return counts;
}
