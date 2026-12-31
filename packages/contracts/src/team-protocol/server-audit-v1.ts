import { isDynamicRecord, isString } from "../runtime-values";
import {
  type AdminDecoder,
  adminRoute,
  boolean,
  count,
  empty,
  fields,
  identifier,
  list,
  nullable,
  type OptionalRouteCodec,
  oneOf,
  string,
} from "./admin-wire";

export const SERVER_AUDIT_CAPABILITY = "server-audit-v1";

export const SERVER_AUDIT_ROUTES = {
  read: "/v1/admin/host/audit",
} as const;

const name = fields({ id: identifier, name: string(200) });
const memberRole = oneOf("admin", "member");
const level = oneOf("none", "view", "chat", "manage");
const shareLevel = oneOf("view", "chat", "manage");
const shareChats = oneOf("all", "picked");
const kind = (value: string): AdminDecoder => oneOf(value);

const KNOWN_CHANGES = new Map<string, AdminDecoder>([
  ["member-joined", fields({ kind: kind("member-joined"), member: name, role: memberRole })],
  ["member-removed", fields({ kind: kind("member-removed"), member: name })],
  ["member-role", fields({ kind: kind("member-role"), member: name, from: memberRole, to: memberRole })],
  ["role-created", fields({ kind: kind("role-created"), role: name })],
  ["role-renamed", fields({ kind: kind("role-renamed"), roleId: identifier, from: string(200), to: string(200) })],
  ["role-deleted", fields({ kind: kind("role-deleted"), role: name })],
  ["role-member", fields({ kind: kind("role-member"), role: name, member: name, added: boolean })],
  ["agent-level", fields({ kind: kind("agent-level"), role: nullable(name), agent: name, from: level, to: level })],
  [
    "project-shared",
    fields({
      kind: kind("project-shared"),
      project: name,
      member: nullable(name),
      level: shareLevel,
      chats: shareChats,
    }),
  ],
  [
    "project-share-level",
    fields({
      kind: kind("project-share-level"),
      project: name,
      member: nullable(name),
      from: shareLevel,
      to: shareLevel,
    }),
  ],
  [
    "project-share-chats",
    fields({
      kind: kind("project-share-chats"),
      project: name,
      member: nullable(name),
      chats: shareChats,
      added: count,
      removed: count,
    }),
  ],
  ["project-unshared", fields({ kind: kind("project-unshared"), project: name, member: nullable(name) })],
  ["project-left", fields({ kind: kind("project-left"), project: name, member: name })],
  ["project-trust", fields({ kind: kind("project-trust"), project: name })],
  ["chat-person-added", fields({ kind: kind("chat-person-added"), channel: name, member: name })],
  ["chat-person-removed", fields({ kind: kind("chat-person-removed"), channel: name, member: name })],
  ["terminal-opened", fields({ kind: kind("terminal-opened"), member: name })],
  ["terminal-closed", fields({ kind: kind("terminal-closed"), member: name })],
  ["dev-server-started", fields({ kind: kind("dev-server-started"), member: name })],
  ["dev-server-restarted", fields({ kind: kind("dev-server-restarted"), member: name })],
  ["project-scripts-saved", fields({ kind: kind("project-scripts-saved"), member: name })],
]);

const change: AdminDecoder = (value) => {
  if (!isDynamicRecord(value) || !isString(value.kind) || !value.kind.length || value.kind.length > 64)
    throw new Error("Invalid admin variant.");
  const decode = KNOWN_CHANGES.get(value.kind);
  return decode ? decode(value) : { kind: value.kind };
};

const entry = fields({ id: identifier, at: string(40), actor: nullable(name), change });

export const SERVER_AUDIT_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [SERVER_AUDIT_ROUTES.read, adminRoute(empty, fields({ entries: list(entry, 500) }))],
]);
