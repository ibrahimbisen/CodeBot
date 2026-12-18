// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: replies are JSON from the Rust core; the typed wrappers name the shape the Rust tests pin against recorded TypeScript output.
// biome-ignore-all lint/plugin: the request method is generic JSON in and out, like RustBridgeClient.request.
import type { RustBridgeClient } from "./client";

/** Off by default. Set CODEBOT_RUST_MESSAGING=1 to run the messaging text and event functions in Rust (crate codebot-messaging). */
export function rustMessagingEnabled(env: NodeJS.ProcessEnv = process.env): boolean {
  const value = env.CODEBOT_RUST_MESSAGING?.trim().toLowerCase();
  return value === "1" || value === "true" || value === "on";
}

/**
 * The `messaging:*` methods run in the shared Rust core connection (`codebot-core` registers every name of
 * `codebot_messaging::dispatch::METHODS`). Pass `getRustBridge()` or any object with the same `request`.
 * A failed call rejects with `RustBridgeRpcError` (`code` is the JSON-RPC code, `message` the Rust text).
 *
 * Only pure functions are methods: chunking, markdown converters, mention and plain-text readers and the inbound
 * event readers. The platform connections (Telegram, Discord, Slack adapters and transports) are Rust objects
 * that the Rust service owns; they do not run behind this flag yet (see 69bec9a41:docs/rust-migration/status/messaging.md).
 */
export type MessagingRpc = Pick<RustBridgeClient, "request">;

interface MessagingInboundFile {
  id: string;
  name: string;
  mimeType: string;
  size: number;
  url: string;
  path?: string;
}

export interface MessagingInboundMessage {
  dedupKey: string;
  platformChannelId: string;
  threadKey: string;
  target: { platformChannelId: string; replyThreadId?: string | null };
  platformMessageId: string;
  isDirect: boolean;
  requiresLink: boolean;
  authorId: string;
  text: string;
  mentionedUserIds: string[];
  files: MessagingInboundFile[];
  authorRoleIds?: string[];
  replyTo?: {
    authorName: string;
    text: string;
    mentionedUserIds: string[];
    sentAt: string;
    messageId?: string;
    files?: MessagingInboundFile[];
  };
}

export type MessagingInboundAction = {
  type: "approval" | "stop";
  decision?: "accept" | "decline";
  token: string;
  actorId: string;
  target: { platformChannelId: string; replyThreadId?: string | null };
  platformMessageId: string;
  replyHandle?: string;
};

/** Typed wrappers for the pure messaging methods. */
export function messagingApi(client: MessagingRpc) {
  const text = <T>(method: string, params: Record<string, unknown>) => client.request(method, params) as Promise<T>;
  return {
    /** `chunkMarkdown`: splits at line ends, closes and reopens code fences, counts UTF-16 units. */
    chunks: (value: string, limit: number) => text<string[]>("messaging:text.chunks", { text: value, limit }),
    withMentionNames: (value: string, names: Record<string, string>) =>
      text<string>("messaging:text.withMentionNames", { text: value, names }),
    slack: {
      mrkdwn: (value: string, userMentions = false) =>
        text<string>("messaging:slack.mrkdwn", { text: value, userMentions }),
      chunks: (value: string, limit?: number) => text<string[]>("messaging:slack.chunks", { text: value, limit }),
      pinged: (value: string) => text<string[]>("messaging:slack.pinged", { text: value }),
      plainText: (value: string, botUserId: string) =>
        text<string>("messaging:slack.plainText", { text: value, botUserId }),
      mentionIds: (value: string, botUserId: string) =>
        text<string[]>("messaging:slack.mentionIds", { text: value, botUserId }),
      inboundMessage: (payload: unknown, workspaceId: string, botUserId: string) =>
        text<MessagingInboundMessage | null>("messaging:slack.inboundMessage", { payload, workspaceId, botUserId }),
      inboundAction: (payload: unknown, workspaceId: string) =>
        text<MessagingInboundAction | null>("messaging:slack.inboundAction", { payload, workspaceId }),
    },
    telegram: {
      /** With `names` (user id to name) a mention becomes a link with that name. */
      html: (value: string, names?: Record<string, string>) =>
        text<string>("messaging:telegram.html", { text: value, names }),
      chunks: (value: string) => text<string[]>("messaging:telegram.chunks", { text: value }),
      plainText: (value: string) => text<string>("messaging:telegram.plainText", { text: value }),
      hasMention: (value: string) => text<boolean>("messaging:telegram.hasMention", { text: value }),
      escapeHtml: (value: string) => text<string>("messaging:telegram.escapeHtml", { text: value }),
    },
    discord: {
      plainText: (value: string) => text<string>("messaging:discord.plainText", { text: value }),
      mentionIds: (value: string) => text<string[]>("messaging:discord.mentionIds", { text: value }),
      inboundMessage: (message: unknown) =>
        text<MessagingInboundMessage>("messaging:discord.inboundMessage", { message }),
      inboundAction: (interaction: unknown) =>
        text<MessagingInboundAction | null>("messaging:discord.inboundAction", { interaction }),
    },
  };
}
