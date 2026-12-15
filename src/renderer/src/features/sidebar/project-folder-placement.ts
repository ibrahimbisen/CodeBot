import {
  SIDEBAR_PEOPLE_SECTION_ID,
  type SidebarLayoutSnapshot,
  type SidebarSection,
  sidebarFolderParents,
} from "@codebot/contracts/ipc";
import { z } from "zod";

export const projectFolderPlacementsSchema = z.record(
  z.string(),
  z.object({ parentId: z.string().nullable(), beforeSectionId: z.string().nullable() }),
);
export type ProjectFolderPlacements = z.infer<typeof projectFolderPlacementsSchema>;
export type ProjectFolderPlacement = ProjectFolderPlacements[string];

export interface ProjectFolder {
  projectId: string;
  sectionId: string;
  name: string;
}

type FolderLayout = Pick<SidebarLayoutSnapshot, "sections" | "order">;

interface WaitingFolder {
  sectionId: string;
  beforeSectionId: string | null;
}

function insertBefore(order: string[], folder: WaitingFolder): void {
  const index = folder.beforeSectionId === null ? -1 : order.indexOf(folder.beforeSectionId);
  order.splice(index >= 0 ? index : order.length, 0, folder.sectionId);
}

/** The saved place of a server folder that the user put in a project (the server keeps it at the top level). */
export function folderPlacementKey(sectionId: string): string {
  return `folder:${sectionId}`;
}

export function mergeProjectFolders(
  base: SidebarLayoutSnapshot,
  folders: readonly ProjectFolder[],
  placements: ProjectFolderPlacements,
): FolderLayout {
  const serverSectionIds = new Set(base.sections.map((section) => section.id));
  const projectSectionIds = new Set(folders.map((folder) => folder.sectionId));
  const parentOf = (sectionId: string, parentId: string | null | undefined) =>
    parentId && parentId !== sectionId && (serverSectionIds.has(parentId) || projectSectionIds.has(parentId))
      ? parentId
      : null;
  const order = [...base.order];
  const sections: SidebarSection[] = [];
  const unplaced: string[] = [];
  let waiting: WaitingFolder[] = [];
  for (const folder of folders) {
    const placement = placements[folder.projectId];
    const parentId = parentOf(folder.sectionId, placement?.parentId);
    sections.push(
      parentId ? { id: folder.sectionId, name: folder.name, parentId } : { id: folder.sectionId, name: folder.name },
    );
    if (placement) waiting.push({ sectionId: folder.sectionId, beforeSectionId: placement.beforeSectionId });
    else unplaced.push(folder.sectionId);
  }
  const serverSections = base.sections.map((section) => {
    const placement = placements[folderPlacementKey(section.id)];
    const parentId = placement?.parentId;
    if (!placement || !parentId || !projectSectionIds.has(parentId)) return section;
    const at = order.indexOf(section.id);
    if (at >= 0) order.splice(at, 1);
    waiting.push({ sectionId: section.id, beforeSectionId: placement.beforeSectionId });
    return { ...section, parentId };
  });
  order.splice(base.order[0] === SIDEBAR_PEOPLE_SECTION_ID ? 1 : 0, 0, ...unplaced);
  while (waiting.length > 0) {
    const ready = waiting.filter((folder) => folder.beforeSectionId === null || order.includes(folder.beforeSectionId));
    const batch = ready.length > 0 ? ready : waiting.slice(0, 1);
    for (const folder of batch) insertBefore(order, folder);
    waiting = waiting.filter((folder) => !batch.includes(folder));
  }
  return { sections: [...sections, ...serverSections], order };
}

export interface FolderDrop {
  sectionId: string;
  parentId: string | null;
  beforeSectionId: string | null;
}

export interface FolderDropResult {
  serverBeforeSectionId: string | null;
  placements: Map<string, ProjectFolderPlacement>;
}

/**
 * The places after a drop. `localSectionIds` are the folders whose place this computer keeps: the projects and the
 * server folders in a project. The server keeps the place of the other folders.
 */
export function dropFolder(
  merged: FolderLayout,
  localSectionIds: ReadonlySet<string>,
  drop: FolderDrop,
): FolderDropResult {
  const parents = sidebarFolderParents(merged);
  const parentOf = (sectionId: string) => parents.get(sectionId) ?? null;
  const siblingsIn = (parentId: string | null) =>
    merged.order.filter((sectionId) => sectionId !== drop.sectionId && parentOf(sectionId) === parentId);
  const target = siblingsIn(drop.parentId);
  const index = drop.beforeSectionId === null ? -1 : target.indexOf(drop.beforeSectionId);
  const position = index >= 0 ? index : target.length;
  target.splice(position, 0, drop.sectionId);
  const placements = new Map<string, ProjectFolderPlacement>();
  const anchor = (parentId: string | null, siblings: readonly string[]) => {
    siblings.forEach((sectionId, at) => {
      if (localSectionIds.has(sectionId))
        placements.set(sectionId, { parentId, beforeSectionId: siblings[at + 1] ?? null });
    });
  };
  anchor(drop.parentId, target);
  const formerParentId = merged.order.includes(drop.sectionId) ? parentOf(drop.sectionId) : drop.parentId;
  if (formerParentId !== drop.parentId) anchor(formerParentId, siblingsIn(formerParentId));
  const serverBeforeSectionId = target.slice(position + 1).find((sectionId) => !localSectionIds.has(sectionId)) ?? null;
  return { serverBeforeSectionId, placements };
}

export interface FolderNestPlan {
  /** The places to save on this computer, by section id. */
  placements: Map<string, ProjectFolderPlacement>;
  /** The server folders whose saved place in a project is no longer used. */
  removed: string[];
  /** The change to send to the server, if any. */
  server: FolderDrop | null;
}

/**
 * Plans a folder move (`nest`) when the sidebar shows projects. A project can go in a folder or in another project.
 * A server folder can go in a project: the server keeps it at the top level and this computer keeps its place.
 */
export function planFolderNest(
  merged: FolderLayout & { sections: readonly SidebarSection[] },
  projectSectionIds: ReadonlySet<string>,
  drop: FolderDrop,
): FolderNestPlan {
  const folderIdsInProjects = merged.sections.flatMap((section) =>
    !projectSectionIds.has(section.id) && section.parentId && projectSectionIds.has(section.parentId)
      ? [section.id]
      : [],
  );
  const intoProject = drop.parentId !== null && projectSectionIds.has(drop.parentId);
  const local = new Set([...projectSectionIds, ...folderIdsInProjects]);
  if (intoProject) local.add(drop.sectionId);
  else if (!projectSectionIds.has(drop.sectionId)) local.delete(drop.sectionId);
  const placed = dropFolder(merged, local, drop);
  if (projectSectionIds.has(drop.sectionId)) return { placements: placed.placements, removed: [], server: null };
  if (intoProject) {
    const server = folderIdsInProjects.includes(drop.sectionId)
      ? null
      : { sectionId: drop.sectionId, parentId: null, beforeSectionId: null };
    return { placements: placed.placements, removed: [], server };
  }
  return {
    placements: placed.placements,
    removed: [drop.sectionId],
    server: { ...drop, beforeSectionId: placed.serverBeforeSectionId },
  };
}
