import {
  type AgentAccessLevel,
  type AgentSummary,
  agentAccessRank,
  canAdministerServer,
  type ListProjectShareChatsInput,
  PROJECT_SHARE_LIMITS,
  type ProjectShareChat,
  type ProjectShareChatsPage,
  type ProjectShareEntry,
  type ProjectShareLevel,
  type ProjectSharing,
  type ProjectSharingExposure,
  type ProjectSharingOperations,
  type ProjectSummary,
  type ServerAuditChange,
  type ServerAuditName,
  type SetProjectSharingInput,
  type TeamMemberSummary,
  type TeamRole,
} from "@codebot/contracts/ipc";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import type { ProjectsWireEvent } from "@codebot/contracts/team-protocol/projects-v1";
import { sourceText } from "@codebot/i18n/source";
import { createCodeBotLogger, toLogValue } from "@codebot/logging";
import { Effect, Result } from "effect";
import type { ProjectOperations } from "../backend/projects/project-operations";
import { type AgentAccessStore, agentAccessLevel } from "./agent-access-store";
import {
  decidingEntry,
  EMPTY_PROJECT_SHARE_RECORD,
  type ProjectShareFailure,
  type ProjectShareRecord,
  ProjectShareRefused,
  type ProjectShareServerState,
  ProjectShareStale,
  type ProjectShareStore,
  type ProjectShareWorld,
} from "./project-share-store";

const logger = createCodeBotLogger("project-sharing");

const SHARING_KEYS = [
  "error.project.notFound",
  "error.project.sharingOwnerOnly",
  "error.project.sharingStale",
  "error.project.sharingNeedsTrust",
  "error.project.sharingUnknownMember",
  "error.project.sharingUnknownChat",
  "error.project.sharingManageNeedsAllChats",
  "error.project.sharingNotShared",
  "error.project.chatNotShared",
  "error.project.sharingLimit",
  "error.project.sharingEntryChatLimit",
  "error.project.sharingProjectChatLimit",
  "error.project.sharingChatLimit",
  "error.project.cursorInvalid",
  "error.project.remoteFailed",
] as const;
export type SharingTextKey = (typeof SHARING_KEYS)[number];

function sharingKey(key: string): SharingTextKey | null {
  return SHARING_KEYS.find((candidate) => candidate === key) ?? null;
}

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

export class ProjectSharingError extends Error {
  readonly status: number;
  readonly key: SharingTextKey;
  constructor(status: number, key: SharingTextKey) {
    const limit =
      key === "error.project.sharingLimit"
        ? PROJECT_SHARE_LIMITS.members
        : key === "error.project.sharingEntryChatLimit"
          ? PROJECT_SHARE_LIMITS.chatsPerEntry
          : PROJECT_SHARE_LIMITS.chatsPerProject;
    super(
      key === "error.project.sharingLimit" ||
        key === "error.project.sharingEntryChatLimit" ||
        key === "error.project.sharingProjectChatLimit"
        ? sourceText(key, { limit: String(limit) })
        : sourceText(key),
    );
    this.status = status;
    this.key = key;
  }
}

export interface ProjectSharingMembers {
  getIdentity(): { serverId: string } | null;
  listMembers(): readonly TeamMemberSummary[];
}

export interface ProjectSharingOptions {
  store: ProjectShareStore;
  projects: Pick<ProjectOperations, "list" | "find" | "subscribe" | "chatRefs">;
  team: ProjectSharingMembers;
  agentAccess: Pick<AgentAccessStore, "levels">;
  agents: () => readonly Pick<AgentSummary, "id" | "access">[];
  isLockEnforced: (agentId: string) => boolean;
  autoApprove: (agentId: string) => boolean;
  remoteScreenAllMembers: () => boolean;
  audit?: (serverId: string, actor: ServerAuditName | null, changes: ServerAuditChange[]) => Effect.Effect<void>;
}

export interface ProjectSharingEvent {
  projectId: string;
  /** The members who saw the project before or see it after the change. `null`: every member who sees it now. */
  audience: ReadonlySet<string> | null;
}

export interface SharingActor {
  id: string;
  role: TeamRole;
}

function levelRank(level: AgentAccessLevel): number {
  return agentAccessRank(level);
}

function entryChatsKind(entry: ProjectShareEntry | null): "all" | "picked" {
  return entry === null || entry.chats.all ? "all" : "picked";
}

