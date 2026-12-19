import {
  isProjectShareEntry,
  PROJECT_SHARE_LIMIT_ERRORS,
  PROJECT_SHARE_LIMITS,
  type ProjectShareEntry,
  projectShareLimitPassed,
  type SetProjectSharingInput,
} from "@codebot/contracts/ipc";
import { isDynamicRecord, isNumber } from "@codebot/contracts/runtime-values";
import { Effect, Result, Schema, Semaphore } from "effect";
import { isMissingFileError } from "../backend/file-errors";
import { type PreferenceFileFailure, readPreferenceFile, writePreferenceFile } from "./preference-file";

export const PROJECT_SHARES_FILE = "codebot-project-shares-v1.json";

export interface ProjectShareStartedRecord {
  tasks: string[];
  hidden: string[];
}

export interface ProjectShareRecord {
  everyone: ProjectShareEntry | null;
  members: Record<string, ProjectShareEntry>;
  started: Record<string, ProjectShareStartedRecord>;
  trustedFullAccess: boolean;
}

export interface ProjectShareServerState {
  revision: number;
  projects: Record<string, ProjectShareRecord>;
}

/** What exists on the host. The store drops everything that is not in it. */
export interface ProjectShareWorld {
  /** Plain members (not owner, not admin) of the server. */
  memberIds: ReadonlySet<string>;
  /** Project id to the agents and the tasks (threads) of the project. */
  projects: ReadonlyMap<string, { agentIds: ReadonlySet<string>; taskIds: ReadonlySet<string> }>;
}

export class ProjectShareStale extends Schema.TaggedError<ProjectShareStale>()("ProjectShareStale", {}) {}

export class ProjectShareRefused extends Schema.TaggedError<ProjectShareRefused>()("ProjectShareRefused", {
  key: Schema.String,
}) {}

export class ProjectShareDamaged extends Schema.TaggedError<ProjectShareDamaged>()("ProjectShareDamaged", {}) {}

export type ProjectShareFailure = ProjectShareStale | ProjectShareRefused | ProjectShareDamaged | PreferenceFileFailure;

export const EMPTY_PROJECT_SHARE_RECORD: ProjectShareRecord = {
  everyone: null,
  members: {},
  started: {},
  trustedFullAccess: false,
};

const EMPTY_SERVER: ProjectShareServerState = { revision: 0, projects: {} };

function copyEntry(entry: ProjectShareEntry): ProjectShareEntry {
  return {
    level: entry.level,
    chats: entry.chats.all ? { all: true } : { all: false, main: [...entry.chats.main], tasks: [...entry.chats.tasks] },
  };
}

function copyRecord(record: ProjectShareRecord): ProjectShareRecord {
  return {
    everyone: record.everyone ? copyEntry(record.everyone) : null,
    members: Object.fromEntries(Object.entries(record.members).map(([id, entry]) => [id, copyEntry(entry)])),
    started: Object.fromEntries(
      Object.entries(record.started).map(([id, row]) => [id, { tasks: [...row.tasks], hidden: [...row.hidden] }]),
    ),
    trustedFullAccess: record.trustedFullAccess,
  };
}

function copyServer(state: ProjectShareServerState): ProjectShareServerState {
  return {
    revision: state.revision,
    projects: Object.fromEntries(Object.entries(state.projects).map(([id, record]) => [id, copyRecord(record)])),
  };
}

/** The entry that decides for a person: the own entry, else the Everyone entry. The two are never mixed. */
export function decidingEntry(record: ProjectShareRecord | undefined, memberId: string): ProjectShareEntry | null {
  if (!record) return null;
  return Object.hasOwn(record.members, memberId) ? (record.members[memberId] ?? null) : record.everyone;
}

function isStringList(value: unknown, limit: number): value is string[] {
  return Array.isArray(value) && value.length <= limit && value.every((item) => typeof item === "string");
}

function decodeStarted(value: unknown): Record<string, ProjectShareStartedRecord> | null {
  if (!isDynamicRecord(value)) return null;
  const started: Record<string, ProjectShareStartedRecord> = {};
  for (const [memberId, row] of Object.entries(value)) {
    if (
      !isDynamicRecord(row) ||
      !isStringList(row.tasks, PROJECT_SHARE_LIMITS.startedPerMember) ||
      !isStringList(row.hidden, PROJECT_SHARE_LIMITS.startedPerMember)
    )
      return null;
    started[memberId] = { tasks: [...row.tasks], hidden: [...row.hidden] };
  }
  return started;
}

