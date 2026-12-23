import type { Terminal } from "@xterm/xterm";
import { writeClipboardText } from "../../clipboard";

/** The drag data type of a native file drop (`crates/tauri-shell/web/src/drop-paths.ts`). */
const PATHS_TYPE = "application/x-codebot-paths";

declare global {
  interface Window {
    /** The Tauri shell (`app_input.js`): the paths of the files or of the picture on the clipboard (macOS). */
    __codebotClipboardFiles?: () => Promise<unknown>;
    /** The Tauri shell: the web view's own paste command, to the focused terminal. */
    __codebotTerminalPaste?: () => void;
  }
}

/** Terminal programs pad their lines: no spaces at the end of a copied line. */
export function cleanSelection(text: string): string {
  return text.replace(/[ \t]+(?=\r?\n|$)/gu, "");
}

export function quotedPaths(paths: readonly string[], platform: string): string {
  const quoted = paths.map((path) => {
    if (/^[\p{L}\p{M}\p{N}_@%+=:,./\\-]+$/u.test(path) && (platform === "win32" || !path.includes("\\"))) return path;
    return platform === "win32" ? `"${path}"` : `'${path.replaceAll("'", "'\\''")}'`;
  });
  return `${quoted.join(" ")} `;
}

function strings(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string" && item !== "") : [];
}

/**
 * The copy and paste keys of Windows and Linux; false when the terminal must not get the key. macOS has Cmd+C and
 * Cmd+V in the Edit menu, which sends the copy and paste events.
 */
export function clipboardKey(term: Terminal, event: KeyboardEvent, platform: string): boolean {
  if (platform === "darwin" || !event.ctrlKey || event.altKey) return true;
  // The letter of the layout; the key position for a layout without latin letters.
  const letter = /^[a-z]$/iu.test(event.key) ? event.key.toLowerCase() : event.code.slice(3).toLowerCase();
  // Ctrl+C without a selection stops the program, as always.
  if (letter === "c" && (event.shiftKey || term.hasSelection())) {
    event.preventDefault();
    if (term.hasSelection()) void writeClipboardText(cleanSelection(term.getSelection())).catch(() => undefined);
    if (!event.shiftKey) term.clearSelection();
    return false;
  }
  if (letter === "v" && (event.shiftKey || platform === "win32")) {
    // Windows: the web view pastes by itself when the terminal does not take the key.
    // Linux: WebKitGTK has no sure paste key with Shift, so the shell runs its paste command.
    if (platform !== "win32") {
      event.preventDefault();
      window.__codebotTerminalPaste?.();
    }
    return false;
  }
  return true;
}

/**
 * Copy, paste, Select All, Clear and file drops of one terminal. The keys, the Edit menu and the context menu all
 * arrive here as events of the terminal's element; the terminal's selection is not a selection of the page.
 */
export function connectClipboard(term: Terminal, host: HTMLElement, platform: string): () => void {
  const listeners = new AbortController();
  const options = { capture: true, signal: listeners.signal };
  const take = (event: Event) => {
    event.preventDefault();
    event.stopPropagation();
  };
  let pressed = Number.NEGATIVE_INFINITY;

  // WebKit runs its copy command only when the page has a selection or takes this event.
  host.addEventListener(
    "beforecopy",
    (event) => {
      if (term.hasSelection()) event.preventDefault();
    },
    options,
  );
  host.addEventListener(
    "copy",
    (event) => {
      if (!event.clipboardData || !term.hasSelection()) return;
      event.clipboardData.setData("text/plain", cleanSelection(term.getSelection()));
      take(event);
    },
    options,
  );
  host.addEventListener(
    "paste",
    (event) => {
      const data = event.clipboardData;
      if (!data) return;
      const text = data.getData("text/plain");
      if (text) {
        // An escape in the text could end the bracketed paste, and the rest would run.
        if (!text.includes("\u001b")) return;
        take(event);
        term.paste(text.replaceAll("\u001b", ""));
        return;
      }
      if (!data.types.includes("Files")) return;
      take(event);
      void window
        .__codebotClipboardFiles?.()
        .then((value) => {
          const paths = strings(value);
          if (paths.length > 0) term.paste(quotedPaths(paths, platform));
        })
        .catch(() => undefined);
    },
    options,
  );
  // Edit > Select All selects in the hidden text field of the terminal; a click on that field does not count.
  host.addEventListener("pointerdown", (event) => (pressed = event.timeStamp), options);
  host.addEventListener(
    "selectstart",
    (event) => {
      if (event.target !== term.textarea || event.timeStamp - pressed < 500) return;
      take(event);
      term.selectAll();
    },
    options,
  );
  host.addEventListener(
    "codebot-terminal-command",
    (event) => {
      if (!(event instanceof CustomEvent)) return;
      if (event.detail === "selectAll") term.selectAll();
      if (event.detail === "clear") term.clear();
      term.focus();
    },
    options,
  );
  for (const type of ["dragenter", "dragover", "drop"] as const)
    host.addEventListener(
      type,
      (event) => {
        // Only the shell's own drop events: a page's drag is trusted and cannot name files.
        if (event.isTrusted || !event.dataTransfer?.types.includes(PATHS_TYPE)) return;
        take(event);
        if (type !== "drop") return;
        let paths: string[] = [];
        try {
          paths = strings(JSON.parse(event.dataTransfer.getData(PATHS_TYPE)));
        } catch {}
        if (paths.length === 0) return;
        term.paste(quotedPaths(paths, platform));
        term.focus();
      },
      options,
    );
  Object.assign(host, { codebotHasSelection: () => term.hasSelection() });
  return () => listeners.abort();
}
