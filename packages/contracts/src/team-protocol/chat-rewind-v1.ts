import { adminRoute, boolean, count, empty, fields, identifier, nullable, type OptionalRouteCodec } from "./admin-wire";

export const CHAT_REWIND_CAPABILITY = "chat-rewind-v1";

export const CHAT_REWIND_ROUTES = {
  read: "/v1/chat-rewind/read",
  run: "/v1/chat-rewind/run",
  undo: "/v1/chat-rewind/undo",
} as const;

const undo = fields({ rewindId: identifier, messageCount: count });
const offer = fields({ laterMessages: count, stoppingHelpers: count, working: boolean, pausesWork: boolean });

export const CHAT_REWIND_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [
    CHAT_REWIND_ROUTES.read,
    adminRoute(
      fields({ agentId: identifier }, { messageId: identifier }),
      fields({ offer: nullable(offer), undo: nullable(undo) }),
    ),
  ],
  [CHAT_REWIND_ROUTES.run, adminRoute(fields({ agentId: identifier, messageId: identifier }), undo)],
  [CHAT_REWIND_ROUTES.undo, adminRoute(fields({ agentId: identifier, rewindId: identifier }), empty)],
]);
