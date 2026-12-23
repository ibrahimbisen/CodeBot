import {
  adminRoute,
  boolean,
  count,
  empty,
  fields,
  identifier,
  list,
  nullable,
  type OptionalRouteCodec,
  string,
} from "./admin-wire";

export const PEER_AGENTS_CAPABILITY = "peer-agents-v1";

export const PEER_AGENTS_ROUTES = {
  agents: "/v1/peer/agents",
  messages: "/v1/peer/messages",
  outbox: "/v1/peer/outbox",
  acknowledge: "/v1/peer/ack",
  setting: "/v1/admin/host/peer-messages",
  update: "/v1/admin/host/peer-messages/update",
  others: "/v1/admin/host/peer-agents",
} as const;

const messageFields = {
  id: identifier,
  senderAgentId: identifier,
  senderName: string(200),
  recipientAgentId: identifier,
  text: string(200_000),
  replyToMessageId: nullable(identifier),
  expectsReply: boolean,
  hop: count,
};

const agent = fields({ id: identifier, name: string(200), title: string(1_000), description: string(1_000) });
const sent = fields({ ...messageFields, attachmentDraftIds: list(identifier, 10) });
const waiting = fields({ ...messageFields, attachments: list(fields({ id: identifier, name: string(1_000) }), 10) });
const result = fields({ id: identifier, status: string(32) }, { reason: string(64) });
const setting = fields({ enabled: boolean, available: boolean });
const other = fields({
  id: string(200),
  name: string(200),
  title: string(1_000),
  description: string(1_000),
  server: string(200),
  online: boolean,
});

export const PEER_AGENTS_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [PEER_AGENTS_ROUTES.agents, adminRoute(empty, fields({ enabled: boolean, agents: list(agent, 2_000) }))],
  [
    PEER_AGENTS_ROUTES.messages,
    adminRoute(fields({ hostId: identifier, message: sent }), fields({ status: string(32) }, { reason: string(64) })),
  ],
  [PEER_AGENTS_ROUTES.outbox, adminRoute(empty, fields({ messages: list(waiting, 32) }))],
  [PEER_AGENTS_ROUTES.acknowledge, adminRoute(fields({ hostId: identifier, results: list(result, 32) }), empty)],
  [PEER_AGENTS_ROUTES.setting, adminRoute(empty, setting)],
  [PEER_AGENTS_ROUTES.update, adminRoute(fields({ enabled: boolean }), setting)],
  [PEER_AGENTS_ROUTES.others, adminRoute(empty, fields({ agents: list(other, 6_400) }))],
]);
