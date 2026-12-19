import { INPUT_LIMITS } from "@codebot/contracts/input-limits";
import {
  type ChooseProjectFolderInput,
  type CreateProjectAgentInput,
  type CreateProjectInput,
  isAvatarColor,
  isProjectAccessLevel,
  isProjectProviderUse,
  isProjectRuntime,
  isProjectShareLevel,
  type ListProjectChatsInput,
  type ListProjectShareChatsInput,
  PROJECT_CHAT_ARCHIVE_FILTERS,
  PROJECT_LIMITS,
  PROJECT_SHARE_LIMIT_ERRORS,
  PROJECT_SHARE_LIMITS,
  type ProjectAgentInput,
  type ProjectAgentRef,
  type ProjectChatRef,
  type ProjectFolderInput,
  type ProjectRuntime,
  type ProjectShareChats,
  type ProjectShareEntry,
  type ProjectShareLimit,
  type ProjectShareMember,
  projectShareLimitPassed,
  type SearchProjectChatsInput,
  type SetProjectAgentWorkspaceInput,
  type SetProjectChatArchivedInput,
  type SetProjectChatPinnedInput,
  type SetProjectChatRuntimeInput,
  type SetProjectProviderUseInput,
  type SetProjectSharingInput,
  type StartProjectChatInput,
  type UpdateProjectAgentInput,
  type UpdateProjectInput,
} from "@codebot/contracts/ipc";
import { type DynamicRecord, isBoolean, isNumber, isOneOf, isString } from "@codebot/contracts/runtime-values";
import { sourceText } from "@codebot/i18n/source";
import { parseStartAgentTask } from "./agent-inputs";
import { isObject, requireString } from "./validation";

export function parseProjectId(value: unknown): string {
  return requireString(value, "projectId", INPUT_LIMITS.identifier);
}

function projectName(value: unknown): string {
  if (!isString(value) || !value.trim()) throw new Error(sourceText("error.project.nameRequired"));
  if (value.trim().length > PROJECT_LIMITS.name) throw new Error("name is too long.");
  return value.trim();
}

function agentName(value: unknown): string {
  if (!isString(value) || !value.trim()) throw new Error(sourceText("error.project.agentNameRequired"));
  if (value.trim().length > PROJECT_LIMITS.agentName) throw new Error("name is too long.");
  return value.trim();
}

function folderPath(value: unknown, field: string): string {
  return requireString(value, field, INPUT_LIMITS.path);
}

function limitedText(value: unknown, field: string, limit: number): string {
  if (!isString(value)) throw new Error(`Invalid ${field}.`);
  if (value.length > limit) throw new Error(`${field} is too long.`);
  return value;
}

function runtime(value: unknown): ProjectRuntime {
  if (!isProjectRuntime(value)) throw new Error("Invalid runtime.");
  return {
    provider: value.provider,
    model: value.model,
    reasoningEffort: value.reasoningEffort,
    ...(value.providerAccountId === undefined ? {} : { providerAccountId: value.providerAccountId }),
  };
}

function projectFields(value: DynamicRecord): Omit<UpdateProjectInput, "projectId" | "mainFolder" | "name"> {
  const fields: Omit<UpdateProjectInput, "projectId" | "mainFolder" | "name"> = {};
  if (value.color !== undefined) {
    if (value.color !== null && !isAvatarColor(value.color)) throw new Error("Invalid color.");
    fields.color = value.color;
  }
  if (value.accessLevel !== undefined) {
    if (!isProjectAccessLevel(value.accessLevel)) throw new Error("Invalid access level.");
    fields.accessLevel = value.accessLevel;
  }
  if (value.defaultRuntime !== undefined)
    fields.defaultRuntime = value.defaultRuntime === null ? null : runtime(value.defaultRuntime);
  if (value.replyRule !== undefined) {
    const rule = value.replyRule === null ? "" : limitedText(value.replyRule, "replyRule", PROJECT_LIMITS.replyRule);
    fields.replyRule = rule.trim() ? rule : null;
  }
  if (value.instructions !== undefined)
    fields.instructions = limitedText(value.instructions, "instructions", PROJECT_LIMITS.instructions);
  return fields;
}

