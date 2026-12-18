import type { ProjectShareChat, ProjectShareChatsPage } from "@codebot/contracts/ipc";
import { createStore, untrack } from "solid-js";

export interface ShareChatsPort {
  listShareChats(input: { projectId: string; cursor?: string }): Promise<ProjectShareChatsPage>;
}

interface PagerState {
  chats: ProjectShareChat[];
  nextCursor: string | null;
  total: number;
  phase: "loading" | "ready" | "error";
  loadingMore: boolean;
  moreFailed: boolean;
}

export function createShareChatPager(port: ShareChatsPort, projectId: string) {
  const [state, setState] = createStore<PagerState>({
    chats: [],
    nextCursor: null,
    total: 0,
    phase: "loading",
    loadingMore: false,
    moreFailed: false,
  });
  let generation = 0;

  async function first(): Promise<void> {
    const mine = ++generation;
    setState((current) => {
      current.phase = "loading";
      current.moreFailed = false;
    });
    try {
      const page = await port.listShareChats({ projectId });
      if (mine !== generation) return;
      setState((current) => {
        current.chats = page.chats;
        current.nextCursor = page.nextCursor;
        current.total = page.total;
        current.phase = "ready";
      });
    } catch {
      if (mine !== generation) return;
      setState((current) => {
        current.phase = "error";
      });
    }
  }

  let inFlight: Promise<void> | null = null;

  function more(): Promise<void> {
    const cursor = untrack(() => state.nextCursor);
    if (inFlight) return inFlight;
    if (cursor === null) return Promise.resolve();
    const mine = generation;
    setState((current) => {
      current.loadingMore = true;
      current.moreFailed = false;
    });
    inFlight = port.listShareChats({ projectId, cursor }).then(
      (page) => {
        inFlight = null;
        if (mine !== generation) return;
        setState((current) => {
          const known = new Set(current.chats.map((chat) => `${chat.agentId}:${chat.taskId}`));
          current.chats = [
            ...current.chats,
            ...page.chats.filter((chat) => !known.has(`${chat.agentId}:${chat.taskId}`)),
          ];
          current.nextCursor = page.nextCursor;
          current.total = page.total;
          current.loadingMore = false;
        });
      },
      () => {
        inFlight = null;
        if (mine !== generation) return;
        setState((current) => {
          current.loadingMore = false;
          current.moreFailed = true;
        });
      },
    );
    return inFlight;
  }

  async function all(): Promise<boolean> {
    while (untrack(() => state.nextCursor) !== null) {
      await more();
      if (untrack(() => state.moreFailed)) return false;
    }
    return true;
  }

  return { state, first, more, all };
}

export type ShareChatPager = ReturnType<typeof createShareChatPager>;
