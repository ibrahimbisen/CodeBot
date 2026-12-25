import {
  type ShortcutChord,
  shortcutCommands,
  shortcutRefusal,
} from "@codebot/ui/features/settings/keyboard-shortcuts";
import { flush } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";

const STORAGE_KEY = "codebot:keyboard-shortcuts";
const MAC = { platform: "darwin", browser: false } as const;
const COMMAND_SHIFT_Y = { ctrl: false, alt: false, shift: true, meta: true, code: "KeyY" };
const COMMAND_SHIFT_U = { ctrl: false, alt: false, shift: true, meta: true, code: "KeyU" };

afterEach(() => {
  window.localStorage.removeItem(STORAGE_KEY);
  vi.resetModules();
});

async function preferenceWith(stored: Record<string, ShortcutChord>) {
  window.localStorage.setItem(STORAGE_KEY, JSON.stringify(stored));
  vi.resetModules();
  return import("./keyboard-shortcut-preference");
}

describe("saved keys of shortcuts that the app no longer has", () => {
  it("keeps the other saved keys and leaves the old ones out", async () => {
    const preference = await preferenceWith({
      splitPanel: COMMAND_SHIFT_Y,
      closePanel: COMMAND_SHIFT_Y,
      switchProject: COMMAND_SHIFT_Y,
      newAgent: COMMAND_SHIFT_U,
    });

    expect(preference.useShortcutOverrides()()).toEqual({ newAgent: COMMAND_SHIFT_U });
    expect(preference.currentShortcut("newAgent")).toEqual(COMMAND_SHIFT_U);
  });

  it("lets another shortcut use the key and writes only the shortcuts that are there", async () => {
    const preference = await preferenceWith({ splitPanel: COMMAND_SHIFT_Y });

    expect(shortcutRefusal("newChat", COMMAND_SHIFT_Y, preference.useShortcutOverrides()(), MAC)).toBeNull();
    preference.setShortcut("newChat", COMMAND_SHIFT_Y);
    flush();

    expect(JSON.parse(window.localStorage.getItem(STORAGE_KEY) ?? "")).toEqual({ newChat: COMMAND_SHIFT_Y });
  });

  it("frees the keys that the old shortcuts had", () => {
    for (const code of ["KeyJ", "KeyD", "KeyX"]) {
      const key = { ctrl: false, alt: false, shift: true, meta: true, code };
      expect(shortcutRefusal("newChat", key, {}, MAC)).toBeNull();
    }
  });

  it("lists only shortcuts that do something", () => {
    expect(shortcutCommands(MAC)).toEqual([
      "newThread",
      "previousThread",
      "nextThread",
      "newAgent",
      "globalSearch",
      "searchChat",
      "focusComposer",
      "back",
      "forward",
      "toggleSidebar",
      "showShortcuts",
      "newChat",
      "nextUnread",
      "openCommandMenu",
      "toggleTerminal",
      "stashDraft",
    ]);
  });
});
