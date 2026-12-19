import type { ChatGuestView } from "@codebot/contracts/ipc";
import { currentText } from "@codebot/ui/text";
import { createEffect, createStore, onSettled, untrack } from "solid-js";
import { type GuestViewFailure, guestViewFailure } from "./guest-chat-state";

export const GUEST_STALL_MS = 10_000;
const RETRY_FIRST_MS = 5_000;
const RETRY_LAST_MS = 30_000;

interface GuestChatLoadState {
  view: ChatGuestView | null;
  failure: GuestViewFailure;
  stalled: boolean;
}

export function createGuestChatLoad(env: {
  read: () => Promise<ChatGuestView>;
  key: () => string | null;
  focused: () => boolean;
  onView: (view: ChatGuestView, late: boolean) => void;
}) {
  const [state, setState] = createStore<GuestChatLoadState>({ view: null, failure: "none", stalled: false });
  let generation = 0;
  let retryMs = RETRY_FIRST_MS;
  let retryTimer: ReturnType<typeof setTimeout> | undefined;
  let stallTimer: ReturnType<typeof setTimeout> | undefined;

  function stopTimers(): void {
    clearTimeout(retryTimer);
    clearTimeout(stallTimer);
    retryTimer = undefined;
    stallTimer = undefined;
  }

  function retryLater(): void {
    clearTimeout(retryTimer);
    retryTimer = setTimeout(() => void load(), retryMs);
    retryMs = Math.min(retryMs * 2, RETRY_LAST_MS);
  }

  function watchForSilence(): void {
    stallTimer ??= setTimeout(() => {
      setState((draft) => {
        draft.stalled = true;
      });
      retryLater();
    }, GUEST_STALL_MS);
  }

  async function load(): Promise<void> {
    const current = ++generation;
    const first = state.view === null;
    clearTimeout(retryTimer);
    if (first && state.failure === "none") {
      if (state.stalled) retryLater();
      else watchForSilence();
    }
    try {
      const view = await env.read();
      if (current !== generation) return;
      const late = first && (state.failure !== "none" || state.stalled);
      stopTimers();
      retryMs = RETRY_FIRST_MS;
      setState((draft) => {
        draft.view = view;
        draft.failure = "none";
        draft.stalled = false;
      });
      env.onView(view, late);
    } catch (error) {
      if (current !== generation) return;
      const failure = guestViewFailure(
        error,
        currentText().errorMessage(error, currentText().t("guest-chat.failed.title")),
      );
      stopTimers();
      setState((draft) => {
        draft.failure = failure;
        draft.stalled = false;
      });
      if (first && (failure === "failed" || failure === "waiting")) retryLater();
    }
  }

  function start(key: string | null): void {
    generation += 1;
    stopTimers();
    retryMs = RETRY_FIRST_MS;
    setState((draft) => {
      draft.stalled = false;
    });
    if (key) void load();
  }

  createEffect(env.key, (key) => untrack(() => start(key)));
  onSettled(() => {
    const focus = () => {
      if (env.key() && env.focused()) void load();
    };
    window.addEventListener("focus", focus);
    return () => {
      generation += 1;
      stopTimers();
      window.removeEventListener("focus", focus);
    };
  });
  return { state, reload: load };
}
