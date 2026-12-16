import type { SidebarArchiveSnapshot } from "@codebot/contracts/ipc";

type ArchiveListener = (serverId: string | undefined, snapshot: SidebarArchiveSnapshot) => void;

const listeners = new Set<ArchiveListener>();

/** The sidebar listens here for the archive that another device of the same person changed. Returns the stop function. */
export function onArchiveChanged(listener: ArchiveListener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** An event of the server says that the archive of this person changed. `serverId` is unset for the web client. */
export function receiveArchive(serverId: string | undefined, snapshot: SidebarArchiveSnapshot): void {
  for (const listener of listeners) listener(serverId, snapshot);
}
