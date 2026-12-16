import type { SidebarPlacementsSnapshot } from "@codebot/contracts/ipc";
import type { ProjectFolderPlacements } from "./project-folder-placement";

export interface PlacementServer {
  read: () => Promise<SidebarPlacementsSnapshot>;
  write: (placements: ProjectFolderPlacements) => Promise<SidebarPlacementsSnapshot>;
}

/**
 * The places of this person on the server. The server keeps them per person. A server that has no places yet (never
 * saved) gets the places that were saved on this computer, once. After that the server wins.
 */
export async function loadPlacements(
  server: PlacementServer,
  local: ProjectFolderPlacements,
): Promise<ProjectFolderPlacements> {
  const saved = await server.read();
  if (saved.updatedAt !== null || Object.keys(local).length === 0) return saved.placements;
  return (await server.write(local)).placements;
}