/** Everything about project sharing that needs the host: the store, the project index, the members. */
export class ProjectSharingHost {
  readonly #options: ProjectSharingOptions;
  #index: ProjectIndex;
  readonly #listeners = new Set<(event: ProjectSharingEvent) => void>();
  readonly #stops: Array<() => void> = [];

  constructor(options: ProjectSharingOptions) {
    this.#options = options;
    this.#index = this.#buildIndex();
    this.#stops.push(
      options.projects.subscribe((event) => {
        if (event.type === "projects-changed") this.#index = this.#buildIndex();
      }),
      options.store.subscribe((_serverId, projectId) => {
        if (projectId !== null) this.#emit({ projectId, audience: null });
      }),
    );
  }

  stop(): void {
    for (const stop of this.#stops.splice(0)) stop();
  }

  subscribe(listener: (event: ProjectSharingEvent) => void): () => void {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  }

  #emit(event: ProjectSharingEvent): void {
    for (const listener of this.#listeners) listener(event);
  }

  #buildIndex(): ProjectIndex {
    const byAgent = new Map<string, string>();
    const projects = new Map<string, ProjectIndexEntry>();
    for (const project of this.#options.projects.list()) {
      projects.set(project.id, { ownerId: project.ownerId, archived: project.archivedAt !== null });
      for (const agentId of project.agentIds) byAgent.set(agentId, project.id);
    }
    return { projectOfAgent: (agentId) => byAgent.get(agentId), project: (projectId) => projects.get(projectId) };
  }

  /** Whether any project of this server has a share or a started chat. */
  hasShares(): boolean {
    const serverId = this.serverId;
    if (serverId === undefined) return false;
    const state = this.#options.store.view(serverId);
    return state === "damaged" || Object.keys(state.projects).length > 0;
  }

  get serverId(): string | undefined {
    return this.#options.team.getIdentity()?.serverId;
  }

  /** The level and the chat scope of a member on an agent. `agentAccess` is the answer of the agent access store. */
  effective(member: SharingActor, agentId: string, agentAccess: () => AgentAccessLevel, capability: boolean) {
    const serverId = this.serverId;
    const known = this.#options.team.listMembers().find((candidate) => candidate.id === member.id);
    return effectiveAccess({
      member: known?.disabled ? null : member,
      agentId,
      index: serverId === undefined ? null : this.#index,
      shares: serverId === undefined ? "damaged" : this.#options.store.view(serverId),
      agentAccess,
      capability,
    });
  }

  /** The access of a member to a project. */
  access(member: SharingActor, projectId: string, capability: boolean): ProjectAccess {
    const project = this.#index.project(projectId);
    const serverId = this.serverId;
    if (!project || serverId === undefined)
      return { level: canAdministerServer(member.role) ? "owner" : null, chats: "all" };
    return projectAccess(member, project, projectId, this.#options.store.view(serverId), capability);
  }

  /** The chat scope of a member on one agent of a project. */
  scopeOf(member: SharingActor, agentId: string, capability: boolean): ChatScope {
    return this.effective(member, agentId, () => "none", capability).scope;
  }

  /** A chat filter for the project service: the member sees the project of the agent and reads the chat. */
  readableChats(member: SharingActor, capability: boolean): (agentId: string, taskId: string) => boolean {
    const scopes = new Map<string, ChatScope>();
    return (agentId, taskId) => {
      let scope = scopes.get(agentId);
      if (!scope) {
        const projectId = this.#index.projectOfAgent(agentId);
        scope =
          projectId !== undefined && this.sees(member, projectId, capability)
            ? this.scopeOf(member, agentId, capability)
            : { kind: "none" };
        scopes.set(agentId, scope);
      }
      return canReadChat(scope, { taskId });
    };
  }

  /** The member may do `need` on the project that holds this agent. */
  canOnAgentProject(member: SharingActor, agentId: string, need: ProjectNeed, capability: boolean): boolean {
    const projectId = this.#index.projectOfAgent(agentId);
    return projectId !== undefined && this.can(member, projectId, need, capability);
  }

  /** The member may do `need` on the project. A sharee needs the capability. */
  can(member: SharingActor, projectId: string, need: ProjectNeed, capability: boolean): boolean {
    const access = this.access(member, projectId, capability);
    return (access.level === "owner" || capability) && satisfies(access, need);
  }

  #name(memberId: string): string | null {
    const member = this.#options.team.listMembers().find((candidate) => candidate.id === memberId);
    return member ? (member.name ?? member.username) : null;
  }

  /** The projects that a member sees, each with the `sharing` part, for a client that sent the capability. */
  listFor(member: SharingActor, capability: boolean): ProjectSummary[] {
    const serverId = this.serverId;
    const view = serverId === undefined ? "damaged" : this.#options.store.view(serverId);
    return this.#options.projects.list().flatMap((project) => {
      const access = projectAccess(
        member,
        { ownerId: project.ownerId, archived: project.archivedAt !== null },
        project.id,
        view,
        capability,
      );
      if (access.level === null || (access.level !== "owner" && !capability)) return [];
      if (!capability) return [project];
      const record = view === "damaged" ? undefined : view.projects[project.id];
      const shared = record !== undefined && (record.everyone !== null || Object.keys(record.members).length > 0);
      return [
        {
          ...project,
          sharing: {
            myLevel: access.level,
            shared,
            chats: access.chats,
            ownerName: project.ownerId === null ? null : this.#name(project.ownerId),
          },
        },
      ];
    });
  }

  /** The member sees the project: the owner always, a sharee only with the capability. */
  sees(member: SharingActor, projectId: string, capability: boolean): boolean {
    const access = this.access(member, projectId, capability);
    return access.level === "owner" || (access.level !== null && capability);
  }

  /** The chats of one project that a member can read: `"all"`, or the ids of the readable tasks. */
  readableTasks(member: SharingActor, projectId: string, capability: boolean): "all" | ReadonlySet<string> | null {
    const access = this.access(member, projectId, capability);
    if (access.level === null) return null;
    if (access.chats === "all") return "all";
    const project = this.#options.projects.find(projectId);
    const tasks = new Set<string>();
    for (const agentId of project?.agentIds ?? []) {
      const scope = this.scopeOf(member, agentId, capability);
      if (scope.kind === "scoped") for (const taskId of scope.tasks) tasks.add(taskId);
    }
    return tasks;
  }

  /** What one member may be told of a project event. `null`: nothing. */
  projectEventFor(event: ProjectsWireEvent, member: SharingActor, capability: boolean): ProjectsWireEvent | null {
    if (event.type === "projects-changed") return { ...event, projects: this.listFor(member, capability) };
    if (event.type === "project-chats-changed") {
      if (!this.sees(member, event.projectId, capability)) return null;
      const readable = this.readableTasks(member, event.projectId, capability);
      if (readable === null) return null;
      if (readable === "all") return event;
      const open = this.readableChats(member, capability);
      const chats = event.chats.filter((chat) => open(chat.agentId, chat.taskId));
      const removedTaskIds = event.removedTaskIds.filter((taskId) => readable.has(taskId));
      return chats.length + removedTaskIds.length === 0 ? null : { ...event, chats, removedTaskIds };
    }
    const activity = event.activity.filter(
      (entry) =>
        this.sees(member, entry.projectId, capability) &&
        this.readableTasks(member, entry.projectId, capability) === "all",
    );
    return { ...event, activity };
  }

  /** The members who see a project, as the shares say now. Owner and admins are not listed. */
  viewersOf(projectId: string): Set<string> {
    const serverId = this.serverId;
    const project = this.#index.project(projectId);
    const viewers = new Set<string>();
    if (project?.ownerId) viewers.add(project.ownerId);
    const record = serverId === undefined ? "damaged" : this.#options.store.record(serverId, projectId);
    if (record === "damaged") return viewers;
    for (const member of this.#options.team.listMembers()) {
      if (member.role === "member" && !member.disabled && decidingEntry(record, member.id) !== null)
        viewers.add(member.id);
    }
    return viewers;
  }

  /** What exists on the host, for the store. */
  world(): ProjectShareWorld {
    const projects = new Map<string, { agentIds: ReadonlySet<string>; taskIds: ReadonlySet<string> }>();
    for (const project of this.#options.projects.list())
      projects.set(project.id, {
        agentIds: new Set(project.agentIds),
        taskIds: new Set(this.#options.projects.chatRefs(project.id).map((chat) => chat.taskId)),
      });
    return {
      projects,
      memberIds: new Set(
        this.#options.team
          .listMembers()
          .filter((member) => member.role === "member")
          .map((member) => member.id),
      ),
    };
  }

  /** Drops what no longer exists. Runs at start-up and when members or projects go. */
  prune(): Effect.Effect<void> {
    const serverId = this.serverId;
    if (serverId === undefined) return Effect.void;
    return Effect.suspend(() => this.#options.store.prune(serverId, this.world())).pipe(
      Effect.catch((error) =>
        Effect.sync(() => logger.warn("The project shares did not clean up.", toLogValue(error))),
      ),
    );
  }

  removeMember(memberId: string): Effect.Effect<void> {
    const serverId = this.serverId;
    if (serverId === undefined) return Effect.void;
    return this.#options.store
      .removeMember(serverId, memberId)
      .pipe(
        Effect.catch((error) =>
          Effect.sync(() => logger.warn("The shares of a removed member did not clean up.", toLogValue(error))),
        ),
      );
  }

  removeProject(projectId: string): Effect.Effect<void> {
    const serverId = this.serverId;
    if (serverId === undefined) return Effect.void;
    return this.#options.store
      .removeProject(serverId, projectId)
      .pipe(
        Effect.catch((error) =>
          Effect.sync(() => logger.warn("The shares of a deleted project did not clean up.", toLogValue(error))),
        ),
      );
  }

  #requireOwner(actor: SharingActor, projectId: string): ProjectSummary {
    const project = this.#options.projects.find(projectId);
    if (!project) throw new ProjectSharingError(400, "error.project.notFound");
    if (!canAdministerServer(actor.role) && project.ownerId !== actor.id)
      throw new ProjectSharingError(403, "error.project.sharingOwnerOnly");
    return project;
  }

  #refusal(failure: ProjectShareFailure): ProjectSharingError {
    if (failure instanceof ProjectShareStale) return new ProjectSharingError(409, "error.project.sharingStale");
    if (failure instanceof ProjectShareRefused) {
      const key = failure.key;
      const known = sharingKey(key);
      if (known) return new ProjectSharingError(400, known);
    }
    logger.warn("The project shares did not save.", toLogValue(failure));
    return new ProjectSharingError(500, "error.project.remoteFailed");
  }

  #exposure(project: ProjectSummary): ProjectSharingExposure {
    const agents = this.#options.agents().filter((agent) => project.agentIds.includes(agent.id));
    const serverId = this.serverId;
    const levels = serverId === undefined ? "closed" : this.#options.agentAccess.levels(serverId);
    const other: ProjectSharingExposure["otherAccess"] = [];
    const tally = (memberId: string | null, level: (agentId: string) => AgentAccessLevel) => {
      let count = 0;
      let highest: AgentAccessLevel = "none";
      for (const agent of agents) {
        const value = level(agent.id);
        if (value === "none") continue;
        count += 1;
        if (levelRank(value) > levelRank(highest)) highest = value;
      }
      if (count > 0 && highest !== "none") other.push({ memberId, agents: count, highest });
    };
    if (levels !== "closed") tally(null, (agentId) => levels.everyone[agentId] ?? "none");
    for (const member of this.#options.team.listMembers())
      if (member.role === "member" && member.id !== project.ownerId)
        tally(member.id, (agentId) => agentAccessLevel(levels, member, agentId));
    const unlocked = agents.filter((agent) => !this.#options.isLockEnforced(agent.id)).length;
    return {
      folderLock: project.accessLevel,
      unlockedAgents: unlocked,
      autoApproveAgents: agents.filter((agent) => this.#options.autoApprove(agent.id)).length,
      needsTrust: project.accessLevel === "open" || unlocked > 0,
      remoteScreenAllMembers: this.#options.remoteScreenAllMembers(),
      otherAccess: other,
    };
  }

  #view(project: ProjectSummary): ProjectSharing {
    const serverId = this.serverId;
    const state = serverId === undefined ? "damaged" : this.#options.store.view(serverId);
    if (state === "damaged" || serverId === undefined)
      return {
        projectId: project.id,
        revision: 0,
        damaged: true,
        everyone: null,
        members: [],
        started: [],
        trustedFullAccess: false,
        exposure: this.#exposure(project),
      };
    const record = state.projects[project.id] ?? EMPTY_PROJECT_SHARE_RECORD;
    return {
      projectId: project.id,
      revision: state.revision,
      everyone: record.everyone,
      members: Object.entries(record.members).map(([memberId, entry]) => ({ memberId, ...entry })),
      started: Object.entries(record.started).map(([memberId, row]) => ({
        memberId,
        tasks: [...row.tasks],
        hidden: [...row.hidden],
      })),
      trustedFullAccess: record.trustedFullAccess,
      exposure: this.#exposure(project),
    };
  }

  getSharing(actor: SharingActor, projectId: string): ProjectSharing {
    return this.#view(this.#requireOwner(actor, projectId));
  }

  async setSharing(actor: SharingActor, input: SetProjectSharingInput): Promise<ProjectSharing> {
    const project = this.#requireOwner(actor, input.projectId);
    const serverId = this.serverId;
    if (serverId === undefined) throw new ProjectSharingError(400, "error.project.notFound");
    const exposure = this.#exposure(project);
    const entries = [...(input.everyone ? [input.everyone] : []), ...input.members];
    const risky = entries.some((entry) => entry.level !== "view");
    const before = this.#options.store.get(serverId).projects[input.projectId] ?? EMPTY_PROJECT_SHARE_RECORD;
    const confirmed = input.trustFullAccess === true;
    if (risky && exposure.needsTrust && !confirmed && !before.trustedFullAccess)
      throw new ProjectSharingError(400, "error.project.sharingNeedsTrust");
    const trusted = risky && exposure.needsTrust ? confirmed || before.trustedFullAccess : false;
    const audience = this.viewersOf(input.projectId);
    const saved = await Effect.runPromise(
      Effect.result(this.#options.store.set(serverId, input, this.world(), trusted)),
    );
    if (Result.isFailure(saved)) throw this.#refusal(saved.failure);
    for (const memberId of this.viewersOf(input.projectId)) audience.add(memberId);
    this.#emit({ projectId: input.projectId, audience });
    await this.#audit(serverId, actor, project, before, trusted);
    return this.#view(project);
  }

  async #audit(
    serverId: string,
    actor: SharingActor,
    project: ProjectSummary,
    before: ProjectShareRecord,
    trusted: boolean,
  ): Promise<void> {
    const audit = this.#options.audit;
    if (!audit) return;
    const after = this.#options.store.get(serverId).projects[project.id] ?? EMPTY_PROJECT_SHARE_RECORD;
    const projectName: ServerAuditName = { id: project.id, name: project.name.slice(0, 200) };
    const person = (memberId: string | null): ServerAuditName | null =>
      memberId === null ? null : { id: memberId, name: (this.#name(memberId) ?? memberId).slice(0, 200) };
    const changes: ServerAuditChange[] = [];
    const rows: [string | null, ProjectShareEntry | null, ProjectShareEntry | null][] = [
      [null, before.everyone, after.everyone],
      ...[...new Set([...Object.keys(before.members), ...Object.keys(after.members)])].map(
        (memberId): [string, ProjectShareEntry | null, ProjectShareEntry | null] => [
          memberId,
          before.members[memberId] ?? null,
          after.members[memberId] ?? null,
        ],
      ),
    ];
    for (const [memberId, was, now] of rows) {
      const member = person(memberId);
      if (!was && now)
        changes.push({
          kind: "project-shared",
          project: projectName,
          member,
          level: now.level,
          chats: entryChatsKind(now),
        });
      else if (was && !now) changes.push({ kind: "project-unshared", project: projectName, member });
      else if (was && now) {
        if (was.level !== now.level)
          changes.push({ kind: "project-share-level", project: projectName, member, from: was.level, to: now.level });
        const count = (entry: ProjectShareEntry) =>
          entry.chats.all ? [] : [...entry.chats.main, ...entry.chats.tasks];
        const wasChats = new Set(count(was));
        const nowChats = new Set(count(now));
        const added = [...nowChats].filter((id) => !wasChats.has(id)).length;
        const removed = [...wasChats].filter((id) => !nowChats.has(id)).length;
        if (was.chats.all !== now.chats.all || added > 0 || removed > 0)
          changes.push({
            kind: "project-share-chats",
            project: projectName,
            member,
            chats: entryChatsKind(now),
            added,
            removed,
          });
      }
    }
    if (trusted && !before.trustedFullAccess) changes.push({ kind: "project-trust", project: projectName });
    await Effect.runPromise(audit(serverId, person(actor.id), changes));
  }

  listShareChats(actor: SharingActor, input: ListProjectShareChatsInput): ProjectShareChatsPage {
    const project = this.#requireOwner(actor, input.projectId);
    const serverId = this.serverId;
    const record =
      serverId === undefined ? EMPTY_PROJECT_SHARE_RECORD : this.#options.store.record(serverId, project.id);
    const started = record === "damaged" ? {} : record.started;
    const refs = this.#options.projects.chatRefs(project.id);
    const rows: ProjectShareChat[] = [];
    for (const agentId of project.agentIds) {
      rows.push({ agentId, taskId: null, title: "", updatedAt: null, archived: false, origin: "main", startedBy: [] });
      const threads = refs
        .filter((chat) => chat.agentId === agentId)
        .sort(
          (left, right) =>
            Number(left.archived) - Number(right.archived) || right.updatedAt.localeCompare(left.updatedAt),
        );
      for (const chat of threads)
        rows.push({
          agentId,
          taskId: chat.taskId,
          title: chat.title,
          updatedAt: chat.updatedAt,
          archived: chat.archived,
          origin: chat.origin,
          startedBy: Object.entries(started).flatMap(([memberId, row]) =>
            row.tasks.includes(chat.taskId) ? [memberId] : [],
          ),
        });
    }
    const offset = input.cursor === undefined ? 0 : decodeOffset(input.cursor);
    const page = rows.slice(offset, offset + PROJECT_SHARE_LIMITS.chatsPage);
    const next = offset + page.length;
    return {
      chats: page,
      nextCursor:
        next < rows.length ? Buffer.from(JSON.stringify({ offset: next }), "utf8").toString("base64url") : null,
      total: rows.length,
    };
  }

  async leave(actor: SharingActor, projectId: string): Promise<void> {
    const serverId = this.serverId;
    const project = this.#options.projects.find(projectId);
    if (serverId === undefined || !project) throw new ProjectSharingError(400, "error.project.sharingNotShared");
    const audience = this.viewersOf(projectId);
    const left = await Effect.runPromise(
      Effect.result(this.#options.store.leave(serverId, projectId, actor.id, this.world())),
    );
    if (Result.isFailure(left)) throw this.#refusal(left.failure);
    this.#emit({ projectId, audience });
    const audit = this.#options.audit;
    if (audit) {
      const name = this.#name(actor.id) ?? actor.id;
      await Effect.runPromise(
        audit(serverId, { id: actor.id, name }, [
          {
            kind: "project-left",
            project: { id: project.id, name: project.name.slice(0, 200) },
            member: { id: actor.id, name: name.slice(0, 200) },
          },
        ]),
      );
    }
  }

  /** Refuses at once when the person already started too many chats. Call it before the thread is made. */
  requireRoomToStart(member: SharingActor, projectId: string, capability: boolean): void {
    const serverId = this.serverId;
    if (serverId === undefined) return;
    const record = this.#options.store.record(serverId, projectId);
    if (record === "damaged") return;
    const count = record.started[member.id]?.tasks.length ?? 0;
    if (count >= PROJECT_SHARE_LIMITS.startedPerMember && this.access(member, projectId, capability).chats === "picked")
      throw new ProjectSharingError(400, "error.project.sharingChatLimit");
  }

  /** Records a chat that a sharee started, when a picked entry limits that person. It changes no entry. */
  recordStarted(member: SharingActor, projectId: string, taskId: string): Effect.Effect<void> {
    const serverId = this.serverId;
    if (serverId === undefined || canAdministerServer(member.role)) return Effect.void;
    return this.#options.store
      .addStarted(serverId, projectId, [member.id], taskId)
      .pipe(Effect.catch((error) => Effect.sync(() => logger.warn("A started chat did not save.", toLogValue(error)))));
  }
}

function decodeOffset(cursor: string): number {
  try {
    const parsed = JSON.parse(Buffer.from(cursor, "base64url").toString("utf8"));
    if (
      isDynamicRecord(parsed) &&
      typeof parsed.offset === "number" &&
      Number.isSafeInteger(parsed.offset) &&
      parsed.offset >= 0
    )
      return parsed.offset;
  } catch {}
  throw new ProjectSharingError(400, "error.project.cursorInvalid");
}

/** Project sharing for the person at the host computer. That person acts as the server owner. */
export class LocalProjectSharing implements ProjectSharingOperations {
  readonly #host: ProjectSharingHost;
  readonly #actor: () => SharingActor;

  constructor(host: ProjectSharingHost, actor: () => SharingActor) {
    this.#host = host;
    this.#actor = actor;
  }

  getSharing(projectId: string): Promise<ProjectSharing> {
    return Promise.resolve().then(() => this.#host.getSharing(this.#actor(), projectId));
  }

  setSharing(input: SetProjectSharingInput): Promise<ProjectSharing> {
    return this.#host.setSharing(this.#actor(), input);
  }

  listShareChats(input: ListProjectShareChatsInput): Promise<ProjectShareChatsPage> {
    return Promise.resolve().then(() => this.#host.listShareChats(this.#actor(), input));
  }

  leave(projectId: string): Promise<void> {
    return this.#host.leave(this.#actor(), projectId);
  }
}
