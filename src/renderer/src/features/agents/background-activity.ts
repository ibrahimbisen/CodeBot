import type { AgentBackgroundProcess, AgentTask, ConversationSubagent } from "@codebot/contracts/ipc";
import type { SubagentList } from "./running-subagents";

const BACKGROUND_SUBAGENT_LIMIT = 24;
const THREAD_READ_LIMIT = 12;

export function processesByAgent(
  processes: readonly AgentBackgroundProcess[] | undefined,
): Record<string, AgentBackgroundProcess[]> {
  const byAgent: Record<string, AgentBackgroundProcess[]> = {};
  for (const process of processes ?? []) {
    const list = byAgent[process.agentId] ?? [];
    list.push(process);
    byAgent[process.agentId] = list;
  }
  return byAgent;
}

export function runningProcessCounts(
  byAgent: Record<string, readonly AgentBackgroundProcess[]>,
): Record<string, number> {
  const counts: Record<string, number> = {};
  for (const [agentId, processes] of Object.entries(byAgent)) {
    const running = processes.filter((process) => process.status === "running").length;
    if (running > 0) counts[agentId] = running;
  }
  return counts;
}

function startedAt(item: { startedAt: string }): number {
  const time = Date.parse(item.startedAt);
  return Number.isFinite(time) ? time : 0;
}

export function newestFirst<Item extends { status: string; startedAt: string }>(items: Iterable<Item>): Item[] {
  return [...items].sort(
    (left, right) =>
      Number(right.status === "running") - Number(left.status === "running") || startedAt(right) - startedAt(left),
  );
}

export function backgroundSubagents(lists: Iterable<SubagentList>): ConversationSubagent[] {
  const byId = new Map<string, ConversationSubagent>();
  for (const list of lists) for (const subagent of list ?? []) byId.set(subagent.id, subagent);
  return newestFirst(byId.values()).filter(
    (subagent, index) => subagent.status === "running" || index < BACKGROUND_SUBAGENT_LIMIT,
  );
}

export function threadsToRead(
  tasks: readonly AgentTask[] | undefined,
  hostReportsWork: (task: AgentTask) => boolean,
): AgentTask[] {
  const works = (task: AgentTask) => task.state === "running" || hostReportsWork(task);
  return (tasks ?? [])
    .filter((task) => task.state !== "closed")
    .sort((left, right) => Number(works(right)) - Number(works(left)) || right.updatedAt.localeCompare(left.updatedAt))
    .slice(0, THREAD_READ_LIMIT);
}
