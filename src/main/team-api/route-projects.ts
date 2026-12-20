import { mkdir, realpath } from "node:fs/promises";
import { isAbsolute, join, resolve } from "node:path";
import { type CreateProjectInput, canAdministerServer, type ProjectDetail } from "@codebot/contracts/ipc";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import {
  PROJECT_SHARING_CAPABILITY,
  PROJECT_SHARING_ROUTES,
} from "@codebot/contracts/team-protocol/project-sharing-v1";
import {
  PROJECT_AGENT_PLACEMENT_CAPABILITY,
  PROJECT_PROVIDER_USE_CAPABILITY,
  PROJECTS_V1_CAPABILITY,
  PROJECTS_V1_ROUTES,
} from "@codebot/contracts/team-protocol/projects-v1";
import { sourceText } from "@codebot/i18n/source";
import { Effect } from "effect";
import { isPathInside } from "../../backend/path-containment";
import type { ProjectOperations } from "../../backend/projects/project-operations";
import { ProjectFailed } from "../../backend/projects/project-operations";
import {
  parseCreateProject,
  parseCreateProjectAgent,
  parseListProjectChats,
  parseListProjectShareChats,
  parseProjectAgentRef,
  parseProjectChatRef,
  parseProjectFolder,
  parseProjectId,
  parseSearchProjectChats,
  parseSetProjectAgentWorkspace,
  parseSetProjectChatArchived,
  parseSetProjectChatPinned,
  parseSetProjectChatRuntime,
  parseSetProjectProviderUse,
  parseSetProjectSharing,
  parseStartProjectChat,
  parseUpdateProject,
  parseUpdateProjectAgent,
} from "../ipc/project-inputs";
import { canReadChat, type ProjectNeed, ProjectSharingError, type ProjectSharingHost } from "../project-share-access";
import { HttpError } from "./http-error";
import type { RouteOutcome, TeamApiRequestContext } from "./request-context";
import { memberSender, readJson, requireAdmin } from "./request-helpers";

const PROJECT_PATHS: ReadonlySet<string> = new Set([
  ...Object.values(PROJECTS_V1_ROUTES),
  ...Object.values(PROJECT_SHARING_ROUTES),
]);

/** The fields that a `manage` sharee may change on a project. The rest is for the project owner. */
const MANAGER_PROJECT_FIELDS: ReadonlySet<string> = new Set([
  "projectId",
  "name",
  "color",
  "instructions",
  "replyRule",
  "defaultRuntime",
]);

function messageOf(error: unknown): string {
  if (error instanceof ProjectFailed) return messageOf(error.cause);
  return error instanceof Error ? error.message : sourceText("error.project.remoteFailed");
}

function parse<A>(decode: (value: unknown) => A, input: unknown): A {
  try {
    return decode(input);
  } catch (error) {
    throw new HttpError(400, messageOf(error));
  }
}

/** The sharing routes send `{ projectId }`; the older project routes send the id alone. Both are read. */
function parseSharingProjectId(value: unknown): string {
  return parseProjectId(isDynamicRecord(value) ? value.projectId : value);
}

async function run<A>(operation: () => A | Promise<A> | Effect.Effect<A, ProjectFailed>): Promise<A> {
  try {
    const result = operation();
    return Effect.isEffect(result) ? await Effect.runPromise(result) : await result;
  } catch (error) {
    if (error instanceof HttpError) throw error;
    if (error instanceof ProjectSharingError) throw new HttpError(error.status, error.message);
    throw new HttpError(400, messageOf(error));
  }
}

async function memberFolder(root: string, memberId: string, path: string): Promise<string> {
  if (!/^[\w-]+$/.test(memberId)) throw new HttpError(403, sourceText("error.project.memberFolder"));
  const base = join(root, memberId);
  await mkdir(base, { recursive: true });
  const realBase = await realpath(base);
  const target = resolve(realBase, path);
  if (!isPathInside(realBase, target)) throw new HttpError(403, sourceText("error.project.memberFolder"));
  if (!isAbsolute(path)) await mkdir(target, { recursive: true });
  const real = await realpath(target).catch(() => target);
  if (!isPathInside(realBase, real)) throw new HttpError(403, sourceText("error.project.memberFolder"));
  return real;
}

const MEMBER_ACCESS_LEVELS: ReadonlySet<string> = new Set(["strict", "normal"]);

function refuseOpenAccess(level: CreateProjectInput["accessLevel"]): void {
  if (level !== undefined && !MEMBER_ACCESS_LEVELS.has(level))
    throw new HttpError(403, sourceText("error.project.memberOpenAccess"));
}

/**
 * Owners and admins use every project. A member uses the projects that they created, with folders inside their own
 * folder below memberProjectsRoot, and the projects that are shared with them, as far as their share allows.
 */
