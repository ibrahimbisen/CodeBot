import { createEffect, createSignal, onCleanup, untrack } from "solid-js";
import { preferredMessageScrollBehavior } from "./MessageNavigation";

// "Clear screen": the chat scrolls so that the earlier messages are above the view, as Ctrl+L does in a terminal.
// Nothing is deleted. A spacer after the last row makes the room, and it shrinks while new rows fill that room.

export interface ClearScreenRow {
  readonly id: string;
  /** The line that a new context leaves. Its arrival clears the screen. */
  readonly reset: boolean;
}

interface Cleared {
  /** The rows that were in the chat at the clear. */
  readonly ids: ReadonlySet<string>;
  /** A row that the agent still wrote: its later lines belong to the new screen. */
  readonly partial: { readonly id: string; readonly height: number } | undefined;
}

/** Each chat keeps its cleared screen until the app restarts. */
const clearedChats = new Map<string, Cleared>();

interface ClearScreenOptions {
  chat: () => string;
  rows: () => readonly ClearScreenRow[];
  loaded?: () => boolean;
  /** False while the view shows an older page of the chat: no room belongs there. */
  latest?: () => boolean;
  working?: () => boolean;
  rowElement: (index: number, id: string) => Element | null | undefined;
  /** The end of a row that a virtual list does not draw, in scroll content pixels. */
  rowEnd?: (index: number) => number | undefined;
  /** True while the view keeps itself at the end. */
  following: () => boolean;
  follow: () => void;
  /** Keep the view at the end from now on, because the screen goes there. */
  stick: () => void;
  /** The command menu clears this view. Set it for a chat in the middle of the window. */
  primary?: boolean;
}

export interface ClearScreen {
  scroller: (element: HTMLElement) => void;
  /** An element whose size is part of the chat. */
  content: (element: Element) => void;
  spacer: (element: HTMLElement) => void;
  canClear: () => boolean;
  clear: () => void;
  /** Sets the room again. Call it before a read of the scroll end. */
  update: () => void;
  /** True while there is room after the last row, so the view must not move above its end on its own. */
  active: () => boolean;
}

const primaryScreens = new Set<{ visible: () => boolean; screen: ClearScreen }>();

/** The clear action of the chat that the reader sees in the middle of the window, if it has messages. */
export function visibleClearScreen(): (() => void) | undefined {
  const found = [...primaryScreens].reverse().find((entry) => entry.visible() && untrack(entry.screen.canClear));
  return found && (() => found.screen.clear());
}

