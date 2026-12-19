import { PROJECT_SHARE_LIMITS, type ProjectShareChat, type ProjectShareChats } from "@codebot/contracts/ipc";

export interface PickSelection {
  main: ReadonlySet<string>;
  tasks: ReadonlySet<string>;
}

export interface PickContext {
  agentNames: ReadonlyMap<string, string>;
  folded: ReadonlySet<string>;
  query: string;
  startedOf: (chat: ProjectShareChat) => string[];
  excludeStartedBy?: ReadonlySet<string>;
}

export type PickRow =
  | { kind: "agent"; key: string; agentId: string; name: string; folded: boolean; ticked: number; total: number }
  | { kind: "chat"; key: string; chat: ProjectShareChat; agentName: string; startedName?: string }
  | { kind: "archived"; key: string; count: number; folded: boolean }
  | { kind: "section"; key: string };

export const ARCHIVED_GROUP_KEY = "group:archived";
export const AGENT_ROW_HEIGHT = 36;
export const CHAT_ROW_HEIGHT = 40;

export function emptySelection(): PickSelection {
  return { main: new Set(), tasks: new Set() };
}

export function selectionOf(chats: ProjectShareChats): PickSelection {
  return chats.all ? emptySelection() : { main: new Set(chats.main), tasks: new Set(chats.tasks) };
}

export function chatsOfSelection(selection: PickSelection): ProjectShareChats {
  return { all: false, main: [...selection.main], tasks: [...selection.tasks] };
}

export function chatKey(chat: Pick<ProjectShareChat, "agentId" | "taskId">): string {
  return chat.taskId === null ? `main:${chat.agentId}` : `task:${chat.taskId}`;
}

export function isPicked(selection: PickSelection, chat: ProjectShareChat): boolean {
  return chat.taskId === null ? selection.main.has(chat.agentId) : selection.tasks.has(chat.taskId);
}

export function pickedCount(selection: PickSelection): number {
  return selection.main.size + selection.tasks.size;
}

export function toggleChats(
  selection: PickSelection,
  chats: readonly ProjectShareChat[],
  on: boolean,
  room: number = PROJECT_SHARE_LIMITS.chatsPerEntry,
): PickSelection {
  const main = new Set(selection.main);
  const tasks = new Set(selection.tasks);
  let free = room - main.size - tasks.size;
  for (const chat of chats) {
    const set = chat.taskId === null ? main : tasks;
    const id = chat.taskId ?? chat.agentId;
    if (!on) set.delete(id);
    else if (!set.has(id) && free > 0) {
      set.add(id);
      free -= 1;
    }
  }
  return { main, tasks };
}

export function overLimit(selection: PickSelection): boolean {
  return pickedCount(selection) >= PROJECT_SHARE_LIMITS.chatsPerEntry;
}

/** The chats that a search shows: a chat matches by its title, the main chat of an agent by the name of the agent. */
export function chatsOfSearch(
  chats: readonly ProjectShareChat[],
  query: string,
  agentNames: ReadonlyMap<string, string>,
): ProjectShareChat[] {
  const wanted = query.trim().toLowerCase();
  if (wanted === "") return [...chats];
  return chats.filter((chat) =>
    (chat.taskId === null ? (agentNames.get(chat.agentId) ?? "") : chat.title).toLowerCase().includes(wanted),
  );
}

export function buildPickRows(
  chats: readonly ProjectShareChat[],
  selection: PickSelection,
  context: PickContext,
): PickRow[] {
  const query = context.query.trim().toLowerCase();
  const visible = chats.filter((chat) => {
    if (context.excludeStartedBy && context.startedOf(chat).some((id) => context.excludeStartedBy?.has(id)))
      return false;
    if (query === "") return true;
    const title = chat.taskId === null ? (context.agentNames.get(chat.agentId) ?? "") : chat.title;
    return title.toLowerCase().includes(query);
  });
  const rows: PickRow[] = [];
  const order: string[] = [];
  const byAgent = new Map<string, ProjectShareChat[]>();
  for (const chat of chats) {
    if (!byAgent.has(chat.agentId)) {
      byAgent.set(chat.agentId, []);
      order.push(chat.agentId);
    }
  }
  for (const chat of visible) if (!chat.archived) byAgent.get(chat.agentId)?.push(chat);
  for (const agentId of order) {
    const own = byAgent.get(agentId) ?? [];
    const name = context.agentNames.get(agentId) ?? agentId;
    if (own.length === 0 && query !== "") continue;
    const folded = context.folded.has(agentId);
    rows.push({
      kind: "agent",
      key: `agent:${agentId}`,
      agentId,
      name,
      folded,
      ticked: own.filter((chat) => isPicked(selection, chat)).length,
      total: own.length,
    });
    if (!folded) for (const chat of own) rows.push({ kind: "chat", key: chatKey(chat), chat, agentName: name });
  }
  const archived = visible.filter((chat) => chat.archived);
  if (archived.length > 0) {
    const folded = context.folded.has(ARCHIVED_GROUP_KEY);
    rows.push({ kind: "archived", key: ARCHIVED_GROUP_KEY, count: archived.length, folded });
    if (!folded)
      for (const chat of archived)
        rows.push({ kind: "chat", key: chatKey(chat), chat, agentName: context.agentNames.get(chat.agentId) ?? "" });
  }
  return rows;
}

export function isRowKind<K extends PickRow["kind"]>(row: PickRow, kind: K): row is Extract<PickRow, { kind: K }> {
  return row.kind === kind;
}

export function rowHeight(row: PickRow) {
  return row.kind === "chat" ? CHAT_ROW_HEIGHT : AGENT_ROW_HEIGHT;
}

export function chatsOfAgent(chats: readonly ProjectShareChat[], agentId: string): ProjectShareChat[] {
  return chats.filter((chat) => chat.agentId === agentId && !chat.archived);
}
