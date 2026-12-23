import type { ChatVisualKey } from "@codebot/contracts/chat-visual";
import { SHORTCUT_COMMANDS, shortcutDigit } from "@codebot/ui/features/settings/keyboard-shortcuts";
import { matchesShortcut } from "../../keyboard-shortcut-preference";
import { isOpenSettingsShortcut } from "../settings/settings-shortcut";

export function isChatVisualAppShortcut(key: ChatVisualKey): boolean {
  if (isOpenSettingsShortcut(key) || SHORTCUT_COMMANDS.some((command) => matchesShortcut(key, command))) return true;
  return (key.metaKey || key.ctrlKey) && !key.altKey && !key.shiftKey && shortcutDigit(key) !== null;
}