function decodeRecord(value: unknown): ProjectShareRecord | null {
  if (!isDynamicRecord(value) || !isDynamicRecord(value.members)) return null;
  if (value.everyone !== null && !isProjectShareEntry(value.everyone)) return null;
  const members: Record<string, ProjectShareEntry> = {};
  for (const [memberId, entry] of Object.entries(value.members)) {
    if (!isProjectShareEntry(entry)) return null;
    members[memberId] = copyEntry(entry);
  }
  const started = decodeStarted(value.started ?? {});
  if (!started) return null;
  return {
    everyone: value.everyone ? copyEntry(value.everyone) : null,
    members,
    started,
    trustedFullAccess: value.trustedFullAccess === true,
  };
}

function decodeServers(parsed: unknown): Map<string, ProjectShareServerState> | null {
  if (!isDynamicRecord(parsed) || parsed.version !== 1 || !isDynamicRecord(parsed.servers)) return null;
  const servers = new Map<string, ProjectShareServerState>();
  for (const [serverId, value] of Object.entries(parsed.servers)) {
    if (!isDynamicRecord(value) || !isNumber(value.revision) || !isDynamicRecord(value.projects)) return null;
    const projects: Record<string, ProjectShareRecord> = {};
    for (const [projectId, record] of Object.entries(value.projects)) {
      const decoded = decodeRecord(record);
      if (!decoded) return null;
      projects[projectId] = decoded;
    }
    servers.set(serverId, { revision: value.revision, projects });
  }
  return servers;
}

function dropUnknown(
  record: ProjectShareRecord,
  memberIds: ReadonlySet<string>,
  agentIds: ReadonlySet<string>,
  taskIds: ReadonlySet<string>,
): void {
  const clean = (entry: ProjectShareEntry): void => {
    if (entry.chats.all) return;
    entry.chats.main = entry.chats.main.filter((id) => agentIds.has(id));
    entry.chats.tasks = entry.chats.tasks.filter((id) => taskIds.has(id));
  };
  if (record.everyone) clean(record.everyone);
  for (const memberId of Object.keys(record.members)) {
    const entry = record.members[memberId];
    if (!memberIds.has(memberId) || !entry) delete record.members[memberId];
    else clean(entry);
  }
  for (const memberId of Object.keys(record.started)) {
    const row = record.started[memberId];
    if (!memberIds.has(memberId) || !row) {
      delete record.started[memberId];
      continue;
    }
    row.tasks = row.tasks.filter((id) => taskIds.has(id));
    row.hidden = row.hidden.filter((id) => row.tasks.includes(id));
    if (decidingEntry(record, memberId) === null || row.tasks.length === 0) delete record.started[memberId];
  }
}

function prunedServer(state: ProjectShareServerState, world: ProjectShareWorld): ProjectShareServerState {
  const next = copyServer(state);
  for (const projectId of Object.keys(next.projects)) {
    const record = next.projects[projectId];
    const project = world.projects.get(projectId);
    if (!record || !project) {
      delete next.projects[projectId];
      continue;
    }
    dropUnknown(record, world.memberIds, project.agentIds, project.taskIds);
    const empty =
      record.everyone === null &&
      Object.keys(record.members).length === 0 &&
      Object.keys(record.started).length === 0 &&
      !record.trustedFullAccess;
    if (empty) delete next.projects[projectId];
  }
  return next;
}

export type ProjectShareListener = (serverId: string, projectId: string | null) => void;

export class ProjectShareStore {
  readonly #path: string;
  #servers = new Map<string, ProjectShareServerState>();
  #damaged = false;
  #writes = Semaphore.makeUnsafe(1);
  readonly #listeners = new Set<ProjectShareListener>();

  constructor(path: string) {
    this.#path = path;
  }

