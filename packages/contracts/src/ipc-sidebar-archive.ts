import { isIdentifier } from "./ipc-bounded-values";
import { isDynamicRecord, isString } from "./runtime-values";

export const SIDEBAR_ARCHIVE_KINDS = ["agent", "channel"] as const;
export type SidebarArchiveKind = (typeof SIDEBAR_ARCHIVE_KINDS)[number];

/** One archive or unarchive of an agent or a channel. */
export interface SidebarArchiveChange {
  kind: SidebarArchiveKind;
  id: string;
  archived: boolean;
}

export const SIDEBAR_ARCHIVE_LIMIT = 5000;
export const SIDEBAR_ARCHIVE_CHANGE_LIMIT = 500;

/** The agents and channels that one person archived on a server. `updatedAt` is null until the first change. */
export interface SidebarArchiveSnapshot {
  agents: string[];
  channels: string[];
  updatedAt: string | null;
}

export interface SetSidebarArchiveInput {
  changes: SidebarArchiveChange[];
}

function isIdList(value: unknown): value is string[] {
  return Array.isArray(value) && value.length <= SIDEBAR_ARCHIVE_LIMIT && value.every(isIdentifier);
}

function isUpdatedAt(value: unknown): value is string | null {
  return (
    value === null || (isString(value) && value.length > 0 && value.length <= 64 && !Number.isNaN(Date.parse(value)))
  );
}

export function isSidebarArchiveSnapshot(value: unknown): value is SidebarArchiveSnapshot {
  return (
    isDynamicRecord(value) &&
    Object.keys(value).length === 3 &&
    isIdList(value.agents) &&
    isIdList(value.channels) &&
    isUpdatedAt(value.updatedAt)
  );
}

function isChange(value: unknown): value is SidebarArchiveChange {
  return (
    isDynamicRecord(value) &&
    Object.keys(value).length === 3 &&
    SIDEBAR_ARCHIVE_KINDS.some((kind) => kind === value.kind) &&
    isIdentifier(value.id) &&
    typeof value.archived === "boolean"
  );
}

export function parseSetSidebarArchiveInput(value: unknown): SetSidebarArchiveInput {
  if (
    !isDynamicRecord(value) ||
    Object.keys(value).some((key) => key !== "changes") ||
    !Array.isArray(value.changes) ||
    value.changes.length > SIDEBAR_ARCHIVE_CHANGE_LIMIT ||
    !value.changes.every(isChange)
  )
    throw new Error("Invalid sidebar archive request.");
  return { changes: value.changes };
}
