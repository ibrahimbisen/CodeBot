import type { ChatRewindOffer, ChatRewindUndo, CodeBotDesktopApi } from "@codebot/contracts/ipc";
import type { AgentMessage } from "@codebot/ui/data";
import { type Accessor, createEffect, createSignal } from "solid-js";
import { PENDING_SEND_ID_PREFIX } from "./stores/pending-send-store";

export type ConversationRewindPort = Pick<
  CodeBotDesktopApi["agent"],
  "readChatRewind" | "rewindChat" | "undoChatRewind"
>;

export interface ConversationRewind {
  available: (message: AgentMessage) => boolean;
  target: Accessor<AgentMessage | null>;
  ask: (message: AgentMessage) => void;
  close: () => void;
  plan: (message: AgentMessage) => Promise<ChatRewindOffer | null>;
  run: (message: AgentMessage) => Promise<void>;
  failedMessage: Accessor<AgentMessage | null>;
  undo: Accessor<ChatRewindUndo | null>;
  runUndo: () => Promise<void>;
}

export interface ConversationRewindOptions {
  agentId: Accessor<string | undefined>;
  serverId: Accessor<string>;
  supported: Accessor<boolean>;
  messages: Accessor<readonly AgentMessage[]>;
  waitingIds: Accessor<ReadonlySet<string>>;
  activeTurnId: Accessor<string | null | undefined>;
  failedTurnId: Accessor<string | undefined>;
  port: () => ConversationRewindPort;
  reload: (agentId: string) => Promise<void>;
}

export function canRewindToMessage(message: AgentMessage): boolean {
  return (
    message.author === "you" &&
    !message.streaming &&
    !message.routine &&
    !message.actionMarker &&
    !message.id.startsWith(PENDING_SEND_ID_PREFIX) &&
    !message.id.startsWith("ui-")
  );
}

export function createConversationRewind(options: ConversationRewindOptions): ConversationRewind {
  const [target, setTarget] = createSignal<AgentMessage | null>(null);
  const [undo, setUndo] = createSignal<(ChatRewindUndo & { chat: string }) | null>(null);
  const available = (message: AgentMessage) =>
    options.supported() && canRewindToMessage(message) && !options.waitingIds().has(message.id);
  const lastOwn = () => options.messages().findLast((message) => message.author === "you" && !message.actionMarker);
  const chat = () => `${options.serverId()}:${options.agentId() ?? ""}`;
  let reads = 0;

  async function refresh(): Promise<void> {
    const mine = ++reads;
    const agentId = options.agentId();
    const read = chat();
    if (!agentId || !options.supported()) {
      setUndo(null);
      return;
    }
    const state = await options
      .port()
      .readChatRewind({ agentId }, options.serverId())
      .catch(() => null);
    if (mine === reads) setUndo(state?.undo ? { ...state.undo, chat: read } : null);
  }

  createEffect(
    () => [options.supported(), chat(), lastOwn()?.id, options.activeTurnId() ?? null] as const,
    () => {
      void refresh();
    },
  );

  async function settle(agentId: string): Promise<void> {
    await Promise.all([options.reload(agentId).catch(() => undefined), refresh()]);
  }

  return {
    available,
    target,
    ask: (message) => setTarget(message),
    close: () => setTarget(null),
    async plan(message) {
      const agentId = options.agentId();
      if (!agentId) return null;
      const state = await options.port().readChatRewind({ agentId, messageId: message.id }, options.serverId());
      return state.offer;
    },
    async run(message) {
      const agentId = options.agentId();
      if (!agentId) return;
      await options.port().rewindChat({ agentId, messageId: message.id }, options.serverId());
      await settle(agentId);
    },
    failedMessage: () => {
      const message = lastOwn();
      if (!message || options.activeTurnId() || !available(message)) return null;
      const failed = options.failedTurnId();
      const later = options.messages().slice(options.messages().indexOf(message) + 1);
      const refused = later.some((item) => item.actionMarker?.kind === "no-answer");
      return failed !== undefined || refused || message.status === "failed" ? message : null;
    },
    undo: () => {
      const open = undo();
      return open?.chat === chat() ? open : null;
    },
    async runUndo() {
      const agentId = options.agentId();
      const open = undo();
      if (!agentId || open?.chat !== chat()) return;
      await options.port().undoChatRewind({ agentId, rewindId: open.rewindId }, options.serverId());
      await settle(agentId);
    },
  };
}
