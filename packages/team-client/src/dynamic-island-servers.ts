import { INPUT_LIMITS } from "@codebot/contracts/input-limits";
import {
  DYNAMIC_ISLAND_SERVER_NAME_LIMIT,
  type DynamicIslandPresentation,
  type DynamicIslandServer,
  type DynamicIslandServerNames,
  type ServerSummary,
} from "@codebot/contracts/ipc";
import { islandName } from "./dynamic-island-presentation";

export type DynamicIslandServerSource = Pick<ServerSummary, "id" | "name" | "logoUrl" | "appearance" | "hidden">;

export function nameDynamicIslandServers(
  presentation: DynamicIslandPresentation,
  servers: readonly DynamicIslandServerSource[],
  connectedIds: readonly string[],
): DynamicIslandPresentation {
  if (presentation.mode === "idle") return presentation;
  const requestIds = new Set(presentation.board?.attention.map((entry) => entry.serverId));
  if (isRequest(presentation)) requestIds.add(presentation.serverId);
  const itemIds = new Set([
    ...requestIds,
    presentation.serverId,
    ...(presentation.board?.working ?? []).map((item) => item.serverId),
    ...(presentation.board?.replies ?? []).map((item) => item.serverId),
    ...(presentation.board?.finished ?? []).map((item) => item.serverId),
  ]);
  const inUse = servers.filter((server) => server.hidden !== true || itemIds.has(server.id));
  const connected = inUse.filter((server) => connectedIds.includes(server.id));
  const show: DynamicIslandServerNames["show"] = connected.length > 1 ? "all" : "requests";
  if (inUse.length < 2) return presentation;
  const shownIds = show === "all" ? itemIds : requestIds;
  const names = distinctNames(servers);
  const shown = servers.flatMap((server): DynamicIslandServer[] => {
    const name = names.get(server.id);
    if (!name || !shownIds.has(server.id)) return [];
    const logoUrl = server.logoUrl && server.logoUrl.length <= INPUT_LIMITS.avatarUrl ? server.logoUrl : null;
    return [{ id: server.id, name, logoUrl, appearance: server.appearance ?? null }];
  });
  return shown.length > 0 ? { ...presentation, serverNames: { show, servers: shown } } : presentation;
}

function isRequest(presentation: DynamicIslandPresentation): boolean {
  return presentation.mode !== "idle" && presentation.mode !== "working" && presentation.mode !== "message";
}

function distinctNames(servers: readonly DynamicIslandServerSource[]): Map<string, string> {
  const names = new Map<string, string>();
  const taken = new Set<string>();
  const byId = [...servers].sort((left, right) => (left.id < right.id ? -1 : 1));
  for (const server of byId) {
    const name = islandName(server.name, DYNAMIC_ISLAND_SERVER_NAME_LIMIT - 4) || server.id.slice(0, 8);
    let distinct = name;
    for (let number = 2; taken.has(distinct.toLowerCase()); number += 1) distinct = `${name} ${number}`;
    taken.add(distinct.toLowerCase());
    names.set(server.id, distinct);
  }
  return names;
}
