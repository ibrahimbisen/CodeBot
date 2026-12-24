import type { AgentMessage } from "@codebot/ui/data";
import { prefersReducedMotion } from "@codebot/ui/utils";
import { createEffect, onCleanup } from "solid-js";
import { matchesShortcut } from "../../../keyboard-shortcut-preference";
import type { ChatSearchMatch } from "../chat-search";
import { clearChatSearchHighlights, findChatSearchMatches, renderChatSearchHighlights } from "../chat-search";
import type { ConversationProps } from "../conversation-types";

export interface SearchStoreDeps {
  props: Pick<ConversationProps, "onSearchMessages" | "onOpenSearchMessage"> & {
    messages: readonly Pick<AgentMessage, "id" | "body" | "items">[];
  };
  chatSearchOpen: () => boolean;
  chatSearchQuery: () => string;
  activeChatSearchIndex: () => number;
  scrollElement: () => HTMLElement | undefined;
  revealMatch: () => void;
  setChatSearchOpen: (open: boolean) => void;
  setChatSearchQuery: (query: string) => void;
  chatSearchMatches: () => ChatSearchMatch[];
  setChatSearchMatches: (matches: ChatSearchMatch[]) => void;
  chatSearchMessageIds: () => string[];
  setChatSearchMessageIds: (ids: string[]) => void;
  setChatSearchTotal: (total: number) => void;
  setActiveChatSearchIndex: (update: number | ((current: number) => number)) => void;
}