function agentInput(value: unknown): ProjectAgentInput {
  if (!isObject(value)) throw new Error("Invalid project agent.");
  return {
    name: agentName(value.name),
    role: limitedText(value.role ?? "", "role", PROJECT_LIMITS.agentRole).trim(),
    ...(value.instructions === undefined
      ? {}
      : { instructions: limitedText(value.instructions, "instructions", PROJECT_LIMITS.agentInstructions) }),
    ...(value.runtime === undefined ? {} : { runtime: value.runtime === null ? null : runtime(value.runtime) }),
  };
}

export function parseCreateProject(value: unknown): CreateProjectInput {
  if (!isObject(value)) throw new Error("Invalid project creation request.");
  const folders = value.additionalFolders ?? [];
  if (!Array.isArray(folders) || folders.length > PROJECT_LIMITS.folders) throw new Error("Invalid folders.");
  const agents = value.agents ?? [];
  if (!Array.isArray(agents) || agents.length > PROJECT_LIMITS.agents)
    throw new Error(sourceText("error.project.agentLimit", { limit: PROJECT_LIMITS.agents }));
  return {
    name: projectName(value.name),
    mainFolder: folderPath(value.mainFolder, "mainFolder"),
    additionalFolders: folders.map((folder) => folderPath(folder, "folder")),
    ...projectFields(value),
    agents: agents.map(agentInput),
    ...(value.operationId === undefined
      ? {}
      : { operationId: requireString(value.operationId, "operationId", INPUT_LIMITS.identifier) }),
  };
}

export function parseUpdateProject(value: unknown): UpdateProjectInput {
  if (!isObject(value)) throw new Error("Invalid project update request.");
  const fields: UpdateProjectInput = { projectId: parseProjectId(value.projectId), ...projectFields(value) };
  if (value.name !== undefined) fields.name = projectName(value.name);
  if (value.mainFolder !== undefined) fields.mainFolder = folderPath(value.mainFolder, "mainFolder");
  if (Object.keys(fields).length === 1) throw new Error("A project update is required.");
  return fields;
}

export function parseSetProjectProviderUse(value: unknown): SetProjectProviderUseInput {
  if (!isObject(value) || !isProjectProviderUse(value.providerUse))
    throw new Error("Invalid project provider settings.");
  const { providers, offAccounts } = value.providerUse;
  return {
    projectId: parseProjectId(value.projectId),
    providerUse: {
      providers: { ...providers },
      offAccounts: Object.fromEntries(
        Object.entries(offAccounts).map(([provider, accounts]) => [provider, [...new Set(accounts)]]),
      ),
    },
  };
}

export function parseChooseProjectFolder(value: unknown): ChooseProjectFolderInput {
  if (value === undefined || value === null) return {};
  if (!isObject(value)) throw new Error("Invalid project folder request.");
  return value.projectId === undefined ? {} : { projectId: parseProjectId(value.projectId) };
}

export function parseProjectFolder(value: unknown): ProjectFolderInput {
  if (!isObject(value)) throw new Error("Invalid project folder request.");
  return { projectId: parseProjectId(value.projectId), path: folderPath(value.path, "path") };
}

export function parseCreateProjectAgent(value: unknown): CreateProjectAgentInput {
  if (!isObject(value)) throw new Error("Invalid project agent.");
  return { projectId: parseProjectId(value.projectId), ...agentInput(value) };
}

export function parseProjectAgentRef(value: unknown): ProjectAgentRef {
  if (!isObject(value)) throw new Error("Invalid project agent.");
  return {
    projectId: parseProjectId(value.projectId),
    agentId: requireString(value.agentId, "agentId", INPUT_LIMITS.identifier),
  };
}

export function parseSetProjectAgentWorkspace(value: unknown): SetProjectAgentWorkspaceInput {
  const ref = parseProjectAgentRef(value);
  if (!isObject(value)) throw new Error("Invalid project agent.");
  return { ...ref, path: value.path === null ? null : folderPath(value.path, "path") };
}

