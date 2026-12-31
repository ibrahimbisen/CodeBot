import { hostChatCommand } from "@codebot/contracts/ipc";
import type { AgentMessage } from "@codebot/ui/data";
import { currentText } from "@codebot/ui/text";
import { createStore } from "solid-js";
import { formatMessageTime } from "../../../app-message-projection";
import { composerDraftKey } from "../conversation-keys";
import type { ComposerDraft, ConversationProps, ConversationTarget, SendMessageResult } from "../conversation-types";

export const PENDING_SEND_ID_PREFIX = "pending:";

type PendingSendState = "waiting" | "sending" | "failed" | "sent";

export interface PendingSend {
  clientMessageId: string;
  draft: ComposerDraft;
  text: string;
  createdAt: string;
  state: PendingSendState;
  messageId: string | null;
  error: string | null;
  errorReference: string | null;
  retrySafe: boolean;
  voiceRecordingDraftId: string | null;
  queued: boolean;
  channel: boolean;
  late: boolean;
  starting: boolean;
  interrupted: boolean;
  resent: boolean;
  blocked: boolean;
  previewUrls: Readonly<Record<string, string>>;
}

function revokePreviews(send: PendingSend): void {
  for (const url of Object.values(send.previewUrls)) URL.revokeObjectURL(url);
}

type SendMessage = ConversationProps["onSendMessage"];

export type DeliverPendingSend = (send: PendingSend, sender?: SendMessage) => Promise<SendMessageResult>;

const RETRY_WINDOW_MS = 12 * 60 * 60 * 1000;

const START_GRACE_MS = 3000;

const QUEUED_REVEAL_MS = 400;

const RESEND_WAIT_MS = 60_000;

export function pendingSendRetrySafe(send: PendingSend, now = Date.now()): boolean {
  return send.retrySafe && now - Date.parse(send.createdAt) < RETRY_WINDOW_MS;
}

