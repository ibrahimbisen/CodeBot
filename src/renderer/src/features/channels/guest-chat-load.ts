import type { ChatGuestView } from "@codebot/contracts/ipc";
import { currentText } from "@codebot/ui/text";
import { createEffect, createStore, onSettled, untrack } from "solid-js";
import { type GuestViewFailure, guestViewFailure } from "./guest-chat-state";

interface GuestChatLoadState {
  view: ChatGuestView | null;
  failure: GuestViewFailure;
}

export function createGuestChatLoad(env: {
  read: () => Promise<ChatGuestView>;
  key: () => string | null;
  focused: () => boolean;
  onView: (view: ChatGuestView) => void;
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
      env.onView(view);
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
      if (env.key() && env.focused()) void load();
    };
    window.addEventListener("focus", focus);
    return () => {
      generation += 1;
      window.removeEventListener("focus", focus);
    };
  });
  return { state, reload: load };
}