export function parseUpdateProjectAgent(value: unknown): UpdateProjectAgentInput {
  const fields: UpdateProjectAgentInput = parseProjectAgentRef(value);
  if (!isObject(value)) throw new Error("Invalid project agent.");
  if (value.name !== undefined) fields.name = agentName(value.name);
  if (value.role !== undefined) fields.role = limitedText(value.role, "role", PROJECT_LIMITS.agentRole).trim();
  if (value.instructions !== undefined)
    fields.instructions = limitedText(value.instructions, "instructions", PROJECT_LIMITS.agentInstructions);
  if (value.runtime !== undefined) fields.runtime = runtime(value.runtime);
  if (Object.keys(fields).length === 2) throw new Error("A project agent update is required.");
  return fields;
}

function pageLimit(value: unknown): number | undefined {
  if (value === undefined) return undefined;
  if (!isNumber(value) || !Number.isInteger(value) || value < 1 || value > PROJECT_LIMITS.chatsPage)
    throw new Error(`The page limit must be between 1 and ${PROJECT_LIMITS.chatsPage}.`);
  return value;
}

function pageCursor(value: unknown): string | undefined {
  if (value === undefined || value === null) return undefined;
  return requireString(value, "cursor", PROJECT_LIMITS.chatCursor);
}

function page(value: DynamicRecord): { cursor?: string; limit?: number } {
  const cursor = pageCursor(value.cursor);
  const limit = pageLimit(value.limit);
  return { ...(cursor === undefined ? {} : { cursor }), ...(limit === undefined ? {} : { limit }) };
}

export function parseListProjectChats(value: unknown): ListProjectChatsInput {
  if (!isObject(value)) throw new Error("Invalid project chats request.");
  if (value.archived !== undefined && !isOneOf(PROJECT_CHAT_ARCHIVE_FILTERS, value.archived))
    throw new Error("Invalid archive filter.");
  return {
    projectId: parseProjectId(value.projectId),
    ...page(value),
    ...(value.archived === undefined ? {} : { archived: value.archived }),
  };
}

export function parseSearchProjectChats(value: unknown): SearchProjectChatsInput {
  if (!isObject(value)) throw new Error("Invalid project chat search request.");
  const query = requireString(value.query, "query", PROJECT_LIMITS.searchQuery).trim();
  if (!query) throw new Error(sourceText("error.agent.searchQueryRequired"));
  return {
    query,
    ...(value.projectId === undefined ? {} : { projectId: parseProjectId(value.projectId) }),
    ...page(value),
  };
}

export function parseProjectChatRef(value: unknown): ProjectChatRef {
  if (!isObject(value)) throw new Error("Invalid project chat request.");
  return {
    agentId: requireString(value.agentId, "agentId", INPUT_LIMITS.identifier),
    taskId: requireString(value.taskId, "taskId", INPUT_LIMITS.identifier),
  };
}

export function parseStartProjectChat(value: unknown): StartProjectChatInput {
  if (!isObject(value)) throw new Error("Invalid project chat request.");
  return {
    projectId: parseProjectId(value.projectId),
    ...parseStartAgentTask(value),
    ...(value.runtime === undefined ? {} : { runtime: runtime(value.runtime) }),
  };
}

export function parseSetProjectChatArchived(value: unknown): SetProjectChatArchivedInput {
  const chat = parseProjectChatRef(value);
  if (!isObject(value) || !isBoolean(value.archived)) throw new Error("archived must be a boolean.");
  return { ...chat, archived: value.archived };
}

export function parseSetProjectChatPinned(value: unknown): SetProjectChatPinnedInput {
  const chat = parseProjectChatRef(value);
  if (!isObject(value) || !isBoolean(value.pinned)) throw new Error("pinned must be a boolean.");
  return { ...chat, pinned: value.pinned };
}

export function parseSetProjectChatRuntime(value: unknown): SetProjectChatRuntimeInput {
  const chat = parseProjectChatRef(value);
  if (!isObject(value) || value.runtime === undefined) throw new Error("runtime is required.");
  return { ...chat, runtime: value.runtime === null ? null : runtime(value.runtime) };
}