export function createPendingSendStore() {
  const queues = new Map<string, PendingSend[]>();
  const [sends, setSends] = createStore<Record<string, PendingSend[]>>({});
  const deliverers = new Map<string, DeliverPendingSend>();
  const senders = new Map<string, SendMessage>();
  const connections = new Map<string, number>();
  const routes = new Map<string, { serverId: string; connection: number | undefined }>();

  function forget(clientMessageId: string): void {
    deliverers.delete(clientMessageId);
    senders.delete(clientMessageId);
    routes.delete(clientMessageId);
  }

  function publish(key: string): void {
    const current = queues.get(key) ?? [];
    const failedAt = current.findIndex((send) => send.state === "failed");
    current.forEach((send, index) => {
      send.blocked = send.state === "waiting" && failedAt >= 0 && index > failedAt;
    });
    const queue = current.map((send) => ({ ...send }));
    setSends((current) => {
      current[key] = queue;
    });
  }

  const find = (key: string, clientMessageId: string) =>
    queues.get(key)?.find((send) => send.clientMessageId === clientMessageId);

  function pump(key: string): void {
    const queue = queues.get(key) ?? [];
    if (queue.some((send) => send.state === "sending")) return;
    const next = queue.find((send) => send.state !== "sent");
    const deliver = next ? deliverers.get(next.clientMessageId) : undefined;
    if (next?.state !== "waiting" || next.interrupted || !deliver) return;
    const route = routes.get(next.clientMessageId);
    if (route) route.connection = connections.get(route.serverId);
    next.state = "sending";
    next.error = null;
    next.errorReference = null;
    publish(key);
    void deliver({ ...next }, senders.get(next.clientMessageId))
      .catch((error: unknown) => {
        const { t, errorDetails } = currentText();
        const fallback = t("chat.send.failed");
        const details = errorDetails(error, fallback);
        return { error: details.message === fallback ? null : details.message, reference: details.reference };
      })
      .then((result) => {
        if (find(key, next.clientMessageId) !== next) return;
        if ("messageId" in result) {
          forget(next.clientMessageId);
          next.state = "sent";
          next.messageId = result.messageId;
          next.starting = !next.queued;
          if (next.starting)
            window.setTimeout(() => {
              if (find(key, next.clientMessageId) !== next) return;
              next.starting = false;
              publish(key);
            }, START_GRACE_MS);
        } else {
          next.error = result.error;
          next.errorReference = result.reference ?? null;
          if ("interrupted" in result && result.interrupted && resendsAlone(next)) waitForConnection(key, next);
          else next.state = "failed";
        }
        publish(key);
        pump(key);
      });
  }

  function resendsAlone(send: PendingSend): boolean {
    const route = routes.get(send.clientMessageId);
    return (
      route !== undefined &&
      connections.has(route.serverId) &&
      !send.channel &&
      !send.resent &&
      pendingSendRetrySafe(send) &&
      hostChatCommand(send.text) === null
    );
  }

  function waitForConnection(key: string, send: PendingSend): void {
    send.state = "waiting";
    send.interrupted = true;
    send.resent = true;
    const route = routes.get(send.clientMessageId);
    if (route && connections.get(route.serverId) !== route.connection) {
      send.interrupted = false;
      return;
    }
    window.setTimeout(() => {
      if (find(key, send.clientMessageId) !== send || !send.interrupted) return;
      send.interrupted = false;
      send.state = "failed";
      publish(key);
    }, RESEND_WAIT_MS);
  }

  function connected(serverId: string, connection: number): void {
    if (connections.get(serverId) === connection) return;
    connections.set(serverId, connection);
    for (const [key, queue] of queues) {
      const waiting = queue.filter(
        (send) => send.interrupted && routes.get(send.clientMessageId)?.serverId === serverId,
      );
      if (waiting.length === 0) continue;
      for (const send of waiting) send.interrupted = false;
      publish(key);
      pump(key);
    }
  }

  function add(
    target: ConversationTarget,
    input: Pick<PendingSend, "draft" | "text" | "retrySafe"> &
      Partial<Pick<PendingSend, "voiceRecordingDraftId" | "queued" | "channel">>,
    deliver: DeliverPendingSend,
  ): void {
    const key = composerDraftKey(target);
    const send: PendingSend = {
      voiceRecordingDraftId: null,
      queued: false,
      channel: false,
      ...input,
      starting: false,
      late: false,
      interrupted: false,
      resent: false,
      blocked: false,
      previewUrls: {},
      clientMessageId: crypto.randomUUID(),
      createdAt: new Date().toISOString(),
      state: "waiting",
      messageId: null,
      error: null,
      errorReference: null,
    };
    deliverers.set(send.clientMessageId, deliver);
    routes.set(send.clientMessageId, { serverId: target.serverId, connection: undefined });
    queues.set(key, [...(queues.get(key) ?? []), send]);
    if (send.queued)
      window.setTimeout(() => {
        if (find(key, send.clientMessageId) !== send || send.state === "sent") return;
        send.late = true;
        publish(key);
      }, QUEUED_REVEAL_MS);
    publish(key);
    pump(key);
  }

  function retry(target: ConversationTarget, clientMessageId: string, sender?: SendMessage): void {
    const key = composerDraftKey(target);
    const send = find(key, clientMessageId);
    if (send?.state !== "failed" || !send.retrySafe) return;
    if (!pendingSendRetrySafe(send)) {
      send.retrySafe = false;
      publish(key);
      return;
    }
    if (sender) senders.set(clientMessageId, sender);
    send.state = "waiting";
    send.error = null;
    send.errorReference = null;
    publish(key);
    pump(key);
  }

  function remove(target: ConversationTarget, clientMessageId: string): PendingSend | undefined {
    const key = composerDraftKey(target);
    const send = find(key, clientMessageId);
    if (!send || (send.state !== "failed" && !send.blocked)) return undefined;
    forget(clientMessageId);
    revokePreviews(send);
    queues.set(
      key,
      (queues.get(key) ?? []).filter((item) => item !== send),
    );
    publish(key);
    pump(key);
    return send;
  }

  function settle(target: ConversationTarget, clientMessageIds: ReadonlySet<string>): void {
    const key = composerDraftKey(target);
    const queue = queues.get(key) ?? [];
    const drawn = (send: PendingSend) => send.state === "sent" && clientMessageIds.has(send.clientMessageId);
    if (!queue.some(drawn)) return;
    for (const send of queue) if (drawn(send)) revokePreviews(send);
    queues.set(
      key,
      queue.filter((send) => !drawn(send)),
    );
    publish(key);
  }

  function showPreviews(
    target: ConversationTarget,
    clientMessageId: string,
    previewUrls: Readonly<Record<string, string>>,
  ): void {
    const key = composerDraftKey(target);
    const send = find(key, clientMessageId);
    if (!send) {
      for (const url of Object.values(previewUrls)) URL.revokeObjectURL(url);
      return;
    }
    send.previewUrls = { ...send.previewUrls, ...previewUrls };
    publish(key);
  }

  function unsentTexts(channel = false): Record<string, string[]> {
    return Object.fromEntries(
      Object.entries(sends).flatMap(([key, queue]) => {
        const texts = queue
          .filter((send) => send.state !== "sent" && send.channel === channel)
          .map((send) => send.draft.text);
        return texts.length ? [[key, texts]] : [];
      }),
    );
  }

  return {
    list: (target: ConversationTarget | undefined): readonly PendingSend[] =>
      target ? (sends[composerDraftKey(target)] ?? []) : [],
    unsentTexts: () => unsentTexts(),
    unsentChannelTexts: () => unsentTexts(true),
    unsettled: () => Object.values(sends).some((queue) => queue.some((send) => send.state !== "sent")),
    add,
    connected,
    retry,
    remove,
    settle,
    showPreviews,
  };
}

export type PendingSendStore = ReturnType<typeof createPendingSendStore>;

export function pendingSendMessage(send: PendingSend): AgentMessage {
  return {
    id: `${PENDING_SEND_ID_PREFIX}${send.clientMessageId}`,
    author: "you",
    body: send.text,
    time: formatMessageTime(send.createdAt),
    createdAt: send.createdAt,
    replyToMessageId: send.draft.replyToMessageId,
    attachments: send.draft.attachments.map((attachment) => {
      const previewUrl = send.previewUrls[attachment.id];
      return previewUrl ? { ...attachment, previewUrl } : attachment;
    }),
    animate: true,
  };
}
