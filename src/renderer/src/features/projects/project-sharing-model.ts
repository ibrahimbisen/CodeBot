import {
  PROJECT_SHARE_LEVELS,
  type ProjectShareChats,
  type ProjectShareEntry,
  type ProjectShareLevel,
  type ProjectShareLimit,
  type ProjectShareMember,
  type ProjectSharing,
  type ProjectSharingExposure,
  projectShareLimitPassed,
  type SetProjectSharingInput,
} from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";

export type ShareLevelChoice = ProjectShareLevel | "none";

export interface SharingDraft {
  everyone: ProjectShareEntry | null;
  members: ProjectShareMember[];
  hidden: Record<string, string[]>;
}

export type SharingWarning =
  | { kind: "takesAway" | "takesAwayEveryone"; count: number; level: ProjectShareLevel }
  | { kind: "takesAwayLevel"; count: number; level: ProjectShareLevel };

export type SavePrompt =
  | { kind: "row"; memberId: string | null; warning: SharingWarning }
  | { kind: "everyoneRemoved" }
  | { kind: "fallsBack"; memberId: string; level: ProjectShareLevel; chats: ProjectShareChats };

export const PICK_NOTHING: ProjectShareChats = { all: false, main: [], tasks: [] };

const RANK: Record<ShareLevelChoice, number> = { none: 0, view: 1, chat: 2, manage: 3 };

export function levelRank(level: ShareLevelChoice): number {
  return RANK[level];
}

export const SHARE_LEVELS: readonly ProjectShareLevel[] = PROJECT_SHARE_LEVELS;

const LEVEL_LABEL = {
  none: "project.sharing.level.none",
  view: "project.sharing.level.view",
  chat: "project.sharing.level.chat",
  manage: "project.sharing.level.manage",
} as const satisfies Record<ShareLevelChoice, AppTextKey>;

const LEVEL_HINT = {
  view: "project.sharing.level.view.hint",
  chat: "project.sharing.level.chat.hint",
  manage: "project.sharing.level.manage.hint",
} as const satisfies Record<ProjectShareLevel, AppTextKey>;

export function levelLabelKey(level: ShareLevelChoice): AppTextKey {
  return LEVEL_LABEL[level];
}

export function levelHintKey(level: ProjectShareLevel): AppTextKey {
  return LEVEL_HINT[level];
}

function copyChats(chats: ProjectShareChats): ProjectShareChats {
  return chats.all ? { all: true } : { all: false, main: [...chats.main], tasks: [...chats.tasks] };
}

function copyEntry(entry: ProjectShareEntry): ProjectShareEntry {
  return { level: entry.level, chats: copyChats(entry.chats) };
}

export function draftOf(sharing: ProjectSharing): SharingDraft {
  return {
    everyone: sharing.everyone ? copyEntry(sharing.everyone) : null,
    members: sharing.members.map((member) => ({ memberId: member.memberId, ...copyEntry(member) })),
    hidden: Object.fromEntries(sharing.started.map((row) => [row.memberId, [...row.hidden]])),
  };
}

export function chatCount(chats: ProjectShareChats): number | null {
  return chats.all ? null : chats.main.length + chats.tasks.length;
}

function sameChats(left: ProjectShareChats, right: ProjectShareChats): boolean {
  if (left.all || right.all) return left.all === right.all;
  const same = (a: readonly string[], b: readonly string[]) => a.length === b.length && a.every((id) => b.includes(id));
  return same(left.main, right.main) && same(left.tasks, right.tasks);
}

function sameEntry(left: ProjectShareEntry | null, right: ProjectShareEntry | null): boolean {
  if (left === null || right === null) return left === right;
  return left.level === right.level && sameChats(left.chats, right.chats);
}

function sameIds(left: readonly string[], right: readonly string[]): boolean {
  return left.length === right.length && left.every((id) => right.includes(id));
}

export function storedEntryOf(sharing: ProjectSharing, memberId: string | null): ProjectShareEntry | null {
  return memberId === null ? sharing.everyone : (sharing.members.find((row) => row.memberId === memberId) ?? null);
}

export function entryOf(draft: SharingDraft, memberId: string | null): ProjectShareEntry | null {
  return memberId === null ? draft.everyone : (draft.members.find((row) => row.memberId === memberId) ?? null);
}

function storedHidden(sharing: ProjectSharing, memberId: string): string[] {
  return sharing.started.find((row) => row.memberId === memberId)?.hidden ?? [];
}

function changedHidden(sharing: ProjectSharing, draft: SharingDraft): string[] {
  return Object.keys(draft.hidden).filter(
    (memberId) => !sameIds(draft.hidden[memberId] ?? [], storedHidden(sharing, memberId)),
  );
}

