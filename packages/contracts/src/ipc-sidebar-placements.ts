import { isDynamicRecord } from "./runtime-values";

/** Where a project or a server folder sits in the sidebar: in which parent, before which section (null: at the end). */
export interface SidebarPlacement {
  parentId: string | null;
  beforeSectionId: string | null;
}

/**
 * The key is a project id, `folder:<section id>` for a server folder that sits in a project, or `chat:<chat id>` for a
 * chat that this person shows in a project: `parentId` is the project section (`project:<id>`), `beforeSectionId` is the
 * chat id that it sits before (null: at the end). A chat place is layout only. Readers ignore keys they do not know.
 */
export type SidebarPlacements = Record<string, SidebarPlacement>;

/** The places that one person keeps on a server. `updatedAt` is null until the first save. */
export interface SidebarPlacementsSnapshot {
  placements: SidebarPlacements;
  updatedAt: string | null;
}

export interface SetSidebarPlacementsInput {
  placements: SidebarPlacements;
}

const PLACEMENT_LIMIT = 2000;
const KEY_LIMIT = 200;

function isKey(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= KEY_LIMIT;
}

function isPlacements(value: unknown): value is SidebarPlacements {
  if (!isDynamicRecord(value)) return false;
  const entries = Object.entries(value);
  return (
    entries.length <= PLACEMENT_LIMIT &&
    entries.every(
      ([key, place]) =>
        isKey(key) &&
        isDynamicRecord(place) &&
        Object.keys(place).length === 2 &&
        (place.parentId === null || isKey(place.parentId)) &&
        (place.beforeSectionId === null || isKey(place.beforeSectionId)),
    )
  );
}

export function isSidebarPlacementsSnapshot(value: unknown): value is SidebarPlacementsSnapshot {
  return (
    isDynamicRecord(value) &&
    isPlacements(value.placements) &&
    (value.updatedAt === null ||
      (typeof value.updatedAt === "string" &&
        value.updatedAt.length > 0 &&
        value.updatedAt.length <= 64 &&
        !Number.isNaN(Date.parse(value.updatedAt))))
  );
}

export function parseSetSidebarPlacementsInput(value: unknown): SetSidebarPlacementsInput {
  if (
    !isDynamicRecord(value) ||
    Object.keys(value).some((key) => key !== "placements") ||
    !isPlacements(value.placements)
  )
    throw new Error("Invalid sidebar places request.");
  return { placements: value.placements };
}
