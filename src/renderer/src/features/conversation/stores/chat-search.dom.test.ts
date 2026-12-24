import { createRoot, createSignal, flush } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ChatSearchMatch } from "../chat-search";
import { createSearchStore } from "./search-store";

let dispose: () => void = () => undefined;

function open(found: string[]) {
  const onSearchMessages = vi.fn(async (_query: string) => ({ messageIds: found, total: found.length }));
  const onOpenSearchMessage = vi.fn(async (_messageId: string) => undefined);
  return createRoot((end) => {
    dispose = end;
    const [messages, setMessages] = createSignal([{ id: "m1", body: "answer" }]);
    const [isOpen, setOpen] = createSignal(false);
    const [query, setQuery] = createSignal("");
    const [index, setIndex] = createSignal(-1);
    const [matches, setMatches] = createSignal<ChatSearchMatch[]>([]);
    const [ids, setIds] = createSignal<string[]>([]);
    const [total, setTotal] = createSignal(0);
    const store = createSearchStore({
      props: {
        get messages() {
          return messages();
        },
        onSearchMessages,
        onOpenSearchMessage,
      },
      chatSearchOpen: isOpen,
      chatSearchQuery: query,
      activeChatSearchIndex: index,
      scrollElement: () => undefined,
      revealMatch: () => undefined,
      setChatSearchOpen: setOpen,
      setChatSearchQuery: setQuery,
      chatSearchMatches: matches,
      setChatSearchMatches: setMatches,
      chatSearchMessageIds: ids,
      setChatSearchMessageIds: setIds,
      setChatSearchTotal: setTotal,
      setActiveChatSearchIndex: setIndex,
    });
    return { store, onSearchMessages, onOpenSearchMessage, setMessages, setQuery, setOpen, total };
  });
}

describe("search in a chat", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    dispose();
    vi.useRealTimers();
  });

  it("finds messages while an answer streams", async () => {
    const chat = open(["m0"]);
    chat.setOpen(true);
    chat.setQuery("needle");
    flush();
    for (let part = 0; part < 20; part += 1) {
      await vi.advanceTimersByTimeAsync(50);
      chat.setMessages([{ id: "m1", body: `answer ${part}` }]);
      flush();
    }
    expect(chat.onSearchMessages.mock.calls).toEqual([["needle"]]);
    expect(chat.onOpenSearchMessage.mock.calls).toEqual([["m0"]]);
    expect(chat.total()).toBe(1);
  });

  it("asks only for the last text and for nothing after it closes", async () => {
    const chat = open(["m0"]);
    chat.setOpen(true);
    chat.setQuery("nee");
    flush();
    await vi.advanceTimersByTimeAsync(100);
    chat.setQuery("needle");
    flush();
    await vi.advanceTimersByTimeAsync(400);
    expect(chat.onSearchMessages.mock.calls).toEqual([["needle"]]);
    chat.setQuery("other");
    flush();
    chat.store.closeChatSearch(false);
    flush();
    await vi.advanceTimersByTimeAsync(400);
    expect(chat.onSearchMessages).toHaveBeenCalledTimes(1);
  });
});