export function draftIsDirty(sharing: ProjectSharing, draft: SharingDraft): boolean {
  if (!sameEntry(sharing.everyone, draft.everyone)) return true;
  if (sharing.members.length !== draft.members.length) return true;
  for (const member of draft.members) if (!sameEntry(storedEntryOf(sharing, member.memberId), member)) return true;
  return changedHidden(sharing, draft).length > 0;
}

export function draftToInput(sharing: ProjectSharing, draft: SharingDraft, trust: boolean): SetProjectSharingInput {
  const hiddenStarted = changedHidden(sharing, draft).map((memberId) => ({
    memberId,
    hidden: [...(draft.hidden[memberId] ?? [])],
  }));
  return {
    projectId: sharing.projectId,
    revision: sharing.revision,
    everyone: draft.everyone ? copyEntry(draft.everyone) : null,
    members: draft.members.map((member) => ({ memberId: member.memberId, ...copyEntry(member) })),
    ...(hiddenStarted.length > 0 ? { hiddenStarted } : {}),
    ...(trust ? { trustFullAccess: true } : {}),
  };
}

export function limitOf(sharing: ProjectSharing, draft: SharingDraft): ProjectShareLimit | null {
  const input = draftToInput(sharing, draft, false);
  return projectShareLimitPassed(input);
}

export function setEntryLevel(draft: SharingDraft, memberId: string | null, level: ShareLevelChoice): SharingDraft {
  const next = { ...draft, members: draft.members.map((row) => ({ ...row })) };
  if (level === "none") {
    if (memberId === null) next.everyone = null;
    else next.members = next.members.filter((row) => row.memberId !== memberId);
    return next;
  }
  const cover = (chats: ProjectShareChats): ProjectShareChats => (level === "manage" ? { all: true } : chats);
  if (memberId === null) {
    const chats = next.everyone?.chats ?? PICK_NOTHING;
    next.everyone = { level, chats: cover(copyChats(chats)) };
    return next;
  }
  const existing = next.members.find((row) => row.memberId === memberId);
  if (existing) {
    existing.level = level;
    existing.chats = cover(existing.chats);
  } else next.members.push({ memberId, level, chats: cover(copyChats(PICK_NOTHING)) });
  return next;
}

export function setEntryChats(draft: SharingDraft, memberId: string | null, chats: ProjectShareChats): SharingDraft {
  if (memberId === null) {
    return draft.everyone ? { ...draft, everyone: { level: draft.everyone.level, chats: copyChats(chats) } } : draft;
  }
  return {
    ...draft,
    members: draft.members.map((row) => (row.memberId === memberId ? { ...row, chats: copyChats(chats) } : row)),
  };
}

export function removeMember(draft: SharingDraft, memberId: string): SharingDraft {
  return { ...draft, members: draft.members.filter((row) => row.memberId !== memberId) };
}

export function setHidden(draft: SharingDraft, memberId: string, taskIds: readonly string[]): SharingDraft {
  return { ...draft, hidden: { ...draft.hidden, [memberId]: [...taskIds] } };
}

export function warningOf(
  sharing: ProjectSharing,
  entry: ProjectShareEntry,
  memberId: string | null,
): SharingWarning | null {
  const other = sharing.exposure.otherAccess.find((row) => row.memberId === memberId);
  if (!other) return null;
  if (!entry.chats.all)
    return { kind: memberId === null ? "takesAwayEveryone" : "takesAway", count: other.agents, level: entry.level };
  if (levelRank(entry.level) < levelRank(other.highest))
    return { kind: "takesAwayLevel", count: other.agents, level: entry.level };
  return null;
}

export function rowWarning(
  sharing: ProjectSharing,
  draft: SharingDraft,
  memberId: string | null,
): SharingWarning | null {
  const entry = entryOf(draft, memberId);
  if (!entry || sameEntry(storedEntryOf(sharing, memberId), entry)) return null;
  return warningOf(sharing, entry, memberId);
}

export function rebase(before: ProjectSharing, draft: SharingDraft, after: ProjectSharing): SharingDraft {
  const everyone = sameEntry(before.everyone, draft.everyone) ? after.everyone : draft.everyone;
  const ids = new Set([...before.members, ...after.members, ...draft.members].map((row) => row.memberId));
  const members: ProjectShareMember[] = [];
  for (const memberId of ids) {
    const mine = entryOf(draft, memberId);
    const was = storedEntryOf(before, memberId);
    const take = sameEntry(was, mine) ? storedEntryOf(after, memberId) : mine;
    if (take) members.push({ memberId, ...copyEntry(take) });
  }
  const hidden = Object.fromEntries(
    [...new Set([...Object.keys(draft.hidden), ...after.started.map((row) => row.memberId)])].map((memberId) => {
      const mine = draft.hidden[memberId] ?? [];
      return [memberId, sameIds(mine, storedHidden(before, memberId)) ? [...storedHidden(after, memberId)] : mine];
    }),
  );
  return { everyone: everyone ? copyEntry(everyone) : null, members, hidden };
}

