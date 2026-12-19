import type { SidebarLayoutAction, SidebarLayoutSnapshot } from "@codebot/contracts/ipc";
import { sidebarSectionResolver, sortByLayoutOrder } from "@codebot/ui/features/sidebar/sidebar-agent-order";
import { type SidebarPinnedItem, sidebarPinnedItemKey } from "@codebot/ui/features/sidebar/sidebar-pins";
import { z } from "zod";

const NEXT_LIMIT = 200;
const STORAGE_KEY = "codebot.guestChatPlaces.";

const nextSchema = z.array(z.string().min(1)).max(NEXT_LIMIT);
const placesSchema = z.object({
  chats: z.record(z.string(), z.object({ sectionId: z.string().nullable(), next: nextSchema })),
  pins: z.record(z.string(), nextSchema),
});

export type GuestChatPlaces = z.infer<typeof placesSchema>;

export const NO_GUEST_CHAT_PLACES: GuestChatPlaces = { chats: {}, pins: {} };

export function readGuestChatPlaces(ownServerId: string): GuestChatPlaces {
  try {
    const saved = window.localStorage.getItem(STORAGE_KEY + ownServerId);
    const parsed = placesSchema.safeParse(JSON.parse(saved ?? "null"));
    return parsed.success ? parsed.data : NO_GUEST_CHAT_PLACES;
  } catch {
    return NO_GUEST_CHAT_PLACES;
  }
}

export function writeGuestChatPlaces(ownServerId: string, places: GuestChatPlaces): void {
  try {
    if (Object.keys(places.chats).length === 0 && Object.keys(places.pins).length === 0)
      window.localStorage.removeItem(STORAGE_KEY + ownServerId);
    else window.localStorage.setItem(STORAGE_KEY + ownServerId, JSON.stringify(places));
  } catch {}
}

export function withoutGuestChats(places: GuestChatPlaces, chatIds: ReadonlySet<string>): GuestChatPlaces {
  const keep = <T>(entries: Record<string, T>) =>
    Object.fromEntries(Object.entries(entries).filter(([chatId]) => !chatIds.has(chatId)));
  return { chats: keep(places.chats), pins: keep(places.pins) };
}

function insertBeforeNext(order: string[], id: string, next: readonly string[], usable: (id: string) => boolean): void {
  const target = next.find((candidate) => usable(candidate) && order.includes(candidate));
  order.splice(target === undefined ? order.length : order.indexOf(target), 0, id);
}

function shortestNextFirst<T>(entries: [string, T][], next: (entry: T) => readonly string[]): [string, T][] {
  return entries.sort((left, right) => next(left[1]).length - next(right[1]).length);
}

export interface GuestChatLayout {
  layout: SidebarLayoutSnapshot;
  topChatIds: ReadonlySet<string>;
}

export function mergeGuestChatLayout(
  base: SidebarLayoutSnapshot,
  ownChatIds: readonly string[],
  guestChatIds: readonly string[],
  places: GuestChatPlaces,
): GuestChatLayout {
  if (guestChatIds.length === 0) return { layout: base, topChatIds: new Set() };
  const order = sortByLayoutOrder(
    ownChatIds.map((id) => ({ id })),
    base.agentOrder,
  ).map((chat) => chat.id);
  const sections = new Set(base.sections.map((section) => section.id));
  const assignments = { ...base.agentAssignments };
  const sectionOf = (chatId: string) => sidebarSectionResolver({ ...base, agentAssignments: assignments })(chatId);
  const placed = guestChatIds.flatMap((id): [string, GuestChatPlaces["chats"][string]][] => {
    const place = places.chats[id];
    return place ? [[id, place]] : [];
  });
  for (const [id, place] of placed) {
    if (place.sectionId !== null && sections.has(place.sectionId)) assignments[id] = place.sectionId;
  }
  const resolve = sidebarSectionResolver({ ...base, agentAssignments: assignments });
  for (const [id, place] of shortestNextFirst(placed, (entry) => entry.next)) {
    const section = resolve(id);
    insertBeforeNext(order, id, place.next, (candidate) => sectionOf(candidate) === section);
  }
  const unplaced = guestChatIds.filter((id) => places.chats[id] === undefined);
  const onTop = base.sections.length > 0;
  return {
    layout: { ...base, agentAssignments: assignments, agentOrder: onTop ? order : [...unplaced, ...order] },
    topChatIds: new Set(onTop ? unplaced : []),
  };
}

