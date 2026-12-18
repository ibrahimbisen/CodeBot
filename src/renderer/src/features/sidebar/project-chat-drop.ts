import type { SidebarLayoutAction } from "@codebot/contracts/ipc";

export interface DropProject {
  id: string;
  name: string;
  agentIds: readonly string[];
}

export interface ProjectDropContext {
  projects: readonly DropProject[];
  agentIds: ReadonlySet<string>;
  channelIds: ReadonlySet<string>;
  canAddAgents: boolean;
}

export interface ChatPlace {
  projectSectionId: string;
  beforeChatId: string | null;
}

export type ProjectDropPlan =
  | { kind: "gone" }
  | { kind: "notAllowed"; project: string }
  | { kind: "place"; chatId: string; place: ChatPlace; addToProjectId: string | null };

const PROJECT_SECTION_PREFIX = "project:";

/**
 * A drop of a chat on a project. An agent joins the project (as before) and then gets its exact place. A group chat
 * only gets the place: it is layout of this person and changes no member, no people and no access.
 */
export function planProjectDrop(action: SidebarLayoutAction, context: ProjectDropContext): ProjectDropPlan | null {
  if ((action.type !== "assign" && action.type !== "move-agent") || !action.sectionId) return null;
  if (!action.sectionId.startsWith(PROJECT_SECTION_PREFIX)) return null;
  const projectId = action.sectionId.slice(PROJECT_SECTION_PREFIX.length);
  const target = context.projects.find((project) => project.id === projectId);
  if (!target) return null;
  const chatId = action.agentId;
  const place: ChatPlace = {
    projectSectionId: action.sectionId,
    beforeChatId: action.type === "move-agent" ? action.beforeAgentId : null,
  };
  if (context.channelIds.has(chatId)) return { kind: "place", chatId, place, addToProjectId: null };
  if (target.agentIds.includes(chatId)) return { kind: "place", chatId, place, addToProjectId: null };
  if (!context.agentIds.has(chatId)) return { kind: "gone" };
  if (!context.canAddAgents) return { kind: "notAllowed", project: target.name };
  return { kind: "place", chatId, place, addToProjectId: projectId };
}
