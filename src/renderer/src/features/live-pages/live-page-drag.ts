import type { LibraryFolder, LivePage } from "@codebot/contracts/ipc";
import { createSignal, onCleanup, untrack } from "solid-js";

const DRAG_START_PX = 6;
const DRAGGING_CLASS = "library-dragging";

export type LivePageDragItem = { kind: "page"; page: LivePage } | { kind: "folder"; folder: LibraryFolder };

export interface LivePageDropTarget {
  folderId: string | null;
}

interface LivePageDragOptions {
  canDrop: (item: LivePageDragItem, folderId: string | null) => boolean;
  onDrop: (item: LivePageDragItem, folderId: string | null) => void;
}

function swallowNextClick(): void {
  const stop = (event: MouseEvent) => {
    event.stopPropagation();
    event.preventDefault();
  };
  window.addEventListener("click", stop, { capture: true, once: true });
  setTimeout(() => window.removeEventListener("click", stop, true), 0);
}

function folderAt(x: number, y: number): LivePageDropTarget | null {
  const under = document.elementFromPoint(x, y);
  const tile = under?.closest("[data-library-folder]")?.getAttribute("data-library-folder");
  if (tile) return { folderId: tile };
  const crumb = under?.closest("[data-live-page-folder]")?.getAttribute("data-live-page-folder");
  if (crumb === undefined || crumb === null) return null;
  return { folderId: crumb === "" ? null : crumb };
}

export function createLivePageDrag(options: LivePageDragOptions) {
  const [item, setItem] = createSignal<LivePageDragItem | null>(null);
  const [target, setTarget] = createSignal<LivePageDropTarget | null>(null);
  const [point, setPoint] = createSignal({ x: 0, y: 0 });
  let press: { item: LivePageDragItem; x: number; y: number } | null = null;
  let moved = false;

  function stop(): void {
    window.removeEventListener("pointermove", onMove, true);
    window.removeEventListener("pointerup", onUp, true);
    window.removeEventListener("pointercancel", onCancel, true);
    window.removeEventListener("keydown", onKey, true);
    document.documentElement.classList.remove(DRAGGING_CLASS);
    press = null;
    moved = false;
    setItem(null);
    setTarget(null);
  }

  function onMove(event: PointerEvent): void {
    if (!press) return;
    if (!moved) {
      if (Math.hypot(event.clientX - press.x, event.clientY - press.y) < DRAG_START_PX) return;
      moved = true;
      setItem(press.item);
      document.documentElement.classList.add(DRAGGING_CLASS);
    }
    event.preventDefault();
    setPoint({ x: event.clientX, y: event.clientY });
    const found = folderAt(event.clientX, event.clientY);
    setTarget(found && options.canDrop(press.item, found.folderId) ? found : null);
  }

  function onUp(): void {
    const dragged = untrack(item);
    const drop = untrack(target);
    if (moved) swallowNextClick();
    stop();
    if (dragged && drop) options.onDrop(dragged, drop.folderId);
  }

  function onCancel(): void {
    stop();
  }

  function onKey(event: KeyboardEvent): void {
    if (event.key !== "Escape" || !moved) return;
    event.preventDefault();
    event.stopPropagation();
    swallowNextClick();
    stop();
  }

  function start(event: PointerEvent, dragged: LivePageDragItem): void {
    if (event.button !== 0 || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return;
    stop();
    press = { item: dragged, x: event.clientX, y: event.clientY };
    window.addEventListener("pointermove", onMove, true);
    window.addEventListener("pointerup", onUp, true);
    window.addEventListener("pointercancel", onCancel, true);
    window.addEventListener("keydown", onKey, true);
  }

  onCleanup(stop);

  return {
    item,
    target,
    point,
    start,
    dropMark: (folderId: string | null) => {
      const drop = target();
      return drop !== null && drop.folderId === folderId ? ("into" as const) : undefined;
    },
    dragging: (key: string) => {
      const current = item();
      if (!current) return undefined;
      return (current.kind === "page" ? current.page.path : current.folder.id) === key ? "" : undefined;
    },
  };
}
