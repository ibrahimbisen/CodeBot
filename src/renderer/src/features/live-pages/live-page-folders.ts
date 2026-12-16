import {
  applyLibraryFolderAction,
  EMPTY_LIBRARY_FOLDERS,
  type LibraryFolder,
  type LibraryFolderAction,
  type LibraryFolderContext,
  type LibraryFoldersSnapshot,
  normalizeLibraryFolders,
} from "@codebot/contracts/ipc";
import { createMemo, createSignal, untrack } from "solid-js";
import { z } from "zod";

export const LIVE_PAGE_FOLDER_OWNER = "live-pages";

const LIVE_PAGE_FOLDERS_STORAGE_KEY = "codebot:live-page-folders:v1";

type LivePageFolderStorage = Pick<Storage, "getItem" | "setItem">;

const storedFolderSchema = z.object({
  id: z.string().trim().min(1),
  name: z.string().trim().min(1),
  parentId: z.string().trim().min(1).optional(),
});
const storedFoldersSchema = z.object({
  folders: z.array(storedFolderSchema.nullable().catch(null)).catch([]),
  placement: z.record(z.string().min(1), z.string().min(1)).catch({}),
});
const storedAccountsSchema = z.record(z.string().min(1), storedFoldersSchema.nullable().catch(null));

type StoredAccounts = z.infer<typeof storedAccountsSchema>;

const ownedContext: LibraryFolderContext = {
  agentIds: new Set([LIVE_PAGE_FOLDER_OWNER]),
  fileAgent: () => LIVE_PAGE_FOLDER_OWNER,
};

function readAccounts(storage: LivePageFolderStorage): StoredAccounts {
  try {
    const parsed = storedAccountsSchema.safeParse(JSON.parse(storage.getItem(LIVE_PAGE_FOLDERS_STORAGE_KEY) ?? "{}"));
    return parsed.success ? parsed.data : {};
  } catch {
    return {};
  }
}

function ownedFolder(folder: z.infer<typeof storedFolderSchema>): LibraryFolder {
  const owned = { id: folder.id, agentId: LIVE_PAGE_FOLDER_OWNER, name: folder.name };
  return folder.parentId === undefined ? owned : { ...owned, parentId: folder.parentId };
}

export function readLivePageFolders(
  account: string,
  storage: LivePageFolderStorage = window.localStorage,
): LibraryFoldersSnapshot {
  const stored = readAccounts(storage)[account];
  if (!stored) return EMPTY_LIBRARY_FOLDERS;
  return normalizeLibraryFolders({
    revision: 0,
    folders: stored.folders.flatMap((folder) => (folder ? [ownedFolder(folder)] : [])),
    placement: stored.placement,
  });
}

export function writeLivePageFolders(
  account: string,
  snapshot: LibraryFoldersSnapshot,
  storage: LivePageFolderStorage = window.localStorage,
): void {
  const accounts = readAccounts(storage);
  accounts[account] = {
    folders: snapshot.folders.map(({ id, name, parentId }) =>
      parentId === undefined ? { id, name } : { id, name, parentId },
    ),
    placement: snapshot.placement,
  };
  storage.setItem(LIVE_PAGE_FOLDERS_STORAGE_KEY, JSON.stringify(accounts));
}

/** A folder change with no Cloud Sync account: the folders are kept per account. */
export class LivePageFoldersSignedOut extends Error {}

export interface LivePageFolders {
  snapshot: () => LibraryFoldersSnapshot;
  change: (action: LibraryFolderAction) => boolean;
}

export function createLivePageFolders(
  account: () => string | null,
  onRefused: (error: unknown) => void,
): LivePageFolders {
  const [version, setVersion] = createSignal(0);
  const snapshot = createMemo(() => {
    version();
    const key = account();
    return key === null ? EMPTY_LIBRARY_FOLDERS : readLivePageFolders(key);
  });

  function change(action: LibraryFolderAction): boolean {
    const key = untrack(account);
    if (key === null) {
      onRefused(new LivePageFoldersSignedOut());
      return false;
    }
    try {
      const next = applyLibraryFolderAction(untrack(snapshot), action, ownedContext);
      writeLivePageFolders(key, next);
      setVersion((count) => count + 1);
      return true;
    } catch (error) {
      onRefused(error);
      return false;
    }
  }

  return { snapshot, change };
}