  /** Reads the file. A file that does not decode closes every plain member and is never written until a `set`. */
  load(): Effect.Effect<boolean> {
    return Effect.gen({ self: this }, function* () {
      const loaded = yield* Effect.result(readPreferenceFile(this.#path, decodeServers));
      if (Result.isSuccess(loaded)) {
        this.#damaged = loaded.success === null;
        if (loaded.success) this.#servers = loaded.success;
        return !this.#damaged;
      }
      if (isMissingFileError(loaded.failure.cause)) return true;
      this.#damaged = true;
      return false;
    });
  }

  get damaged(): boolean {
    return this.#damaged;
  }

  /** The state of one server, or `"damaged"`. Not a copy: callers must not change it. */
  view(serverId: string): ProjectShareServerState | "damaged" {
    return this.#damaged ? "damaged" : (this.#servers.get(serverId) ?? EMPTY_SERVER);
  }

  record(serverId: string, projectId: string): ProjectShareRecord | "damaged" {
    const state = this.view(serverId);
    return state === "damaged" ? "damaged" : (state.projects[projectId] ?? EMPTY_PROJECT_SHARE_RECORD);
  }

  get(serverId: string): ProjectShareServerState {
    return copyServer(this.#damaged ? EMPTY_SERVER : (this.#servers.get(serverId) ?? EMPTY_SERVER));
  }

  subscribe(listener: ProjectShareListener): () => void {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  }

  /** Saves the whole list of a project. `trusted` is the value of the stored trust confirmation after the save. */
  readonly set = Effect.fn("ProjectShareStore.set")(function* (
    this: ProjectShareStore,
    serverId: string,
    input: SetProjectSharingInput,
    world: ProjectShareWorld,
    trusted: boolean,
  ) {
    const failure = projectShareLimitPassed(input);
    if (failure) return yield* new ProjectShareRefused({ key: PROJECT_SHARE_LIMIT_ERRORS[failure] });
    const project = world.projects.get(input.projectId);
    if (!project) return yield* new ProjectShareRefused({ key: "error.project.notFound" });
    const members: Record<string, ProjectShareEntry> = {};
    for (const row of input.members) {
      if (!world.memberIds.has(row.memberId) || Object.hasOwn(members, row.memberId))
        return yield* new ProjectShareRefused({ key: "error.project.sharingUnknownMember" });
      members[row.memberId] = copyEntry({ level: row.level, chats: row.chats });
    }
    const entries = [...(input.everyone ? [input.everyone] : []), ...Object.values(members)];
    for (const entry of entries) {
      if (entry.level === "manage" && !entry.chats.all)
        return yield* new ProjectShareRefused({ key: "error.project.sharingManageNeedsAllChats" });
      if (
        !entry.chats.all &&
        (!entry.chats.main.every((id) => project.agentIds.has(id)) ||
          !entry.chats.tasks.every((id) => project.taskIds.has(id)))
      )
        return yield* new ProjectShareRefused({ key: "error.project.sharingUnknownChat" });
    }
    return yield* this.#replace(
      serverId,
      (current) => {
        if (input.revision !== current.revision) return null;
        const before = current.projects[input.projectId];
        const record: ProjectShareRecord = {
          everyone: input.everyone ? copyEntry(input.everyone) : null,
          members,
          started: before ? copyRecord(before).started : {},
          trustedFullAccess: trusted,
        };
        for (const mark of input.hiddenStarted ?? []) {
          const row = record.started[mark.memberId];
          if (row) row.hidden = mark.hidden.filter((id) => row.tasks.includes(id));
        }
        return { revision: current.revision + 1, projects: { ...current.projects, [input.projectId]: record } };
      },
      world,
      input.projectId,
    );
  }).bind(this);

  /** Removes the own entry of a member. The Everyone entry stays. */
  readonly leave = Effect.fn("ProjectShareStore.leave")(function* (
    this: ProjectShareStore,
    serverId: string,
    projectId: string,
    memberId: string,
    world: ProjectShareWorld,
  ) {
    const own = this.record(serverId, projectId);
    if (own === "damaged" || !Object.hasOwn(own.members, memberId))
      return yield* new ProjectShareRefused({ key: "error.project.sharingNotShared" });
    return yield* this.#replace(
      serverId,
      (current) => {
        const record = current.projects[projectId];
        if (!record || !Object.hasOwn(record.members, memberId)) return null;
        const next = copyRecord(record);
        delete next.members[memberId];
        return { revision: current.revision + 1, projects: { ...current.projects, [projectId]: next } };
      },
      world,
      projectId,
    );
  }).bind(this);

  /**
   * Records a chat that these people started. It never makes or changes an entry and keeps the revision.
   * A person with no deciding entry, or with an entry for all chats, gets no record.
   */
  readonly addStarted = Effect.fn("ProjectShareStore.addStarted")(function* (
    this: ProjectShareStore,
    serverId: string,
    projectId: string,
    memberIds: readonly string[],
    taskId: string,
  ) {
    if (this.#damaged) return yield* new ProjectShareDamaged();
    const current = this.#servers.get(serverId) ?? EMPTY_SERVER;
    const before = current.projects[projectId];
    const targets = memberIds.filter((memberId) => {
      const entry = decidingEntry(before, memberId);
      return entry !== null && !entry.chats.all;
    });
    for (const memberId of targets) {
      const row = before?.started[memberId];
      if (row && !row.tasks.includes(taskId) && row.tasks.length >= PROJECT_SHARE_LIMITS.startedPerMember)
        return yield* new ProjectShareRefused({ key: "error.project.sharingChatLimit" });
    }
    if (targets.length === 0) return;
    yield* this.#replace(
      serverId,
      (state) => {
        const record = state.projects[projectId];
        if (!record) return "unchanged";
        const next = copyRecord(record);
        for (const memberId of targets) {
          const row = next.started[memberId] ?? { tasks: [], hidden: [] };
          if (!row.tasks.includes(taskId)) row.tasks.push(taskId);
          next.started[memberId] = row;
        }
        return { revision: state.revision, projects: { ...state.projects, [projectId]: next } };
      },
      undefined,
      projectId,
    );
  }).bind(this);

  /** Drops what no longer exists. The revision does not change. */
  readonly prune = Effect.fn("ProjectShareStore.prune")(function* (
    this: ProjectShareStore,
    serverId: string,
    world: ProjectShareWorld,
  ) {
    if (this.#damaged) return;
    yield* this.#replace(
      serverId,
      (state) => {
        const next = prunedServer(state, world);
        return JSON.stringify(next) === JSON.stringify(state) ? "unchanged" : next;
      },
      undefined,
      null,
    );
  }).bind(this);

  readonly removeMember = Effect.fn("ProjectShareStore.removeMember")(function* (
    this: ProjectShareStore,
    serverId: string,
    memberId: string,
  ) {
    if (this.#damaged) return;
    yield* this.#replace(
      serverId,
      (state) => {
        const next = copyServer(state);
        let changed = false;
        for (const record of Object.values(next.projects)) {
          if (Object.hasOwn(record.members, memberId)) {
            delete record.members[memberId];
            changed = true;
          }
          if (Object.hasOwn(record.started, memberId)) {
            delete record.started[memberId];
            changed = true;
          }
        }
        return changed ? next : "unchanged";
      },
      undefined,
      null,
    );
  }).bind(this);

  readonly removeProject = Effect.fn("ProjectShareStore.removeProject")(function* (
    this: ProjectShareStore,
    serverId: string,
    projectId: string,
  ) {
    if (this.#damaged) return;
    yield* this.#replace(
      serverId,
      (state) => {
        if (!Object.hasOwn(state.projects, projectId)) return "unchanged";
        const next = copyServer(state);
        delete next.projects[projectId];
        return next;
      },
      undefined,
      projectId,
    );
  }).bind(this);

  #replace(
    serverId: string,
    next: (current: ProjectShareServerState) => ProjectShareServerState | "unchanged" | null,
    world: ProjectShareWorld | undefined,
    projectId: string | null,
  ): Effect.Effect<ProjectShareServerState, ProjectShareFailure> {
    return this.#writes.withPermit(
      Effect.uninterruptible(
        Effect.gen({ self: this }, function* () {
          const current = this.#damaged ? EMPTY_SERVER : (this.#servers.get(serverId) ?? EMPTY_SERVER);
          const replacement = next(current);
          if (!replacement) return yield* new ProjectShareStale();
          if (replacement === "unchanged") return copyServer(current);
          const saved = world ? prunedServer(replacement, world) : replacement;
          const servers = new Map(this.#damaged ? [] : this.#servers);
          servers.set(serverId, saved);
          const file = Object.fromEntries(
            [...servers].map(([id, state]) => [id, { revision: state.revision, projects: state.projects }]),
          );
          yield* writePreferenceFile(this.#path, { version: 1, servers: file });
          this.#servers = servers;
          this.#damaged = false;
          for (const listener of this.#listeners) listener(serverId, projectId);
          return copyServer(saved);
        }),
      ),
    );
  }
}