export async function routeProjects(
  context: TeamApiRequestContext,
  projects: ProjectOperations | undefined,
  memberProjectsRoot?: string,
  shares?: ProjectSharingHost,
): Promise<RouteOutcome> {
  const { method, url, capabilities, member, request, json } = context;
  const path = url.pathname;
  if (method !== "POST" || !PROJECT_PATHS.has(path)) return "unmatched";
  if (!projects || !capabilities.has(PROJECTS_V1_CAPABILITY))
    throw new HttpError(400, sourceText("error.project.serverTooOld"));
  const admin = canAdministerServer(member.role);
  if (!admin && memberProjectsRoot === undefined && !shares) requireAdmin(member);
  const root = memberProjectsRoot ?? "";
  const body = await readJson(request);
  const input = body.input;
  const sender = memberSender(member);
  const capable = capabilities.has(PROJECT_SHARING_CAPABILITY);
  const can = (projectId: string, need: ProjectNeed): boolean => {
    if (admin) return true;
    if (shares) return shares.can(member, projectId, need, capable);
    return projects.find(projectId)?.ownerId === member.id;
  };
  const need = <A extends { projectId: string }>(value: A, level: ProjectNeed): A => {
    if (!can(value.projectId, level)) throw new HttpError(403, sourceText("error.project.ownerOnly"));
    return value;
  };
  const own = <A extends { projectId: string }>(value: A): A => need(value, "owner");
  const chatNeed = <A extends { agentId: string }>(value: A, level: ProjectNeed): A => {
    const allowed =
      admin ||
      (shares
        ? shares.canOnAgentProject(member, value.agentId, level, capable)
        : projects.list().some((project) => project.ownerId === member.id && project.agentIds.includes(value.agentId)));
    if (!allowed) throw new HttpError(403, sourceText("error.project.ownerOnly"));
    return value;
  };
  const inScope = <A extends { agentId: string; taskId: string }>(value: A): A => {
    if (shares && !admin && !shares.readableChats(member, capable)(value.agentId, value.taskId))
      throw new HttpError(404, sourceText("error.project.chatNotShared"));
    return value;
  };
  const ownId = (projectId: string): string => own({ projectId }).projectId;
  const readable = () => (shares && !admin ? shares.readableChats(member, capable) : undefined);
  const visibleProjectIds = () =>
    new Set(
      (shares
        ? shares.listFor(member, capable)
        : projects.list().filter((project) => admin || project.ownerId === member.id)
      ).map((project) => project.id),
    );
  const claim = async (detail: ProjectDetail): Promise<ProjectDetail> => {
    await context.claimAgents(detail.project.agentIds);
    return detail;
  };
  const sharing = (): ProjectSharingHost => {
    if (!shares || !capable) throw new HttpError(400, sourceText("error.project.serverTooOld"));
    return shares;
  };
  switch (path) {
    case PROJECT_SHARING_ROUTES.getSharing:
      return json(200, await run(() => sharing().getSharing(member, parse(parseSharingProjectId, input))));
    case PROJECT_SHARING_ROUTES.setSharing:
      return json(200, await run(() => sharing().setSharing(member, parse(parseSetProjectSharing, input))));
    case PROJECT_SHARING_ROUTES.listShareChats:
      return json(200, await run(() => sharing().listShareChats(member, parse(parseListProjectShareChats, input))));
    case PROJECT_SHARING_ROUTES.leave:
      await run(() => sharing().leave(member, parse(parseSharingProjectId, input)));
      return json(200, {});
    case PROJECTS_V1_ROUTES.list:
      return json(
        200,
        shares
          ? shares.listFor(member, capable)
          : projects.list().filter((project) => admin || project.ownerId === member.id),
      );
    case PROJECTS_V1_ROUTES.get: {
      const projectId = need({ projectId: parse(parseProjectId, input) }, "view").projectId;
      const detail = await run(() => projects.get(projectId));
      if (!shares || admin || !capable) return json(200, detail);
      const open = shares.readableChats(member, capable);
      const counts = new Map<string, number>();
      for (const chat of projects.chatRefs(projectId))
        if (open(chat.agentId, chat.taskId)) counts.set(chat.agentId, (counts.get(chat.agentId) ?? 0) + 1);
      return json(200, {
        ...detail,
        project: shares.listFor(member, capable).find((project) => project.id === projectId) ?? detail.project,
        agents: detail.agents.map((agent) => ({
          ...agent,
          chatCount: counts.get(agent.id) ?? 0,
          mainChatShared: canReadChat(shares.scopeOf(member, agent.id, capable), "main"),
        })),
      });
    }
    case PROJECTS_V1_ROUTES.create: {
      const create = parse(parseCreateProject, input);
      if (!admin) {
        refuseOpenAccess(create.accessLevel);
        create.accessLevel ??= "strict";
        create.mainFolder = await memberFolder(root, member.id, create.mainFolder);
        const extra: string[] = [];
        for (const folder of create.additionalFolders ?? []) extra.push(await memberFolder(root, member.id, folder));
        create.additionalFolders = extra;
      }
      return json(200, await claim(await run(() => projects.create(create, member.id))));
    }
    case PROJECTS_V1_ROUTES.update: {
      const update = need(parse(parseUpdateProject, input), "manage");
      if (!admin && !can(update.projectId, "owner")) {
        if (Object.keys(update).some((key) => !MANAGER_PROJECT_FIELDS.has(key)))
          throw new HttpError(403, sourceText("error.project.ownerOnly"));
      } else if (!admin) {
        refuseOpenAccess(update.accessLevel);
        if (update.mainFolder !== undefined) update.mainFolder = await memberFolder(root, member.id, update.mainFolder);
      }
      return json(200, await run(() => projects.update(update)));
    }
    case PROJECTS_V1_ROUTES.setProviderUse: {
      if (!capabilities.has(PROJECT_PROVIDER_USE_CAPABILITY))
        throw new HttpError(400, sourceText("error.project.serverTooOld"));
      return json(200, await run(() => projects.setProviderUse(own(parse(parseSetProjectProviderUse, input)))));
    }
    case PROJECTS_V1_ROUTES.archive:
      return json(200, await run(() => projects.archive(ownId(parse(parseProjectId, input)))));
    case PROJECTS_V1_ROUTES.restore:
      return json(200, await run(() => projects.restore(ownId(parse(parseProjectId, input)))));
    case PROJECTS_V1_ROUTES.delete:
      await run(() => projects.delete(ownId(parse(parseProjectId, input))));
      return json(200, {});
    case PROJECTS_V1_ROUTES.addFolder: {
      const folder = own(parse(parseProjectFolder, input));
      if (!admin) folder.path = await memberFolder(root, member.id, folder.path);
      return json(200, await run(() => projects.addFolder(folder)));
    }
    case PROJECTS_V1_ROUTES.removeFolder:
      return json(200, await run(() => projects.removeFolder(own(parse(parseProjectFolder, input)))));
    case PROJECTS_V1_ROUTES.createAgent:
      return json(200, await claim(await run(() => projects.createAgent(own(parse(parseCreateProjectAgent, input))))));
    case PROJECTS_V1_ROUTES.updateAgent:
      return json(200, await run(() => projects.updateAgent(need(parse(parseUpdateProjectAgent, input), "manage"))));
    case PROJECTS_V1_ROUTES.addAgent: {
      if (!capabilities.has(PROJECT_AGENT_PLACEMENT_CAPABILITY))
        throw new HttpError(400, sourceText("error.project.serverTooOld"));
      requireAdmin(member);
      return json(200, await run(() => projects.addAgent(parse(parseProjectAgentRef, input))));
    }
    case PROJECTS_V1_ROUTES.setAgentWorkspace: {
      if (!capabilities.has(PROJECT_AGENT_PLACEMENT_CAPABILITY))
        throw new HttpError(400, sourceText("error.project.serverTooOld"));
      const workspace = own(parse(parseSetProjectAgentWorkspace, input));
      return json(200, await run(() => projects.setAgentWorkspace(workspace)));
    }
    case PROJECTS_V1_ROUTES.removeAgent:
      return json(200, await run(() => projects.removeAgent(own(parse(parseProjectAgentRef, input)))));
    case PROJECTS_V1_ROUTES.listChats:
      return json(
        200,
        await run(() => projects.listChats(need(parse(parseListProjectChats, input), "view"), readable())),
      );
    case PROJECTS_V1_ROUTES.getChat:
      return json(200, await run(() => projects.getChat(inScope(chatNeed(parse(parseProjectChatRef, input), "view")))));
    case PROJECTS_V1_ROUTES.searchChats: {
      const search = parse(parseSearchProjectChats, input);
      if (search.projectId !== undefined) need({ projectId: search.projectId }, "view");
      const page = await run(() => projects.searchChats(search, readable()));
      if (admin) return json(200, page);
      const visible = visibleProjectIds();
      return json(200, { ...page, matches: page.matches.filter((match) => visible.has(match.chat.projectId)) });
    }
    case PROJECTS_V1_ROUTES.startChat: {
      const start = need(parse(parseStartProjectChat, input), "chat");
      shares?.requireRoomToStart(member, start.projectId, capable);
      const chat = await run(() => projects.startChat(start, sender));
      if (shares && !admin) await Effect.runPromise(shares.recordStarted(member, start.projectId, chat.taskId));
      return json(200, chat);
    }
    case PROJECTS_V1_ROUTES.setChatArchived:
      return json(
        200,
        await run(() => projects.setChatArchived(inScope(chatNeed(parse(parseSetProjectChatArchived, input), "chat")))),
      );
    case PROJECTS_V1_ROUTES.setChatPinned:
      return json(
        200,
        await run(() => projects.setChatPinned(inScope(chatNeed(parse(parseSetProjectChatPinned, input), "chat")))),
      );
    case PROJECTS_V1_ROUTES.setChatRuntime:
      return json(
        200,
        await run(() => projects.setChatRuntime(inScope(chatNeed(parse(parseSetProjectChatRuntime, input), "chat")))),
      );
    case PROJECTS_V1_ROUTES.listActivity: {
      const visible = visibleProjectIds();
      const allowed = (projectId: string) =>
        visible.has(projectId) && (admin || !shares || shares.readableTasks(member, projectId, capable) === "all");
      return json(
        200,
        projects.listActivity().filter((activity) => allowed(activity.projectId)),
      );
    }
  }
  return "unmatched";
}
