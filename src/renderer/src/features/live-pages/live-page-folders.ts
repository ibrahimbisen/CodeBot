import {
  applyLibraryFolderAction,
  EMPTY_LIBRARY_FOLDERS,
  type LibraryFolder,
  type LibraryFolderAction,
  type LibraryFolderContext,
  type LibraryFoldersSnapshot,
  type LivePageFoldersFile,
  type LivePageFoldersSave,
  normalizeLibraryFolders,
} from "@codebot/contracts/ipc";
import { createEffect, createSignal, onSettled, untrack } from "solid-js";
import { z } from "zod";

export const LIVE_PAGE_FOLDER_OWNER = "live-pages";

const LIVE_PAGE_FOLDERS_POLL_MS = 10_000;

const LIVE_PAGE_FOLDERS_STORAGE_KEY = "codebot:live-page-folders:v1";

type LivePageFolderStorage = Pick<Storage, "getItem" | "setItem">;

export interface LivePageFoldersPort {
  folders: () => Promise<LivePageFoldersFile>;
  saveFolders: (input: LivePageFoldersSave) => Promise<LivePageFoldersFile>;
}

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

type StoredFolders = z.infer<typeof storedFoldersSchema>;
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

function snapshotOf(stored: StoredFolders): LibraryFoldersSnapshot {
  return normalizeLibraryFolders({
    revision: 0,
    folders: stored.folders.flatMap((folder) => (folder ? [ownedFolder(folder)] : [])),
    placement: stored.placement,
  });
}

function storedOf(snapshot: LibraryFoldersSnapshot): StoredFolders {
  return {
    folders: snapshot.folders.map(({ id, name, parentId }) =>
      parentId === undefined ? { id, name } : { id, name, parentId },
    ),
    placement: snapshot.placement,
  };
}

function isEmpty(snapshot: LibraryFoldersSnapshot): boolean {
  return snapshot.folders.length === 0 && Object.keys(snapshot.placement).length === 0;
}

export function parseLivePageFoldersText(text: string): LibraryFoldersSnapshot {
  const parsed = storedFoldersSchema.safeParse(JSON.parse(text));
  if (!parsed.success) throw new Error("Invalid Live Pages folders.");
  return snapshotOf(parsed.data);
}

export function livePageFoldersText(snapshot: LibraryFoldersSnapshot): string {
  return JSON.stringify({ version: 1, ...storedOf(snapshot) });
}

export function readLivePageFolders(
  account: string,
  storage: LivePageFolderStorage = window.localStorage,
): LibraryFoldersSnapshot {
  const stored = readAccounts(storage)[account];
  return stored ? snapshotOf(stored) : EMPTY_LIBRARY_FOLDERS;
}

export function writeLivePageFolders(
  account: string,
  snapshot: LibraryFoldersSnapshot,
  storage: LivePageFolderStorage = window.localStorage,
): void {
  const accounts = readAccounts(storage);
  accounts[account] = storedOf(snapshot);
  storage.setItem(LIVE_PAGE_FOLDERS_STORAGE_KEY, JSON.stringify(accounts));
}

export class LivePageFoldersSignedOut extends Error {}

export interface LivePageFolders {
  snapshot: () => LibraryFoldersSnapshot;
  change: (action: LibraryFolderAction) => boolean;
}

interface ServerCopy {
  snapshot: LibraryFoldersSnapshot;
  etag: string | null;
}

export function createLivePageFolders(
  account: () => string | null,
  port: LivePageFoldersPort,
  onRefused: (error: unknown) => void,
): LivePageFolders {
  const [snapshot, setSnapshot] = createSignal<LibraryFoldersSnapshot>(EMPTY_LIBRARY_FOLDERS);
  let server: ServerCopy | null = null;
  let loadedFor: string | null = null;
  let queue: Promise<void> = Promise.resolve();

  function keepLocal(key: string, next: LibraryFoldersSnapshot): void {
    try {
      writeLivePageFolders(key, next);
    } catch {}
  }

  async function readServer(): Promise<ServerCopy> {
    const file = await port.folders();
    return {
      snapshot: file.text === null ? EMPTY_LIBRARY_FOLDERS : parseLivePageFoldersText(file.text),
      etag: file.etag,
    };
  }

  async function save(next: LibraryFoldersSnapshot, etag: string | null): Promise<ServerCopy> {
    const saved = await port.saveFolders({ text: livePageFoldersText(next), etag });
    return { snapshot: next, etag: saved.etag };
  }

  async function load(key: string): Promise<void> {
    const local = readLivePageFolders(key);
    setSnapshot(local);
    try {
      let read = await readServer();
      if (read.etag === null && !isEmpty(local)) read = await save(local, null);
      if (loadedFor !== key) return;
      server = read;
      setSnapshot(read.snapshot);
      keepLocal(key, read.snapshot);
    } catch {
      if (loadedFor === key) server = null;
    }
  }

  createEffect(account, (key) => {
    loadedFor = key;
    server = null;
    if (key === null) {
      setSnapshot(EMPTY_LIBRARY_FOLDERS);
      return;
    }
    queue = queue.then(() => load(key));
  });

  async function poll(key: string): Promise<void> {
    if (loadedFor !== key || server === null) return;
    try {
      const read = await readServer();
      if (loadedFor !== key || server === null || read.etag === server.etag) return;
      server = read;
      setSnapshot(read.snapshot);
      keepLocal(key, read.snapshot);
    } catch {}
  }

  onSettled(() => {
    const timer = setInterval(() => {
      const key = untrack(account);
      if (key === null || document.hidden) return;
      queue = queue.then(() => poll(key));
    }, LIVE_PAGE_FOLDERS_POLL_MS);
    return () => clearInterval(timer);
  });

  async function store(key: string, action: LibraryFolderAction, shown: LibraryFoldersSnapshot): Promise<void> {
    let current = server ?? (await readServer());
    let next = applyLibraryFolderAction(current.snapshot, action, ownedContext);
    try {
      current = await save(next, current.etag);
    } catch {
      current = await readServer();
      next = applyLibraryFolderAction(current.snapshot, action, ownedContext);
      current = await save(next, current.etag);
    }
    if (loadedFor !== key) return;
    server = current;
    if (untrack(snapshot) === shown) setSnapshot(current.snapshot);
    keepLocal(key, current.snapshot);
  }

  function change(action: LibraryFolderAction): boolean {
    const key = untrack(account);
    if (key === null) {
      onRefused(new LivePageFoldersSignedOut());
      return false;
    }
    const before = untrack(snapshot);
    let shown: LibraryFoldersSnapshot;
    try {
      shown = applyLibraryFolderAction(before, action, ownedContext);
    } catch (error) {
      onRefused(error);
      return false;
    }
    setSnapshot(shown);
    queue = queue.then(() =>
      store(key, action, shown).catch((error: unknown) => {
        if (loadedFor === key && untrack(snapshot) === shown) setSnapshot(server?.snapshot ?? before);
        onRefused(error);
      }),
    );
    return true;
  }

  return { snapshot, change };
}
