import {
  type AgentAccessLevel,
  canAdministerServer,
  type ProjectShareLevel,
  type TeamRole,
} from "@codebot/contracts/ipc";
import { decidingEntry, type ProjectShareServerState } from "./project-share-store";

/** Which chats of one agent a member reads. */
export type ChatScope =
  | { kind: "none" }
  | { kind: "full" }
  | { kind: "scoped"; main: boolean; tasks: ReadonlySet<string> };

export interface EffectiveAccess {
  level: AgentAccessLevel;
  scope: ChatScope;
  /** The row of the rule table (`plans/019-project-sharing/01-design.md` section 3) that decided. */
  rule: number;
}

export interface ProjectIndexEntry {
  ownerId: string | null;
  archived: boolean;
}

export interface ProjectIndex {
  projectOfAgent(agentId: string): string | undefined;
  project(projectId: string): ProjectIndexEntry | undefined;
}

export interface EffectiveAccessInput {
  /** `null`: the member is not in the member list, or is disabled. */
  member: { id: string; role: TeamRole } | null;
  agentId: string;
  /** `null`: the host has no project index yet. */
  index: ProjectIndex | null;
  shares: ProjectShareServerState | "damaged";
  /** The answer of the agent access store. Read only when a row needs it. */
  agentAccess: () => AgentAccessLevel;
  /** The client sent `project-sharing-v1`. */
  capability: boolean;
}

const NONE: EffectiveAccess["scope"] = { kind: "none" };
const FULL: EffectiveAccess["scope"] = { kind: "full" };

function fromAgentAccess(level: AgentAccessLevel, rule: number): EffectiveAccess {
  return { level, scope: level === "none" ? NONE : FULL, rule };
}

/** The one place that decides the level and the chat scope of a member on an agent. The first row that matches decides. */
export function effectiveAccess(input: EffectiveAccessInput): EffectiveAccess {
  const { member, agentId, index, shares } = input;
  if (!member) return { level: "none", scope: NONE, rule: 1 };
  if (canAdministerServer(member.role)) return { level: "manage", scope: FULL, rule: 2 };
  if (!index) return { level: "none", scope: NONE, rule: 3 };
  const projectId = index.projectOfAgent(agentId);
  const project = projectId === undefined ? undefined : index.project(projectId);
  if (projectId === undefined || !project) return fromAgentAccess(input.agentAccess(), 4);
  if (project.ownerId === member.id) return { level: "manage", scope: FULL, rule: 5 };
  if (shares === "damaged") return { level: "none", scope: NONE, rule: 6 };
  const record = shares.projects[projectId];
  const entry = decidingEntry(record, member.id);
  if (!entry) return fromAgentAccess(input.agentAccess(), 7);
  if (project.archived) return { level: "none", scope: NONE, rule: 8 };
  if (entry.chats.all) return { level: entry.level, scope: FULL, rule: 9 };
  if (!input.capability) return { level: "none", scope: NONE, rule: 10 };
  const started = record?.started[member.id];
  const tasks = new Set(entry.chats.tasks);
  for (const taskId of started?.tasks ?? []) if (!started?.hidden.includes(taskId)) tasks.add(taskId);
  return {
    level: entry.level,
    scope: { kind: "scoped", main: entry.chats.main.includes(agentId), tasks },
    rule: 11,
  };
}

export function canReadChat(scope: ChatScope, chat: "main" | { taskId: string }): boolean {
  if (scope.kind === "full") return true;
  if (scope.kind === "none") return false;
  return chat === "main" ? scope.main : scope.tasks.has(chat.taskId);
}

export type ProjectNeed = "view" | "chat" | "manage" | "owner";

export interface ProjectAccess {
  /** The level on the project itself. `owner` is the project owner, the server owner and admins. */
  level: ProjectShareLevel | "owner" | null;
  /** The member reads all chats of the project's agents. */
  chats: "all" | "picked";
}

/** The access of a member to a project, from the share file. `null`: the member has no share. */
export function projectAccess(
  member: { id: string; role: TeamRole },
  project: ProjectIndexEntry,
  projectId: string,
  shares: ProjectShareServerState | "damaged",
  capability: boolean,
): ProjectAccess {
  if (canAdministerServer(member.role) || project.ownerId === member.id) return { level: "owner", chats: "all" };
  if (shares === "damaged" || project.archived) return { level: null, chats: "all" };
  const entry = decidingEntry(shares.projects[projectId], member.id);
  if (!entry) return { level: null, chats: "all" };
  if (!entry.chats.all && !capability) return { level: null, chats: "picked" };
  return { level: entry.level, chats: entry.chats.all ? "all" : "picked" };
}

const NEED_RANK: Record<ProjectNeed, number> = { view: 1, chat: 2, manage: 3, owner: 4 };
const LEVEL_RANK: Record<ProjectShareLevel | "owner", number> = { view: 1, chat: 2, manage: 3, owner: 4 };

export function satisfies(access: ProjectAccess, need: ProjectNeed): boolean {
  return access.level !== null && LEVEL_RANK[access.level] >= NEED_RANK[need];
}
