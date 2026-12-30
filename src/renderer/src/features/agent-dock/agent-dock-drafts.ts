import { type AgentDockDrafts, createAgentDockDrafts } from "@codebot/ui/features/agent-dock/AgentDock";

export function keptDockDrafts(kept: Map<string, AgentDockDrafts>, serverId: string): AgentDockDrafts {
  const existing = kept.get(serverId);
  if (existing) return existing;
  const drafts = createAgentDockDrafts();
  kept.set(serverId, drafts);
  return drafts;
}
