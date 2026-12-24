import {
  pasteComposerEditor,
  returnComposerEditor,
  shouldFocusComposerOnReturn,
} from "@codebot/ui/features/conversation/composer-focus";
import { usesTouchLayout } from "@codebot/ui/utils";
import { createEffect, onCleanup, onSettled, untrack } from "solid-js";

const WORKSPACE = ".server-connection-workspace";
// The chat can mount a little after the page changes (agent list, history load), so look for the message box a few
// frames more.
const RETRY_FRAMES = 30;

// When the person comes back to the chat (from another page, from Tasks, or to the window), focus the chat message
// box so the person can type at once. A closed page gives the focus back to its trigger in a microtask, and the chat
// stays inert until the page is gone, so the focus moves one frame after that.
export function createComposerReturnFocus(covered: () => boolean): void {
  let frame: number | undefined;
  let disposed = false;
  let focusInFrame = false;

  const cancel = () => {
    if (frame !== undefined) cancelAnimationFrame(frame);
    frame = undefined;
  };

  const focusNow = (): boolean => {
    if (untrack(covered)) return true;
    const scope = document.querySelector(WORKSPACE);
    const editor = scope ? returnComposerEditor(scope) : null;
    if (!editor) return false;
    if (shouldFocusComposerOnReturn(editor, scope)) editor.focus({ preventScroll: true });
    return true;
  };

  const schedule = () => {
    if (disposed || usesTouchLayout()) return;
    cancel();
    let left = RETRY_FRAMES;
    const step = () => {
      frame = undefined;
      if (disposed || focusNow() || --left <= 0) return;
      frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(() => {
      frame = requestAnimationFrame(step);
    });
  };

  createEffect(covered, (isCovered, wasCovered) => {
    if (!isCovered && wasCovered) schedule();
  });

  onSettled(() => {
    schedule();
    const noteBlur = () => {
      focusInFrame = document.activeElement instanceof HTMLIFrameElement;
    };
    const onFocus = () => {
      if (!focusInFrame) schedule();
    };
    const onVisible = () => {
      if (document.visibilityState === "visible" && document.hasFocus() && !focusInFrame) schedule();
    };
    const pasteEditor = (event: Event): HTMLElement | null => {
      const scope = document.querySelector(WORKSPACE);
      if (event.defaultPrevented || !scope || untrack(covered)) return null;
      return pasteComposerEditor(event.target, scope);
    };
    const allowPaste = (event: Event) => {
      if (pasteEditor(event)) event.preventDefault();
    };
    const pasteIntoComposer = (event: ClipboardEvent) => {
      const editor = event.clipboardData && pasteEditor(event);
      if (!editor) return;
      event.preventDefault();
      editor.focus({ preventScroll: true });
      const paste = new ClipboardEvent("paste", { bubbles: true, cancelable: true });
      Object.defineProperty(paste, "clipboardData", { value: event.clipboardData });
      editor.dispatchEvent(paste);
    };
    window.addEventListener("beforepaste", allowPaste);
    window.addEventListener("paste", pasteIntoComposer);
    window.addEventListener("blur", noteBlur);
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      window.removeEventListener("beforepaste", allowPaste);
      window.removeEventListener("paste", pasteIntoComposer);
      window.removeEventListener("blur", noteBlur);
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisible);
    };
  });

  onCleanup(() => {
    disposed = true;
    cancel();
  });
}