export function createSearchStore(deps: SearchStoreDeps) {
  let chatSearchInput: HTMLInputElement | undefined;
  let chatSearchReturnFocus: HTMLElement | undefined;

  let chatSearchFrame: number | undefined;
  let chatSearchTimer: ReturnType<typeof setTimeout> | undefined;
  let chatSearchRequest = 0;
  let lastChatSearchQuery = "";
  let shownMessage: { root: HTMLElement; query: string; messageId: string } | undefined;
  let shownMessageObserver: MutationObserver | undefined;
  let shownMessageFrame: number | undefined;
  let revealedMatch: string | undefined;

  const highlightIsCurrent = (): boolean => {
    const matches = deps.chatSearchMatches();
    return matches.length > 0 && matches.every((match) => match.message.isConnected && !match.range.collapsed);
  };

  const highlightShownMessage = (): void => {
    shownMessageFrame = undefined;
    if (!shownMessage || highlightIsCurrent()) return;
    const matches = findChatSearchMatches(shownMessage.root, shownMessage.query, shownMessage.messageId);
    if (matches.length > 0 || deps.chatSearchMatches().length > 0) deps.setChatSearchMatches(matches);
  };

  const queueShownMessageHighlight = (): void => {
    shownMessageFrame ??= requestAnimationFrame(highlightShownMessage);
  };

  const stopShowingMessage = (): void => {
    shownMessageObserver?.disconnect();
    shownMessageObserver = undefined;
    if (shownMessageFrame !== undefined) cancelAnimationFrame(shownMessageFrame);
    shownMessageFrame = undefined;
    shownMessage = undefined;
  };

  const showMessage = (root: HTMLElement, query: string, messageId: string): void => {
    if (shownMessage?.root === root && shownMessage.query === query && shownMessage.messageId === messageId) {
      queueShownMessageHighlight();
      return;
    }
    stopShowingMessage();
    revealedMatch = undefined;
    deps.setChatSearchMatches([]);
    shownMessage = { root, query, messageId };
    shownMessageObserver = new MutationObserver(queueShownMessageHighlight);
    shownMessageObserver.observe(root, { childList: true, subtree: true });
    queueShownMessageHighlight();
  };

  createEffect(
    () => {
      const open = deps.chatSearchOpen();
      const query = deps.chatSearchQuery();
      return {
        open,
        query,
        messageSignature:
          open && query.trim()
            ? deps.props.messages
                .map((message) => `${message.id}:${message.body}:${message.items?.join("\u0000") ?? ""}`)
                .join("\u0001")
            : "",
        remoteMessageIds: deps.chatSearchMessageIds(),
        activeRemoteIndex: deps.activeChatSearchIndex(),
      };
    },
    ({ open, query, remoteMessageIds, activeRemoteIndex }) => {
      if (chatSearchFrame !== undefined) cancelAnimationFrame(chatSearchFrame);
      const queryChanged = query !== lastChatSearchQuery;
      if (queryChanged || !open) clearTimeout(chatSearchTimer);
      lastChatSearchQuery = query;
      if (!open || !query.trim()) {
        chatSearchRequest += 1;
        stopShowingMessage();
        deps.setChatSearchMatches([]);
        if (remoteMessageIds.length > 0) deps.setChatSearchMessageIds([]);
        deps.setChatSearchTotal(0);
        deps.setActiveChatSearchIndex(-1);
        clearChatSearchHighlights();
        return;
      }
      if (deps.props.onSearchMessages) {
        if (queryChanged) {
          const request = ++chatSearchRequest;
          chatSearchTimer = setTimeout(() => {
            void deps.props
              .onSearchMessages?.(query)
              .then((result) => {
                if (request !== chatSearchRequest) return;
                deps.setChatSearchMessageIds(result.messageIds);
                deps.setChatSearchTotal(result.total);
                const index = result.messageIds.length > 0 ? 0 : -1;
                deps.setActiveChatSearchIndex(index);
                const messageId = result.messageIds[index];
                if (messageId) void deps.props.onOpenSearchMessage?.(messageId);
              })
              .catch(() => {
                if (request !== chatSearchRequest) return;
                deps.setChatSearchMessageIds([]);
                deps.setChatSearchTotal(0);
                deps.setActiveChatSearchIndex(-1);
              });
          }, 150);
        }
        const activeMessageId = remoteMessageIds[activeRemoteIndex];
        const scrollElement = deps.scrollElement();
        if (scrollElement && activeMessageId) showMessage(scrollElement, query, activeMessageId);
        else stopShowingMessage();
        return;
      }
      chatSearchFrame = requestAnimationFrame(() => {
        chatSearchFrame = undefined;
        const scrollElement = deps.scrollElement();
        if (!scrollElement) return;
        const matches = findChatSearchMatches(scrollElement, query);
        deps.setChatSearchMatches(matches);
        deps.setActiveChatSearchIndex((current) => {
          if (matches.length === 0) return -1;
          if (queryChanged || current < 0) return 0;
          return Math.min(current, matches.length - 1);
        });
      });
    },
  );

  createEffect(
    () => ({
      open: deps.chatSearchOpen(),
      matches: deps.chatSearchMatches(),
      activeIndex: deps.activeChatSearchIndex(),
    }),
    ({ open, matches, activeIndex }) => {
      if (!open) return;
      const renderedIndex = deps.props.onSearchMessages ? 0 : activeIndex;
      renderChatSearchHighlights(matches, renderedIndex);
      const match = matches[renderedIndex];
      if (!match) return;
      if (shownMessage) {
        const matchKey = `${activeIndex}:${shownMessage.messageId}`;
        if (revealedMatch === matchKey) return;
        revealedMatch = matchKey;
      }
      deps.revealMatch();
      match.message.scrollIntoView({
        behavior: prefersReducedMotion() ? "auto" : "smooth",
        block: "center",
        inline: "nearest",
      });
    },
  );

  onCleanup(() => {
    chatSearchRequest += 1;
    stopShowingMessage();
    if (chatSearchFrame !== undefined) cancelAnimationFrame(chatSearchFrame);
    if (chatSearchTimer !== undefined) clearTimeout(chatSearchTimer);
    clearChatSearchHighlights();
  });

  function openChatSearch(): void {
    if (!deps.chatSearchOpen() && document.activeElement instanceof HTMLElement) {
      chatSearchReturnFocus = document.activeElement;
    }
    deps.setChatSearchOpen(true);
    requestAnimationFrame(() => {
      chatSearchInput?.focus();
      chatSearchInput?.select();
    });
  }

  function closeChatSearch(restoreFocus = true): void {
    chatSearchRequest += 1;
    stopShowingMessage();
    deps.setChatSearchOpen(false);
    deps.setChatSearchQuery("");
    deps.setChatSearchMatches([]);
    deps.setChatSearchMessageIds([]);
    deps.setChatSearchTotal(0);
    deps.setActiveChatSearchIndex(-1);
    clearChatSearchHighlights();
    const returnFocus = chatSearchReturnFocus;
    if (restoreFocus && returnFocus?.isConnected) {
      requestAnimationFrame(() => returnFocus.focus());
    }
    chatSearchReturnFocus = undefined;
  }

  function moveChatSearch(direction: 1 | -1): void {
    const remoteIds = deps.chatSearchMessageIds();
    const total = deps.props.onSearchMessages ? remoteIds.length : deps.chatSearchMatches().length;
    if (total === 0) return;
    deps.setActiveChatSearchIndex((current) => {
      const next = (current + direction + total) % total;
      if (deps.props.onSearchMessages) {
        const messageId = remoteIds[next];
        if (messageId) void deps.props.onOpenSearchMessage?.(messageId);
      }
      return next;
    });
  }

  function handleChatSearchShortcut(event: KeyboardEvent): void {
    if (event.defaultPrevented) return;
    const primaryModifier = event.metaKey || event.ctrlKey;
    const key = event.key.toLocaleLowerCase();
    if (matchesShortcut(event, "searchChat")) {
      event.preventDefault();
      event.stopPropagation();
      openChatSearch();
      return;
    }
    if (!deps.chatSearchOpen() || !primaryModifier || event.altKey || key !== "g") return;
    event.preventDefault();
    event.stopPropagation();
    moveChatSearch(event.shiftKey ? -1 : 1);
  }

  const setChatSearchInputElement = (element: HTMLInputElement) => {
    chatSearchInput = element;
  };

  return {
    openChatSearch,
    closeChatSearch,
    moveChatSearch,
    handleChatSearchShortcut,
    setChatSearchInputElement,
  };
}
