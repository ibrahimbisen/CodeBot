import type { SidebarPlacementsSnapshot } from "@codebot/contracts/ipc";

type PlacementsListener = (serverId: string | undefined, snapshot: SidebarPlacementsSnapshot) => void;

const listeners = new Set<PlacementsListener>();

/** The sidebar listens here for places that another device of the same person saved. Returns the stop function. */
export function onPlacementsChanged(listener: PlacementsListener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** An event of the server says that the places of this person changed. `serverId` is unset for the web client. */
export function receivePlacements(serverId: string | undefined, snapshot: SidebarPlacementsSnapshot): void {
  for (const listener of listeners) listener(serverId, snapshot);
}
