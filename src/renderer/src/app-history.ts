import type { LivePage } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import type { MarketplaceNavigationState } from "@codebot/ui/features/marketplace/marketplace-view";
import type { ShortcutKeyEvent } from "@codebot/ui/features/settings/keyboard-shortcuts";
import { createStore } from "solid-js";
import type { WindowPage } from "./features/window/window-page-context";
import { matchesShortcut, shortcutLabel } from "./keyboard-shortcut-preference";
import { createScrollMemory } from "./scroll-memory";

export type ChatHistoryEntry = { kind: "agent" | "channel" | "person"; id: string; thread?: string };

export interface LivePagesStep {
  folder: string | null;
  lineage: readonly string[];
  page: LivePage | null;
  search: string;
}

export type PlaceData =
  | { kind: "livePages"; step: LivePagesStep }
  | { kind: "marketplace"; place: Pick<MarketplaceNavigationState, "tab" | "stack"> }
  | { kind: "workflow" };

export interface PlaceDetail {
  key: string;
  name: string;
  data: PlaceData;
}

export interface HistoryPlace {
  serverId: string;
  page: WindowPage;
  chat?: ChatHistoryEntry;
  section?: string;
  detail?: PlaceDetail;
  fullBrowser?: boolean;
}

export type HistoryEntry = HistoryPlace & { id: number };

const HISTORY_LIMIT = 100;
const RESTORE_LIMIT_MS = 8_000;

function sameBase(a: HistoryPlace, b: HistoryPlace): boolean {
  return (
    a.serverId === b.serverId &&
    a.page === b.page &&
    a.chat?.kind === b.chat?.kind &&
    a.chat?.id === b.chat?.id &&
    a.fullBrowser === b.fullBrowser
  );
}

function parts(place: HistoryPlace): (string | undefined)[] {
  return [place.chat?.thread, place.section, place.detail?.key];
}

function completes(held: HistoryPlace, place: HistoryPlace): boolean {
  const other = parts(place);
  return sameBase(held, place) && parts(held).every((part, index) => part === undefined || part === other[index]);
}

export function createAppHistory() {
  const [state, setState] = createStore<{ entries: HistoryEntry[]; index: number }>({ entries: [], index: -1 });
  const scroll = createScrollMemory();
  let nextId = 0;
  let restoring: { index: number; entry: HistoryEntry; until: number } | null = null;

  const pending = (): HistoryEntry | null => {
    if (restoring && Date.now() > restoring.until) restoring = null;
    return restoring?.entry ?? null;
  };
  const openIndex = () => (pending() ? (restoring?.index ?? state.index) : state.index);

  function nearest(offset: 1 | -1, exists: (place: HistoryPlace) => boolean): number {
    const open = state.entries[openIndex()];
    for (let index = openIndex() + offset; index >= 0 && index < state.entries.length; index += offset) {
      const entry = state.entries[index];
      if (entry && exists(entry) && !(open && (completes(entry, open) || completes(open, entry)))) return index;
    }
    return -1;
  }

  function replace(index: number, place: HistoryPlace): void {
    const id = state.entries[index]?.id ?? ++nextId;
    setState((draft) => {
      draft.index = index;
      draft.entries[index] = { ...place, id };
    });
    scroll.show(id);
  }

  function record(place: HistoryPlace): void {
    const target = pending();
    if (target) {
      if (!completes(target, place)) return;
      const index = restoring?.index ?? state.index;
      restoring = null;
      replace(index, place);
      scroll.restore(target.id);
      return;
    }
    const held = state.entries[state.index];
    if (held && completes(held, place)) {
      replace(state.index, place);
      return;
    }
    if (held && completes(place, held)) return;
    const id = ++nextId;
    setState((draft) => {
      const entries = [...draft.entries.slice(0, draft.index + 1), { ...place, id }].slice(-HISTORY_LIMIT);
      draft.entries = entries;
      draft.index = entries.length - 1;
    });
    scroll.show(id);
  }

  function go(offset: 1 | -1, exists: (place: HistoryPlace) => boolean): HistoryEntry | null {
    const index = nearest(offset, exists);
    const entry = state.entries[index];
    if (!entry) return null;
    restoring = { index, entry, until: Date.now() + RESTORE_LIMIT_MS };
    scroll.hold();
    return entry;
  }

  return {
    peek: (offset: 1 | -1, exists: (place: HistoryPlace) => boolean): HistoryEntry | undefined =>
      state.entries[nearest(offset, exists)],
    go,
    record,
    pending,
    cancelRestore() {
      restoring = null;
    },
    watchScroll: scroll.watch,
  };
}

export type AppHistory = ReturnType<typeof createAppHistory>;

export function chatHistoryShortcut(event: ShortcutKeyEvent): "back" | "forward" | undefined {
  if (matchesShortcut(event, "back")) return "back";
  return matchesShortcut(event, "forward") ? "forward" : undefined;
}

export function chatHistoryKeys(translate: (key: AppTextKey) => string) {
  return { back: shortcutLabel("back", translate), forward: shortcutLabel("forward", translate) };
}
