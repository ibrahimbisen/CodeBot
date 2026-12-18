import type { ChatGuestView } from "@codebot/contracts/ipc";
import { currentText } from "@codebot/ui/text";
import { createEffect, createStore, onSettled, untrack } from "solid-js";
import {
  type GuestViewFailure,
  guestViewFailure,
  rememberGuestHostName,
  setGuestSelfMemberId,
} from "./guest-chat-state";

interface GuestChatLoadState {
  view: ChatGuestView | null;
  failure: GuestViewFailure;
}

export function createGuestChatLoad(env: {
  serverId: () => string | undefined;
  read: () => Promise<ChatGuestView>;
  key: () => string | null;
}) {
  const [state, setState] = createStore<GuestChatLoadState>({ view: null, failure: "none" });
  let generation = 0;
  async function load(): Promise<void> {
    const current = ++generation;
    try {
      const view = await env.read();
      if (current !== generation) return;
      setState((draft) => {
        draft.view = view;
        draft.failure = "none";
      });
      setGuestSelfMemberId(view.memberId);
      const serverId = env.serverId();
      if (serverId) rememberGuestHostName(serverId, view.hostName);
    } catch (error) {
      if (current !== generation) return;
      const failure = guestViewFailure(
        error,
        currentText().errorMessage(error, currentText().t("guest-chat.failed.title")),
      );
      setState((draft) => {
        draft.failure = failure;
      });
    }
  }
  createEffect(env.key, (key) => {
    if (key) void untrack(load);
  });
  onSettled(() => {
    const focus = () => {
      if (env.key()) void load();
    };
    window.addEventListener("focus", focus);
    return () => {
      generation += 1;
      window.removeEventListener("focus", focus);
      setGuestSelfMemberId(null);
    };
  });
  return { state, reload: load };
}
