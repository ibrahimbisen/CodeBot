import type { AgentAccessLevel, ProjectDetail, ProjectShareLevel, ProjectSummary } from "@codebot/contracts/ipc";
import { createSignal } from "solid-js";

export interface ProjectScopeSource {
  serverId: string;
  projects: () => readonly ProjectSummary[];
  detail: (projectId: string) => ProjectDetail | undefined;
}

export interface AgentProjectScope {
  projectId: string;
  projectName: string;
  level: ProjectShareLevel | "owner";
  picked: boolean;
  ownerName: string | null;
  mainChatShared: boolean;
  mainChatKnown: boolean;
  chatCount: number;
}

const [source, setSource] = createSignal<ProjectScopeSource | null>(null, { ownedWrite: true });
let published: ProjectScopeSource | null = null;

/** Called by the projects provider of the active server. The result stops the publication. */
export function publishProjectScope(next: ProjectScopeSource): () => void {
  published = next;
  setSource(() => next);
  return () => {
    if (published !== next) return;
    published = null;
    setSource(null);
  };
}

export type MemberAgentLevels = (agentId: string) => AgentAccessLevel | undefined;

const [memberLevels, setMemberLevels] = createSignal<MemberAgentLevels | null>(null, { ownedWrite: true });
let publishedLevels: MemberAgentLevels | null = null;

export function publishMemberLevels(next: MemberAgentLevels): () => void {
  publishedLevels = next;
  setMemberLevels(() => next);
  return () => {
    if (publishedLevels !== next) return;
    publishedLevels = null;
    setMemberLevels(null);
  };
}

export function memberAgentLevel(agentId: string | null | undefined): AgentAccessLevel | undefined {
  return agentId ? memberLevels()?.(agentId) : undefined;
}

/** The sharing view of the project that holds an agent, for a member who is not its owner. `null`: no limit. */
export function agentProjectScope(agentId: string | null | undefined): AgentProjectScope | null {
  const current = source();
  if (!current || !agentId) return null;
  const project = current.projects().find((entry) => entry.agentIds.includes(agentId));
  const sharing = project?.sharing;
  if (!project || !sharing || sharing.myLevel === "owner") return null;
  const agents = current.detail(project.id)?.agents ?? [];
  const own = agents.find((agent) => agent.id === agentId);
  return {
    projectId: project.id,
    projectName: project.name,
    level: sharing.myLevel,
    picked: sharing.chats === "picked",
    ownerName: sharing.ownerName,
    mainChatShared: own?.mainChatShared !== false,
    mainChatKnown: own !== undefined,
    chatCount: agents.reduce((sum, agent) => sum + agent.chatCount, 0),
  };
}

/** True when the agent's project gives this member only the chats that the owner picked. */
export function scopedAgent(agentId: string | null | undefined): boolean {
  return agentProjectScope(agentId)?.picked === true;
}

/** True when the main chat of the agent is closed for this member. */
export function mainChatClosed(agentId: string | null | undefined): boolean {
  const scope = agentProjectScope(agentId);
  return scope !== null && scope.picked && !scope.mainChatShared;
}

/** False while the main chat is closed, or while the host has not yet said whether it is. Then the client sends no main-chat request. */
export function mainChatReadable(agentId: string | null | undefined): boolean {
  const scope = agentProjectScope(agentId);
  return scope === null || !scope.picked || (scope.mainChatKnown && scope.mainChatShared);
}

/** True when this member may read, but not write, in the project of the agent. */
export function viewOnlyAgent(agentId: string | null | undefined): boolean {
  return agentProjectScope(agentId)?.level === "view" || memberAgentLevel(agentId) === "view";
}

/**
 * True when the chat is in the member's lists. Without a limit it is always true.
 * `taskListed` is whether the member's task list holds the thread; the caller reads it. Unknown counts as listed.
 */
export function chatOpen(agentId: string | null | undefined, taskId: string | null, taskListed?: boolean): boolean {
  const scope = agentProjectScope(agentId);
  if (!scope || !scope.picked) return true;
  return taskId === null ? scope.mainChatKnown && scope.mainChatShared : taskListed !== false;
}

/** True when the member can use the project but cannot change its agents (below the level "manage"). */
export function memberBelowManage(agentId: string | null | undefined): boolean {
  const level = agentProjectScope(agentId)?.level;
  return level === "view" || level === "chat";
}