export function createClearScreen(options: ClearScreenOptions): ClearScreen {
  let scroller: HTMLElement | undefined;
  let spacer: HTMLElement | undefined;
  let height = 0;
  const [clears, setClears] = createSignal(0);
  // What the effect last saw. Code that runs outside a computation reads this, not the props.
  let now: { chat: string; rows: readonly ClearScreenRow[]; latest: boolean; working: boolean } = {
    chat: "",
    rows: [],
    latest: true,
    working: false,
  };
  const observer = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(() => update());
  // A virtual list sets the height of a new row after the size observers ran. This runs before that frame is painted.
  const changes =
    typeof MutationObserver === "undefined"
      ? undefined
      : new MutationObserver(() => {
          if (clearedChats.has(now.chat)) update();
        });
  onCleanup(() => {
    observer?.disconnect();
    changes?.disconnect();
  });

  const contentY = (element: HTMLElement, clientY: number) =>
    clientY - element.getBoundingClientRect().top + element.scrollTop;

  function setHeight(next: number): void {
    if (!spacer || Math.abs(next - height) < 0.5) return;
    const grew = next > height;
    height = next;
    spacer.style.height = next > 0 ? `${next}px` : "";
    if (grew && options.following()) options.follow();
  }

  function boundary(element: HTMLElement, cleared: Cleared): number | undefined {
    const rows = now.rows;
    const first = rows.findIndex((row) => cleared.ids.has(row.id));
    if (first < 0) return undefined;
    const added = rows.findIndex((row, index) => index > first && !cleared.ids.has(row.id));
    const index = added < 0 ? rows.length - 1 : added - 1;
    const id = rows[index]?.id;
    if (id === undefined) return undefined;
    const drawn = options.rowElement(index, id)?.getBoundingClientRect();
    if (!drawn) return options.rowEnd?.(index);
    const partial = cleared.partial;
    const shown = partial?.id === id ? Math.min(partial.height, drawn.height) : drawn.height;
    return contentY(element, drawn.top + shown);
  }

  function update(): void {
    const element = scroller;
    if (!element || !spacer) return;
    const chat = now.chat;
    const cleared = clearedChats.get(chat);
    if (!cleared || !now.latest) {
      setHeight(0);
      return;
    }
    // A covered or hidden view has no layout to measure.
    if (element.clientHeight === 0 || element.classList.contains("conversation-covered")) return;
    const end = boundary(element, cleared);
    if (end === undefined) {
      setHeight(0);
      return;
    }
    const view = element.clientHeight - (Number.parseFloat(getComputedStyle(element).paddingBottom) || 0);
    const added = contentY(element, spacer.getBoundingClientRect().top) - end;
    const room = view - added;
    // New rows filled the screen: it is a usual chat again, so no gap can come back later.
    if (room <= 0) clearedChats.delete(chat);
    setHeight(Math.max(0, room));
  }

  function show(): void {
    options.stick();
    update();
    const element = scroller;
    if (element) element.scrollTo({ top: element.scrollHeight, behavior: preferredMessageScrollBehavior() });
  }

  function clearBefore(rows: readonly ClearScreenRow[], end: number): void {
    const last = rows[end - 1];
    if (!last) return;
    const drawn = now.working && end === rows.length;
    const element = drawn ? options.rowElement(end - 1, last.id) : undefined;
    clearedChats.set(now.chat, {
      ids: new Set(rows.slice(0, end).map((row) => row.id)),
      partial: element ? { id: last.id, height: element.getBoundingClientRect().height } : undefined,
    });
    setClears((count) => count + 1);
  }

  let seen: { chat: string; ids: ReadonlySet<string>; lastId: string | undefined } | undefined;
  createEffect(
    () => ({
      chat: options.chat(),
      loaded: options.loaded?.() ?? true,
      rows: options.rows(),
      latest: options.latest?.() ?? true,
      working: options.working?.() ?? false,
      clears: clears(),
    }),
    ({ chat, loaded, rows, latest, working }) => {
      now = { chat, rows, latest, working };
      const before = seen;
      seen = loaded && latest ? { chat, ids: new Set(rows.map((row) => row.id)), lastId: rows.at(-1)?.id } : undefined;
      if (before && seen && before.chat === chat && before.lastId !== undefined) {
        const known = rows.findIndex((row) => row.id === before.lastId);
        const reset =
          known < 0 ? -1 : rows.findIndex((row, index) => index > known && row.reset && !before.ids.has(row.id));
        if (reset > 0) {
          clearBefore(rows, reset);
          show();
          return;
        }
      }
      update();
    },
  );

  const observe = (element: Element) => observer?.observe(element);
  const screen: ClearScreen = {
    scroller: (element) => {
      scroller = element;
      observe(element);
    },
    content: (element) => {
      observe(element);
      changes?.observe(element, {
        subtree: true,
        childList: true,
        characterData: true,
        attributes: true,
        attributeFilter: ["style"],
      });
    },
    spacer: (element) => {
      spacer = element;
      height = 0;
    },
    canClear: () => options.rows().length > 0 && options.latest?.() !== false,
    clear: () => {
      if (now.rows.length === 0 || !now.latest) return;
      clearBefore(now.rows, now.rows.length);
      show();
    },
    update,
    active: () => height > 0,
  };
  if (options.primary) {
    const entry = {
      visible: () => Boolean(scroller?.isConnected && scroller.checkVisibility?.({ visibilityProperty: true })),
      screen,
    };
    primaryScreens.add(entry);
    onCleanup(() => primaryScreens.delete(entry));
  }
  return screen;
}