function gives(everyone: ProjectShareEntry, own: ProjectShareEntry): boolean {
  return levelRank(everyone.level) > levelRank(own.level) || (everyone.chats.all && !own.chats.all);
}

export function fallsBackOf(
  sharing: ProjectSharing,
  draft: SharingDraft,
  memberId: string,
): { level: ProjectShareLevel; chats: ProjectShareChats } | null {
  const own = storedEntryOf(sharing, memberId);
  if (!own || !draft.everyone) return null;
  return gives(draft.everyone, own) ? { level: draft.everyone.level, chats: draft.everyone.chats } : null;
}

export function savePrompts(sharing: ProjectSharing, draft: SharingDraft): SavePrompt[] {
  const prompts: SavePrompt[] = [];
  const ids: (string | null)[] = [...(draft.everyone ? [null] : []), ...draft.members.map((row) => row.memberId)];
  for (const memberId of ids) {
    const warning = rowWarning(sharing, draft, memberId);
    if (warning) prompts.push({ kind: "row", memberId, warning });
  }
  if (sharing.everyone && !draft.everyone) prompts.push({ kind: "everyoneRemoved" });
  for (const stored of sharing.members) {
    if (draft.members.some((row) => row.memberId === stored.memberId)) continue;
    const back = fallsBackOf(sharing, draft, stored.memberId);
    if (back) prompts.push({ kind: "fallsBack", memberId: stored.memberId, ...back });
  }
  return prompts;
}

export function needsConfirm(sharing: ProjectSharing, draft: SharingDraft): boolean {
  return savePrompts(sharing, draft).length > 0;
}

export function writerIds(draft: SharingDraft): (string | null)[] {
  const ids: (string | null)[] = [];
  if (draft.everyone && draft.everyone.level !== "view") ids.push(null);
  for (const row of draft.members) if (row.level !== "view") ids.push(row.memberId);
  return ids;
}

export function trustNeeded(sharing: ProjectSharing, draft: SharingDraft): (string | null)[] {
  return !sharing.exposure.needsTrust || sharing.trustedFullAccess ? [] : writerIds(draft);
}

export type NoticeKey =
  | AppTextKey
  | "project.sharing.pick.notice.screen"
  | "project.sharing.pick.notice.files"
  | "project.sharing.pick.notice.cost"
  | "project.sharing.pick.notice.autoApprove";

export interface NoticeLine {
  key: NoticeKey;
  warn?: boolean;
  count?: number;
  lock?: boolean;
}

export function noticeLines(exposure: ProjectSharingExposure, level: ProjectShareLevel): NoticeLine[] {
  const lines: NoticeLine[] = [];
  const writes = level !== "view";
  if (exposure.remoteScreenAllMembers) lines.push({ key: "project.sharing.pick.notice.screen", warn: true });
  lines.push(
    { key: "project.sharing.pick.notice.memories" },
    { key: "project.sharing.pick.notice.files" },
    { key: "project.sharing.pick.notice.reports" },
  );
  const open = exposure.unlockedAgents > 0 || exposure.folderLock === "open";
  lines.push({
    key: open
      ? "project.sharing.pick.notice.lockOpen"
      : exposure.folderLock === "strict"
        ? "project.sharing.pick.notice.lockStrict"
        : "project.sharing.pick.notice.lockNormal",
    lock: true,
    ...(open ? { warn: true } : {}),
  });
  if (writes) lines.push({ key: "project.sharing.pick.notice.sessions" });
  lines.push({ key: "project.sharing.pick.notice.history" });
  if (writes) {
    lines.push({ key: "project.sharing.pick.notice.approve" });
    if (exposure.autoApproveAgents > 0)
      lines.push({ key: "project.sharing.pick.notice.autoApprove", count: exposure.autoApproveAgents });
    lines.push(
      { key: "project.sharing.pick.notice.cost" },
      { key: "project.sharing.pick.notice.others" },
      { key: "project.sharing.pick.notice.projects" },
      { key: "project.sharing.pick.notice.tools" },
    );
  }
  lines.push({ key: "project.sharing.pick.notice.channels" }, { key: "project.sharing.pick.notice.sharedFolder" });
  return lines;
}
