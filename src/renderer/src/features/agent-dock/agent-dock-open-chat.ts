import type { AgentDockMessage, AgentDockPresentation, AgentDockSeatRef } from "@codebot/contracts/ipc";
import { agentDockSeatKey } from "@codebot/ui/features/agent-dock/AgentDock";
import { DRAFT_THREAD_ID } from "@codebot/ui/features/conversation/threads/thread-types";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, onCleanup, untrack } from "solid-js";
import type { AgentDockHistory } from "./agent-dock-history";
import { agentDockPort } from "./agent-dock-port";

const RETRY_MS = 5_000;

interface OpenChat {
  key: string;
  serverId: string;
  seat: AgentDockSeatRef;
  taskId: string | undefined;
}

interface ReadChat extends AgentDockHistory {
  key: string;
}

export function dockMessages(
  published: readonly AgentDockMessage[],
  read: readonly AgentDockMessage[],
): { messages: readonly AgentDockMessage[]; behind: boolean } {
  const last = read.at(-1);
  if (!last) return { messages: published, behind: false };
  const lastAt = published.findIndex((message) => message.id === last.id);
  const same = published[lastAt];
  if (!same || same.body.length < last.body.length) return { messages: read, behind: true };
  const firstAt = published.findIndex((message) => message.id === read[0]?.id);
  if (firstAt >= 0 || published.length >= read.length) return { messages: published, behind: false };
  return { messages: [...read.slice(0, -1), ...published.slice(lastAt)], behind: false };
}

export function createAgentDockOpenChat(presentation: () => AgentDockPresentation | null) {
  const { t, errorMessage, sourceText } = useText();
  const [seat, setSeat] = createSignal<AgentDockSeatRef | null>(null);
  const [history, setHistory] = createSignal<ReadChat | null>(null);
  const [problem, setProblem] = createSignal<{ key: string; text: string } | null>(null);
  const open = createMemo(
    (): OpenChat | null => {
      const value = presentation();
      const current = seat();
      if (!value || !current) return null;
      const chat = value.chats.find((item) => agentDockSeatKey(item.seat) === agentDockSeatKey(current));
      if (chat?.threads?.activeId === DRAFT_THREAD_ID) return null;
      const taskId = chat?.thread?.taskId;
      return {
        key: JSON.stringify([value.serverId, agentDockSeatKey(current), taskId ?? null]),
        serverId: value.serverId,
        seat: current,
        taskId,
      };
    },
    { equals: (left, right) => left?.key === right?.key },
  );
  let disposed = false;
  let reading = false;
  let again = false;
  let retry: ReturnType<typeof setTimeout> | undefined;

  const isOpen = (key: string) => !disposed && untrack(open)?.key === key;

  async function showConnection(chat: OpenChat): Promise<void> {
    const servers = await agentDockPort().servers.list();
    const server = servers.find((item) => item.id === chat.serverId);
    if (!isOpen(chat.key) || !server || server.kind === "local" || server.state === "online") return;
    setProblem({ key: chat.key, text: t("agent.dock.notConnected", { server: server.name }) });
  }

  async function read(): Promise<void> {
    const chat = untrack(open);
    if (!chat || disposed) return;
    if (reading) {
      again = true;
      return;
    }
    clearTimeout(retry);
    reading = true;
    again = false;
    void showConnection(chat).catch(() => undefined);
    try {
      const { readAgentDockHistory } = await import("./agent-dock-history");
      const next = await readAgentDockHistory(agentDockPort(), {
        serverId: chat.serverId,
        seat: chat.seat,
        taskId: chat.taskId,
        ownSenderIds: new Set(untrack(presentation)?.ownSenderIds ?? []),
        localize: sourceText,
      });
      if (isOpen(chat.key)) {
        setHistory({ key: chat.key, ...next });
        setProblem(null);
      }
    } catch (error) {
      if (isOpen(chat.key)) {
        setProblem({ key: chat.key, text: errorMessage(error, t("agent.dock.historyFailed")) });
        retry = setTimeout(() => void read(), RETRY_MS);
      }
    } finally {
      reading = false;
      if (again || (untrack(open) && !isOpen(chat.key))) void read();
    }
  }

  createEffect(open, (chat) => {
    clearTimeout(retry);
    if (!chat) {
      setHistory(null);
      setProblem(null);
      return;
    }
    void read();
  });
  onCleanup(() => {
    disposed = true;
    clearTimeout(retry);
  });

  const current = <Value extends { key: string }>(value: Value | null) => (value?.key === open()?.key ? value : null);

  return {
    seat: () => open()?.seat ?? null,
    setSeat: (next: AgentDockSeatRef | null) => setSeat(next),
    refresh: () => void read(),
    covers: (value: AgentDockSeatRef) => {
      const chat = open();
      return chat !== null && agentDockSeatKey(chat.seat) === agentDockSeatKey(value);
    },
    history: () => current(history()),
    problem: () => current(problem())?.text ?? null,
  };
}
