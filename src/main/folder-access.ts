import { opendir } from "node:fs/promises";
import { homedir } from "node:os";
import { isAbsolute } from "node:path";
import type { BlockedFolder, FolderAccessCheck, FolderAccessCheckInput } from "@codebot/contracts/ipc";

/** `folder_access.rs` of the Rust runtime: the macOS privacy pages. */
export const FULL_DISK_ACCESS_URL = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";
export const FILES_AND_FOLDERS_URL = "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders";

const FOLDER_CHECK_LIMIT = 200;

export function parseFolderAccessCheck(input: unknown): FolderAccessCheckInput {
  const folders = typeof input === "object" && input !== null && "folders" in input ? input.folders : undefined;
  if (!Array.isArray(folders)) throw new Error("Folders are required.");
  const paths: string[] = [];
  for (const folder of folders) {
    if (typeof folder !== "string") throw new Error("Invalid folders.");
    paths.push(folder);
  }
  if (paths.length > FOLDER_CHECK_LIMIT) throw new Error("Invalid folders.");
  return { folders: paths };
}

function displayPath(path: string, home = homedir()): string {
  const base = home.replace(/[/\\]+$/u, "");
  if (!base) return path;
  if (path === base) return "~";
  return path.startsWith(`${base}/`) || path.startsWith(`${base}\\`) ? `~${path.slice(base.length)}` : path;
}

function isCloudFolder(path: string): boolean {
  return (
    path.includes("/Library/CloudStorage/") ||
    path.endsWith("/Library/CloudStorage") ||
    path.includes("/Library/Mobile Documents/")
  );
}

function privacyPane(path: string, home = homedir()): BlockedFolder["pane"] {
  const shown = displayPath(path, home);
  const standard = ["~/Desktop", "~/Documents", "~/Downloads"].some(
    (top) => shown === top || shown.startsWith(`${top}/`),
  );
  return standard || path.startsWith("/Volumes/") ? "mac-files-and-folders" : "mac-full-disk-access";
}

async function refused(path: string): Promise<boolean> {
  try {
    const dir = await opendir(path);
    await dir.close();
    return false;
  } catch (error) {
    const code = typeof error === "object" && error !== null && "code" in error ? error.code : undefined;
    return code === "EPERM" || code === "EACCES";
  }
}

/** `app:check-folder-access`: the app's data folder and the named folders that the system refuses. */
export async function checkFolderAccess(userData: string, input: FolderAccessCheckInput): Promise<FolderAccessCheck> {
  const seen = new Set<string>();
  const blocked: BlockedFolder[] = [];
  const named = input.folders.map((folder) => folder.trim()).filter((folder) => isAbsolute(folder));
  for (const [path, appData] of [[userData, true] as const, ...named.map((folder) => [folder, false] as const)]) {
    if (seen.has(path)) continue;
    seen.add(path);
    if (!(await refused(path))) continue;
    blocked.push({
      path,
      displayPath: displayPath(path),
      cloud: isCloudFolder(path),
      appData,
      pane: privacyPane(path),
    });
  }
  return { blocked };
}
