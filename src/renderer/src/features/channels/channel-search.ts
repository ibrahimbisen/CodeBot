import type { ChannelMessage, ChannelPage } from "@codebot/contracts/ipc";

export const CHANNEL_SEARCH_PAGE_LIMIT = 200;

export interface ChannelSearchResult {
  messageIds: string[];
  total: number;
}

function entryMatches(entry: ChannelMessage, terms: readonly string[]): boolean {
  if (entry.superseded) return false;
  const names = (entry.message.attachments ?? []).map((file) => file.name).join("\n");
  const text = `${entry.message.text}\n${names}`.toLocaleLowerCase();
  return terms.every((term) => text.includes(term));
}

export async function searchChannelMessages(
  read: (beforeSequence: number | undefined) => Promise<ChannelPage>,
  query: string,
): Promise<ChannelSearchResult> {
  const terms = query.trim().toLocaleLowerCase().split(/\s+/u).filter(Boolean);
  if (terms.length === 0) return { messageIds: [], total: 0 };
  const found = new Map<string, number>();
  let before: number | undefined;
  for (let pages = 0; pages < CHANNEL_SEARCH_PAGE_LIMIT; pages += 1) {
    const page = await read(before);
    for (const entry of page.messages) if (entryMatches(entry, terms)) found.set(entry.id, entry.sequence);
    if (page.olderCursor === null || page.olderCursor === before) break;
    before = page.olderCursor;
  }
  const messageIds = [...found].sort((left, right) => right[1] - left[1]).map(([id]) => id);
  return { messageIds, total: messageIds.length };
}