function identifiers(value: unknown, field: string, limit: number): string[] {
  if (!Array.isArray(value) || value.length > limit) throw new Error(`Invalid ${field}.`);
  return value.map((id) => requireString(id, field, INPUT_LIMITS.identifier));
}

function requireUnique(ids: readonly string[], field: string): void {
  if (new Set(ids).size !== ids.length) throw new Error(`${field} must not name an id twice.`);
}

function shareChats(value: unknown): ProjectShareChats {
  if (!isObject(value) || !isBoolean(value.all)) throw new Error("Invalid shared chats.");
  if (value.all) return { all: true };
  const main = identifiers(value.main, "main", PROJECT_LIMITS.agents);
  requireUnique(main, "main");
  return { all: false, main, tasks: identifiers(value.tasks, "tasks", PROJECT_SHARE_LIMITS.chatsPerEntry) };
}

function shareEntry(value: unknown): ProjectShareEntry {
  if (!isObject(value) || !isProjectShareLevel(value.level)) throw new Error("Invalid project share.");
  const chats = shareChats(value.chats);
  if (value.level === "manage" && !chats.all) throw new Error(sourceText("error.project.sharingManageNeedsAllChats"));
  return { level: value.level, chats };
}

function shareMemberId(value: DynamicRecord): string {
  return requireString(value.memberId, "memberId", INPUT_LIMITS.identifier);
}

function shareMembers(value: unknown): ProjectShareMember[] {
  if (!Array.isArray(value)) throw new Error("Invalid project share.");
  const members = value.map((member): ProjectShareMember => {
    if (!isObject(member)) throw new Error("Invalid project share.");
    return { memberId: shareMemberId(member), ...shareEntry(member) };
  });
  requireUnique(
    members.map((member) => member.memberId),
    "members",
  );
  return members;
}

function hiddenStarted(value: unknown): NonNullable<SetProjectSharingInput["hiddenStarted"]> {
  if (!Array.isArray(value)) throw new Error("Invalid hiddenStarted.");
  const rows = value.map((row) => {
    if (!isObject(row)) throw new Error("Invalid hiddenStarted.");
    return {
      memberId: shareMemberId(row),
      hidden: identifiers(row.hidden, "hidden", PROJECT_SHARE_LIMITS.startedPerMember),
    };
  });
  requireUnique(
    rows.map((row) => row.memberId),
    "hiddenStarted",
  );
  return rows;
}

export function parseSetProjectSharing(value: unknown): SetProjectSharingInput {
  if (!isObject(value)) throw new Error("Invalid project sharing request.");
  if (!isNumber(value.revision) || !Number.isSafeInteger(value.revision) || value.revision < 0)
    throw new Error("Invalid revision.");
  if (value.trustFullAccess !== undefined && !isBoolean(value.trustFullAccess))
    throw new Error("trustFullAccess must be a boolean.");
  if (Array.isArray(value.members) && value.members.length > PROJECT_SHARE_LIMITS.members)
    throw new Error(shareLimitText("members"));
  const input: SetProjectSharingInput = {
    projectId: parseProjectId(value.projectId),
    revision: value.revision,
    everyone: value.everyone === null ? null : shareEntry(value.everyone),
    members: shareMembers(value.members),
    ...(value.hiddenStarted === undefined ? {} : { hiddenStarted: hiddenStarted(value.hiddenStarted) }),
    ...(value.trustFullAccess === undefined ? {} : { trustFullAccess: value.trustFullAccess }),
  };
  const passed = projectShareLimitPassed(input);
  if (passed) throw new Error(shareLimitText(passed));
  return input;
}

function shareLimitText(limit: ProjectShareLimit): string {
  return sourceText(PROJECT_SHARE_LIMIT_ERRORS[limit], { limit: PROJECT_SHARE_LIMITS[limit] });
}

export function parseListProjectShareChats(value: unknown): ListProjectShareChatsInput {
  if (!isObject(value)) throw new Error("Invalid project share chats request.");
  const cursor = pageCursor(value.cursor);
  return { projectId: parseProjectId(value.projectId), ...(cursor === undefined ? {} : { cursor }) };
}
