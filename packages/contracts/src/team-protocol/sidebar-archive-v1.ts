import { isDynamicRecord } from "../runtime-values";
import {
  type AdminDecoder,
  adminRoute,
  boolean,
  empty,
  fields,
  identifier,
  list,
  nullable,
  type OptionalRouteCodec,
  oneOf,
  string,
} from "./admin-wire";

/** Each member archives agents and channels for themselves, as they pin chats. The phone shows the same list. */
export const SIDEBAR_ARCHIVE_CAPABILITY = "sidebar-archive-v1";

export const SIDEBAR_ARCHIVE_ROUTES = {
  read: "/v1/sidebar-archive",
  set: "/v1/sidebar-archive/set",
} as const;

const ids = list(identifier, 5000);
const updatedAt: AdminDecoder = (input) => {
  const value = nullable(string(64))(input);
  if (value === "" || (typeof value === "string" && Number.isNaN(Date.parse(value))))
    throw new Error("Invalid sidebar archive time.");
  return value;
};
const snapshot = fields({ agents: ids, channels: ids, updatedAt });
const save: AdminDecoder = (input) => {
  if (!isDynamicRecord(input) || Object.keys(input).some((name) => name !== "changes"))
    throw new Error("Invalid sidebar archive request.");
  return fields({
    changes: list(fields({ kind: oneOf("agent", "channel"), id: identifier, archived: boolean }), 500),
  })(input);
};

export const SIDEBAR_ARCHIVE_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [SIDEBAR_ARCHIVE_ROUTES.read, adminRoute(empty, snapshot)],
  [SIDEBAR_ARCHIVE_ROUTES.set, adminRoute(save, snapshot)],
]);

export type SidebarArchiveEvent = {
  type: "sidebar-archive-changed";
  agents: string[];
  channels: string[];
  updatedAt: string | null;
};

/** The event that the host sends to the devices of a member after the archive changed. */
export function sidebarArchiveEvent(input: unknown): SidebarArchiveEvent | null {
  if (!isDynamicRecord(input) || input.type !== "sidebar-archive-changed") return null;
  const decoded = snapshot({ agents: input.agents, channels: input.channels, updatedAt: input.updatedAt });
  if (!isDynamicRecord(decoded) || !Array.isArray(decoded.agents) || !Array.isArray(decoded.channels))
    throw new Error("Invalid sidebar archive event.");
  return {
    type: "sidebar-archive-changed",
    agents: decoded.agents.map(String),
    channels: decoded.channels.map(String),
    updatedAt: typeof decoded.updatedAt === "string" ? decoded.updatedAt : null,
  };
}
