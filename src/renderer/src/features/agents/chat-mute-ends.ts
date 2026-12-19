import { isDynamicRecord } from "@codebot/contracts/runtime-values";

/**
 * The end time of a timed mute on a joined server. The host of a joined server keeps only the level `nothing`, so
 * this app keeps the end time and turns the mute off when it comes. The own server of this computer keeps its end
 * times itself (`until` in the level store).
 */
const STORAGE_KEY = "codebot.chatMuteEnds.v1";

export type ChatMuteEnds = Record<string, number>;

export function muteEndKey(serverId: string, chatId: string): string {
  return `${serverId}\n${chatId}`;
}

export function readChatMuteEnds(storage: Pick<Storage, "getItem"> = localStorage): ChatMuteEnds {
  try {
    const parsed = JSON.parse(storage.getItem(STORAGE_KEY) ?? "{}");
    if (!isDynamicRecord(parsed)) return {};
    return Object.fromEntries(
      Object.entries(parsed).filter(
        (entry): entry is [string, number] => typeof entry[1] === "number" && Number.isFinite(entry[1]),
      ),
    );
  } catch {
    return {};
  }
}

export function writeChatMuteEnds(ends: ChatMuteEnds, storage: Pick<Storage, "setItem"> = localStorage): void {
  try {
    storage.setItem(STORAGE_KEY, JSON.stringify(ends));
  } catch {
    // The mute then lasts until the person turns it off.
  }
}

export interface ChatMuteReview {
  /** Chats of this server whose time is over and that are still muted: turn them on. */
  expired: string[];
  /** Chats of this server that stay muted: [chat, end]. */
  pending: [string, number][];
  /** The entries to keep in the store (other servers, and the pending ones). */
  kept: ChatMuteEnds;
}

/** Compares the stored end times of one server with the chats that are muted now. */
export function reviewChatMuteEnds(
  ends: ChatMuteEnds,
  serverId: string,
  muted: ReadonlySet<string>,
  now: number,
): ChatMuteReview {
  const prefix = `${serverId}\n`;
  const review: ChatMuteReview = { expired: [], pending: [], kept: {} };
  for (const [key, end] of Object.entries(ends)) {
    if (!key.startsWith(prefix)) {
      review.kept[key] = end;
      continue;
    }
    const chatId = key.slice(prefix.length);
    // The person turned the mute off in another way, or the end passed while the app was closed.
    if (!muted.has(chatId)) continue;
    if (end <= now) review.expired.push(chatId);
    else {
      review.pending.push([chatId, end]);
      review.kept[key] = end;
    }
  }
  return review;
}
