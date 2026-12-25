import { CONVERSATION_SNAPSHOT_MESSAGE_LIMIT, type ConversationPage } from "@codebot/contracts/ipc";

export type ConversationPageMerge = "replace" | "older" | "latest";
export type ConversationWindowMode = "latest" | "around";

export function windowModeOfPage(
  page: readonly { id: string }[],
  newestId: string | undefined,
): ConversationWindowMode {
  return newestId !== undefined && page.some((message) => message.id === newestId) ? "latest" : "around";
}

export function mergeConversationPage<Message extends { id: string }>(
  loaded: readonly Message[],
  page: readonly Message[],
  merge: ConversationPageMerge,
): Message[] {
  if (merge === "replace") return [...page];
  const pageIds = new Set(page.map((message) => message.id));
  if (merge === "latest") {
    const firstShared = loaded.findIndex((message) => pageIds.has(message.id));
    if (firstShared !== -1) return [...loaded.slice(0, firstShared), ...page];
  }
  const kept = loaded.filter((message) => !pageIds.has(message.id));
  return merge === "older" ? [...page, ...kept] : [...kept, ...page];
}

export function missingReplyOriginals(page: Pick<ConversationPage, "messages" | "references">): Record<string, true> {
  const pageIds = new Set(page.messages.map((message) => message.id));
  const missing: Record<string, true> = {};
  for (const { replyToMessageId } of page.messages) {
    if (replyToMessageId && !pageIds.has(replyToMessageId) && !(replyToMessageId in page.references)) {
      missing[replyToMessageId] = true;
    }
  }
  return missing;
}

/**
 * The place in `shown` (the messages of the snapshot as a window shows them) from which on no message of the chat is
 * missing. Before the newest hundred the host keeps only the old messages that still wait. Undefined: the snapshot is
 * the whole chat.
 */
export function snapshotStart(
  { messages, hasOlder }: { messages: readonly { id: string }[]; hasOlder?: boolean | undefined },
  shown: readonly { id: string; itemIds?: string[] }[],
): number | undefined {
  const start = messages.length - CONVERSATION_SNAPSHOT_MESSAGE_LIMIT;
  if (start < 0) return hasOlder ? 0 : undefined;
  const waiting = new Set(messages.slice(0, start).map((message) => message.id));
  const place = shown.findIndex((message) => !waiting.has(message.itemIds?.at(-1) ?? message.id));
  return place === -1 ? shown.length : place;
}

export function windowedSnapshotMessages<Message extends { id: string }>(
  loaded: readonly Message[],
  snapshot: readonly Message[],
  window: { mode: ConversationWindowMode; start: number | undefined },
): Message[] {
  if (window.start === undefined) return [...snapshot];
  const newest = snapshot.slice(window.start);
  const newestIds = new Set(newest.map((message) => message.id));
  const loadedIds = new Set(loaded.map((message) => message.id));
  const firstShared = loaded.findIndex((message) => newestIds.has(message.id));
  if (window.mode === "latest" && firstShared === -1) return newest;
  const waiting = new Map<string, Message[]>();
  let place: Message[] | undefined;
  for (const message of snapshot.slice(0, window.start)) {
    if (loadedIds.has(message.id)) {
      place = [message];
      waiting.set(message.id, place);
    } else if (window.mode === "latest") place?.push(message);
  }
  const older = loaded
    .slice(0, firstShared === -1 ? loaded.length : firstShared)
    .flatMap((message) => waiting.get(message.id) ?? [message]);
  if (window.mode === "around") return [...older, ...newest.filter((message) => loadedIds.has(message.id))];
  const firstSharedId = loaded[firstShared]?.id;
  return [...older, ...newest.slice(newest.findIndex((message) => message.id === firstSharedId))];
}
