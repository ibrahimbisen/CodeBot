import { createSignal } from "solid-js";
import { z } from "zod";

const archivedIdsSchema = z.array(z.string());
const NO_IDS: ReadonlySet<string> = new Set();

export function createArchivedChatIds(storagePrefix: string) {
  const archivedByServer = new Map<string, ReadonlySet<string>>();
  const [archivedRevision, setArchivedRevision] = createSignal(0);
  const storageKey = (serverId: string) => `${storagePrefix}${serverId}`;

  const read = (serverId: string): ReadonlySet<string> => {
    try {
      const parsed = archivedIdsSchema.safeParse(JSON.parse(window.localStorage.getItem(storageKey(serverId)) ?? "[]"));
      return parsed.success && parsed.data.length > 0 ? new Set(parsed.data) : NO_IDS;
    } catch {
      return NO_IDS;
    }
  };

  const ids = (serverId: string): ReadonlySet<string> => {
    archivedRevision();
    const known = archivedByServer.get(serverId);
    if (known) return known;
    const loaded = read(serverId);
    archivedByServer.set(serverId, loaded);
    return loaded;
  };

  const setArchived = (serverId: string, chatId: string, archived: boolean): void => {
    const next = new Set(ids(serverId));
    if (archived) next.add(chatId);
    else next.delete(chatId);
    archivedByServer.set(serverId, next);
    setArchivedRevision((revision) => revision + 1);
    try {
      window.localStorage.setItem(storageKey(serverId), JSON.stringify([...next]));
    } catch {}
  };

  /** The server sent the whole list: it replaces the list of this computer (and its saved copy). */
  const replace = (serverId: string, chatIds: readonly string[]): void => {
    const next = chatIds.length > 0 ? new Set(chatIds) : NO_IDS;
    archivedByServer.set(serverId, next);
    setArchivedRevision((revision) => revision + 1);
    try {
      window.localStorage.setItem(storageKey(serverId), JSON.stringify([...next]));
    } catch {}
  };

  const readStorage = (event: StorageEvent): void => {
    if (event.key !== null && !event.key.startsWith(storagePrefix)) return;
    archivedByServer.clear();
    setArchivedRevision((revision) => revision + 1);
  };

  if (typeof window !== "undefined") {
    window.addEventListener("storage", readStorage);
    import.meta.hot?.dispose(() => {
      window.removeEventListener("storage", readStorage);
    });
  }

  return { ids, setArchived, replace };
}
