import { createEffect, createSignal, onSettled, untrack } from "solid-js";

export interface RemoteFullscreenBarItem {
  id: string;
  label: string;
  symbol: string;
  iconOnly: boolean;
  selected: boolean;
  enabled: boolean;
}

export interface RemoteFullscreenListeners {
  onChange: (on: boolean) => void;
  onToggle: () => void;
  onPointer: (y: number | null, covered?: number) => void;
  onAction?: (id: string, covered: number) => void;
}

export interface RemoteFullscreenPort {
  shortcut: string;
  setSession: (open: boolean) => void;
  setFullscreen: (on: boolean) => void;
  setBar?: (items: RemoteFullscreenBarItem[]) => void;
  subscribe: (listeners: RemoteFullscreenListeners) => () => void;
}

export const REMOTE_FULLSCREEN_EDGE = 3;
export const REMOTE_FULLSCREEN_REVEAL_MS = 350;
export const REMOTE_FULLSCREEN_HIDE_MS = 600;
export const REMOTE_FULLSCREEN_HINT_MS = 3000;
export const REMOTE_FULLSCREEN_NATIVE_WAIT_MS = 900;
const BAR_SLACK = 12;

interface RemoteFullscreenOptions {
  port: RemoteFullscreenPort | undefined;
  alive: () => boolean;
  barBottom: () => number;
  focusViewer: () => void;
  onAction: (id: string) => void;
}

export function createRemoteFullscreen(options: RemoteFullscreenOptions) {
  const port = untrack(() => {
    const source = options.port;
    if (!source) return undefined;
    const { shortcut, setSession, setFullscreen, setBar, subscribe } = source;
    return { shortcut, setSession, setFullscreen, setBar, subscribe };
  });
  const [on, setOn] = createSignal(false);
  const [barShown, setBarShown] = createSignal(false);
  const [hintShown, setHintShown] = createSignal(false);
  const [covered, setCovered] = createSignal(0);
  let strip = 0;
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
    if (strip > 0) {
      if (menuOpen) cancelHide();
      else showBar(false);
      return;
    }
    if (!shown) {
      if (pointer === null || pointer > REMOTE_FULLSCREEN_EDGE) cancelReveal();
      else
        revealTimer ??= setTimeout(
          () => showBar(true),
          port?.setBar ? REMOTE_FULLSCREEN_NATIVE_WAIT_MS : REMOTE_FULLSCREEN_REVEAL_MS,
        );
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
    strip = 0;
    setCovered(0);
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
      onPointer: (y, height = 0) => {
        pointer = y;
        strip = height;
        if (height > 0) setCovered(height);
        followPointer();
      },
      onAction: (id, height) => {
        if (height > 0) setCovered(height);
        options.onAction(id);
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
    covered,
    setBar: (items: RemoteFullscreenBarItem[]) => port?.setBar?.(items),
    native: port?.setBar !== undefined,
    toggle,
    exit: () => port?.setFullscreen(false),
    focusViewer: () => options.focusViewer(),
    menuOpenChange: (open: boolean) => {
      menuOpen = open;
      followPointer();
    },
  };
}
