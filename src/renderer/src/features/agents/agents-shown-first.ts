export function agentsShownFirst<Agent extends { id: string }>(
  agents: readonly Agent[],
  hiddenAgentIds: ReadonlySet<string>,
): Agent[] {
  return [
    ...agents.filter((agent) => !hiddenAgentIds.has(agent.id)),
    ...agents.filter((agent) => hiddenAgentIds.has(agent.id)),
  ];
}
