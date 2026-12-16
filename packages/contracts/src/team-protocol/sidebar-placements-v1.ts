import { isDynamicRecord } from "../runtime-values";
import { type AdminDecoder, adminRoute, empty, fields, nullable, type OptionalRouteCodec, string } from "./admin-wire";

/** Each member keeps their own place of a project or a server folder in the sidebar (nesting), as pinned chats. */
export const SIDEBAR_PLACEMENTS_CAPABILITY = "sidebar-placements-v1";

export const SIDEBAR_PLACEMENTS_ROUTES = {
  read: "/v1/sidebar-placements",
  set: "/v1/sidebar-placements/set",
} as const;

export const SIDEBAR_PLACEMENT_LIMIT = 2000;
const KEY_LIMIT = 200;

const key: AdminDecoder = (value) => {
  if (typeof value !== "string" || value.length === 0 || value.length > KEY_LIMIT)
    throw new Error("Invalid sidebar places request.");
  return value;
};
const place = fields({ parentId: nullable(key), beforeSectionId: nullable(key) });
const placements: AdminDecoder = (value) => {
  if (!isDynamicRecord(value)) throw new Error("Invalid sidebar places request.");
  const entries = Object.entries(value);
  if (entries.length > SIDEBAR_PLACEMENT_LIMIT) throw new Error("Invalid sidebar places request.");
  return Object.fromEntries(entries.map(([id, entry]) => [key(id), place(entry)]));
};
const updatedAt: AdminDecoder = (input) => {
  const value = nullable(string(64))(input);
  if (value === "" || (typeof value === "string" && Number.isNaN(Date.parse(value))))
    throw new Error("Invalid sidebar places time.");
  return value;
};
const snapshot = fields({ placements, updatedAt });
const save: AdminDecoder = (input) => {
  if (!isDynamicRecord(input) || Object.keys(input).some((name) => name !== "placements"))
    throw new Error("Invalid sidebar places request.");
  return fields({ placements })(input);
};

export const SIDEBAR_PLACEMENTS_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [SIDEBAR_PLACEMENTS_ROUTES.read, adminRoute(empty, snapshot)],
  [SIDEBAR_PLACEMENTS_ROUTES.set, adminRoute(save, snapshot)],
]);

export type SidebarPlacementsEvent = {
  type: "sidebar-placements-changed";
  placements: Record<string, { parentId: string | null; beforeSectionId: string | null }>;
  updatedAt: string | null;
};

/** The event that the host sends to the other devices of a member after the places changed. */
export function sidebarPlacementsEvent(input: unknown): SidebarPlacementsEvent | null {
  if (!isDynamicRecord(input) || input.type !== "sidebar-placements-changed") return null;
  const decoded = snapshot({ placements: input.placements, updatedAt: input.updatedAt });
  if (!isDynamicRecord(decoded) || !isDynamicRecord(decoded.placements))
    throw new Error("Invalid sidebar places event.");
  const result: SidebarPlacementsEvent["placements"] = {};
  for (const [id, entry] of Object.entries(decoded.placements)) {
    if (!isDynamicRecord(entry)) throw new Error("Invalid sidebar places event.");
    result[id] = {
      parentId: typeof entry.parentId === "string" ? entry.parentId : null,
      beforeSectionId: typeof entry.beforeSectionId === "string" ? entry.beforeSectionId : null,
    };
  }
  return {
    type: "sidebar-placements-changed",
    placements: result,
    updatedAt: typeof decoded.updatedAt === "string" ? decoded.updatedAt : null,
  };
}
