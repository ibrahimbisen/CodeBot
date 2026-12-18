import type { SidebarLayoutSnapshot } from "@codebot/contracts/ipc";
import type { ProjectFolderPlacements } from "./project-folder-placement";

const CHAT_PLACEMENT_PREFIX = "chat:";

/**
 * The place of a chat in a project, kept with the person's own places. Key: `chat:<chat id>`. Value:
 * `{ parentId: <project section id>, beforeSectionId: <chat id the chat sits before, or null for the end> }`.
 * It is layout only: it changes no project member, no people and no access. Older apps ignore the key.
 */
export function chatPlacementKey(chatId: string): string {
  return `${CHAT_PLACEMENT_PREFIX}${chatId}`;
}

export function chatPlacementChatId(key: string): string | null {
  return key.startsWith(CHAT_PLACEMENT_PREFIX) ? key.slice(CHAT_PLACEMENT_PREFIX.length) : null;
}

export function withChatPlacement(
  placements: ProjectFolderPlacements,
  chatId: string,
  place: { projectSectionId: string; beforeChatId: string | null } | null,
): ProjectFolderPlacements {
  const next: ProjectFolderPlacements = { ...placements };
  const key = chatPlacementKey(chatId);
  const old = next[key];
  for (const [otherKey, other] of Object.entries(next)) {
    if (otherKey === key || chatPlacementChatId(otherKey) === null) continue;
    if (old && other.beforeSectionId === chatId && other.parentId === old.parentId) {
      next[otherKey] = { parentId: other.parentId, beforeSectionId: old.beforeSectionId };
    }
  }
  if (!place) {
    delete next[key];
    return next;
  }
  for (const [otherKey, other] of Object.entries(next)) {
    if (otherKey === key || chatPlacementChatId(otherKey) === null) continue;
    if (other.parentId === place.projectSectionId && other.beforeSectionId === place.beforeChatId) {
      next[otherKey] = { parentId: other.parentId, beforeSectionId: chatId };
    }
  }
  next[key] = { parentId: place.projectSectionId, beforeSectionId: place.beforeChatId };
  return next;
}

/**
 * Shows the group chats under the projects where the person put them, and puts the chats of each project in the
 * person's own order. A place in a project that is gone or hidden is ignored, so the chat shows where the server
 * layout has it.
 */
export function mergeChatPlacements(
  base: SidebarLayoutSnapshot,
  projectSectionIds: ReadonlySet<string>,
  channelIds: ReadonlySet<string>,
  placements: ProjectFolderPlacements,
): SidebarLayoutSnapshot {
  const placed = new Map<string, { sectionId: string; beforeId: string | null }>();
  for (const [key, place] of Object.entries(placements)) {
    const chatId = chatPlacementChatId(key);
    if (chatId === null || !place.parentId || !projectSectionIds.has(place.parentId)) continue;
    placed.set(chatId, { sectionId: place.parentId, beforeId: place.beforeSectionId });
  }
  if (placed.size === 0) return base;
  const assignments = { ...base.agentAssignments };
  for (const [chatId, place] of placed) {
    if (channelIds.has(chatId)) assignments[chatId] = place.sectionId;
  }
  const baseIndex = new Map(base.agentOrder.map((id, index) => [id, index]));
  const members = new Map<string, string[]>();
  for (const [chatId, sectionId] of Object.entries(assignments)) {
    if (!projectSectionIds.has(sectionId)) continue;
    members.set(sectionId, [...(members.get(sectionId) ?? []), chatId]);
  }
  const grouped = new Set<string>();
  const ordered: string[] = [];
  for (const [sectionId, ids] of members) {
    const rank = (id: string) => baseIndex.get(id) ?? Number.MAX_SAFE_INTEGER;
    const list = ids.filter((id) => placed.get(id)?.sectionId !== sectionId).sort((a, b) => rank(a) - rank(b));
    let waiting = ids.filter((id) => placed.get(id)?.sectionId === sectionId).sort((a, b) => rank(a) - rank(b));
    while (waiting.length > 0) {
      const ready = waiting.filter((id) => {
        const beforeId = placed.get(id)?.beforeId ?? null;
        return beforeId === null || list.includes(beforeId) || !waiting.includes(beforeId);
      });
      const batch = ready.length > 0 ? ready : waiting.slice(0, 1);
      for (const id of batch) {
        const beforeId = placed.get(id)?.beforeId ?? null;
        const at = beforeId === null ? -1 : list.indexOf(beforeId);
        list.splice(at >= 0 ? at : list.length, 0, id);
      }
      waiting = waiting.filter((id) => !batch.includes(id));
    }
    for (const id of list) grouped.add(id);
    ordered.push(...list);
  }
  return {
    ...base,
    agentAssignments: assignments,
    agentOrder: [...base.agentOrder.filter((id) => !grouped.has(id)), ...ordered],
  };
}
