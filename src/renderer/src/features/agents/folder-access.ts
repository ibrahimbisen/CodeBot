import type { ExternalDestination } from "@codebot/contracts/ipc";

/** The texts of `crates/runtime/src/folder_access.rs` (`folder_message`). */
const FOLDER_BLOCKED_PREFIX = "CodeBot can't open this folder.";
const FOLDER_MISSING_PREFIX = "CodeBot can't find this folder:";

type FolderAccessError = "blocked" | "missing";

/** Whether an agent error says that the agent's working folder is refused (macOS privacy) or missing. */
export function folderAccessError(message: string | null | undefined): FolderAccessError | null {
  if (!message) return null;
  if (message.includes(FOLDER_BLOCKED_PREFIX)) return "blocked";
  if (message.includes(FOLDER_MISSING_PREFIX)) return "missing";
  return null;
}

const FILES_AND_FOLDERS = /(?:^|[\s:])(?:~\/(?:Desktop|Documents|Downloads)(?:[/.\s]|$)|\/Volumes\/)/u;

/** The macOS privacy page for the folder that the message names (`privacy_settings_url` of the runtime). */
export function folderPrivacyPane(message: string): Extract<ExternalDestination, `mac-${string}`> {
  return FILES_AND_FOLDERS.test(message) ? "mac-files-and-folders" : "mac-full-disk-access";
}