export interface GuestChatLayoutPlan {
  ownAction: SidebarLayoutAction | null;
  places: GuestChatPlaces;
  createdForChatId: string | null;
}

export function planGuestChatLayoutAction(
  action: SidebarLayoutAction,
  shown: GuestChatLayout,
  guestChatIds: ReadonlySet<string>,
  places: GuestChatPlaces,
): GuestChatLayoutPlan | null {
  if (guestChatIds.size === 0) return null;
  if (action.type === "create") {
    const { agentId, ...rest } = action;
    if (agentId == null || !guestChatIds.has(agentId)) return null;
    return { ownAction: rest, places, createdForChatId: agentId };
  }
  if (action.type !== "assign" && action.type !== "move-agent") return null;
  const guest = guestChatIds.has(action.agentId);
  if (action.type === "assign" && !guest) return null;
  const sectionId = action.sectionId ?? null;
  const resolve = sidebarSectionResolver(shown.layout);
  const target = sectionId ?? "unassigned";
  const row = shown.layout.agentOrder.filter(
    (id) => id !== action.agentId && resolve(id) === target && !shown.topChatIds.has(id),
  );
  const before = action.type === "move-agent" ? action.beforeAgentId : null;
  const found = before === null ? -1 : row.indexOf(before);
  const index = found < 0 ? row.length : found;
  row.splice(index, 0, action.agentId);
  const chats = { ...places.chats };
  row.forEach((id, position) => {
    if (guestChatIds.has(id)) chats[id] = { sectionId, next: row.slice(position + 1, position + 1 + NEXT_LIMIT) };
  });
  const nextPlaces = { ...places, chats };
  if (guest) return { ownAction: null, places: nextPlaces, createdForChatId: null };
  if (action.type !== "move-agent") return null;
  const ownNext = before === null ? null : (row.slice(index + 1).find((id) => !guestChatIds.has(id)) ?? null);
  return { ownAction: { ...action, beforeAgentId: ownNext }, places: nextPlaces, createdForChatId: null };
}

export function mergeGuestChatPins(
  own: readonly SidebarPinnedItem[],
  guestChatIds: readonly string[],
  places: GuestChatPlaces,
): SidebarPinnedItem[] {
  const pinned = guestChatIds.flatMap((id): [string, string[]][] => {
    const next = places.pins[id];
    return next ? [[id, next]] : [];
  });
  if (pinned.length === 0) return [...own];
  const items = new Map(own.map((item) => [sidebarPinnedItemKey(item), item]));
  const order = [...items.keys()];
  for (const [id, next] of shortestNextFirst(pinned, (entry) => entry)) {
    const item: SidebarPinnedItem = { kind: "channel", id };
    items.set(sidebarPinnedItemKey(item), item);
    insertBeforeNext(order, sidebarPinnedItemKey(item), next, () => true);
  }
  return order.flatMap((key) => items.get(key) ?? []);
}

export function withGuestChatPin(places: GuestChatPlaces, chatId: string, pinned: boolean): GuestChatPlaces {
  const pins = { ...places.pins };
  if (pinned) pins[chatId] ??= [];
  else delete pins[chatId];
  return { ...places, pins };
}

export function planGuestChatPinOrder(
  items: readonly SidebarPinnedItem[],
  guestChatIds: ReadonlySet<string>,
  places: GuestChatPlaces,
): { own: SidebarPinnedItem[]; places: GuestChatPlaces } {
  const keys = items.map(sidebarPinnedItemKey);
  const pins = { ...places.pins };
  items.forEach((item, position) => {
    if (guestChatIds.has(item.id)) pins[item.id] = keys.slice(position + 1, position + 1 + NEXT_LIMIT);
  });
  return { own: items.filter((item) => !guestChatIds.has(item.id)), places: { ...places, pins } };
}
