import { createEffect, createSignal, onSettled, untrack } from "solid-js";

export interface RemoteFullscreenListeners {
  onChange: (on: boolean) => void;
  onToggle: () => void;
  onPointer: (y: number | null) => void;
}

export interface RemoteFullscreenPort {
  shortcut: string;
  setSession: (open: boolean) => void;
  setFullscreen: (on: boolean) => void;
  subscribe: (listeners: RemoteFullscreenListeners) => () => void;
}

export const REMOTE_FULLSCREEN_EDGE = 3;
export const REMOTE_FULLSCREEN_REVEAL_MS = 350;
export const REMOTE_FULLSCREEN_HIDE_MS = 600;
export const REMOTE_FULLSCREEN_HINT_MS = 3000;
const BAR_SLACK = 12;

interface RemoteFullscreenOptions {
  port: RemoteFullscreenPort | undefined;
  alive: () => boolean;
  barBottom: () => number;
  focusViewer: () => void;
}

export function createRemoteFullscreen(options: RemoteFullscreenOptions) {
  const port = untrack(() => {
    const source = options.port;
    if (!source) return undefined;
    const { shortcut, setSession, setFullscreen, subscribe } = source;
    return { shortcut, setSession, setFullscreen, subscribe };
  });
  const [on, setOn] = createSignal(false);
  const [barShown, setBarShown] = createSignal(false);
  const [hintShown, setHintShown] = createSignal(false);
  let active = false;
  let shown = false;
  let menuOpen = false;
  let pointer: number | null = null;
  let revealTimer: ReturnType<typeof setTimeout> | undefined;
  let hideTimer: ReturnType<typeof setTimeout> | undefined;
  let hintTimer: ReturnType<typeof setTimeout> | undefined;

  const cancelReveal = () => {
    clearTimeout(revealTimer);
    revealTimer = undefined;
  };
  const cancelHide = () => {
    clearTimeout(hideTimer);
    hideTimer = undefined;
  };
  const showBar = (next: boolean) => {
    cancelReveal();
    cancelHide();
    shown = next;
    setBarShown(next);
  };

  const followPointer = () => {
    if (!active) return;
    if (!shown) {
      if (pointer === null || pointer > REMOTE_FULLSCREEN_EDGE) cancelReveal();
      else revealTimer ??= setTimeout(() => showBar(true), REMOTE_FULLSCREEN_REVEAL_MS);
      return;
    }
    const away = pointer === null || pointer > options.barBottom() + BAR_SLACK;
    if (!away || menuOpen) cancelHide();
    else
      hideTimer ??= setTimeout(() => {
        showBar(false);
        options.focusViewer();
      }, REMOTE_FULLSCREEN_HIDE_MS);
  };

  const apply = (next: boolean) => {
    active = next;
    menuOpen = false;
    showBar(false);
    clearTimeout(hintTimer);
    setOn(next);
    setHintShown(next);
    if (!next) return;
    options.focusViewer();
    hintTimer = setTimeout(() => setHintShown(false), REMOTE_FULLSCREEN_HINT_MS);
  };

  const toggle = () => {
    if (untrack(options.alive)) port?.setFullscreen(!active);
  };

  onSettled(() => {
    if (!port) return;
    const unsubscribe = port.subscribe({
      onChange: (next) => {
        apply(next);
        if (!next && untrack(options.alive)) options.focusViewer();
      },
      onToggle: toggle,
      onPointer: (y) => {
        pointer = y;
        followPointer();
      },
    });
    const keepEscape = (event: KeyboardEvent) => {
      if (active && event.key === "Escape") event.preventDefault();
    };
    window.addEventListener("keydown", keepEscape);
    return () => {
      unsubscribe();
      window.removeEventListener("keydown", keepEscape);
    };
  });

  createEffect(
    () => port !== undefined && options.alive(),
    (open) => {
      if (!open) return;
      port?.setSession(true);
      return () => {
        port?.setSession(false);
        apply(false);
      };
    },
  );

  return {
    available: () => port !== undefined && options.alive(),
    shortcut: port?.shortcut ?? "",
    on,
    barShown,
    hintShown,
    toggle,
    exit: () => port?.setFullscreen(false),
    menuOpenChange: (open: boolean) => {
      menuOpen = open;
      followPointer();
    },
  };
}
