import type { ServerSummary, TeamPresenceSnapshot } from "@codebot/contracts/ipc";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import { createSignal } from "solid-js";

const STORAGE_KEY = "codebot.server-owner-names.v1";
const NAME_LIMIT = 200;

export type ServerOwnerNames = Readonly<Record<string, string>>;

function decode(value: unknown): ServerOwnerNames {
  if (!isDynamicRecord(value)) return {};
  return Object.fromEntries(
    Object.entries(value).filter((entry): entry is [string, string] => typeof entry[1] === "string"),
  );
}

function stored(): ServerOwnerNames {
  try {
    return decode(JSON.parse(window.localStorage.getItem(STORAGE_KEY) ?? "{}"));
  } catch {
    return {};
  }
}

const [ownerNames, setOwnerNames] = createSignal<ServerOwnerNames>(typeof window === "undefined" ? {} : stored());

export function serverOwnerNames(): ServerOwnerNames {
  return ownerNames();
}

export function ownerNameOf(presence: TeamPresenceSnapshot): string | null {
  const owner = presence.members.find((member) => member.role === "owner");
  const username = owner?.username.trim() ?? "";
  const name = owner?.name?.trim() || (username.includes("@") || username === "member" ? "" : username);
  return name === "" ? null : name.slice(0, NAME_LIMIT);
}

export function rememberServerOwner(serverId: string, name: string | null): void {
  if (name === null || ownerNames()[serverId] === name) return;
  const next = { ...ownerNames(), [serverId]: name };
  setOwnerNames(next);
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
  } catch {
    return;
  }
}

type NamedServer = Pick<ServerSummary, "id" | "name" | "kind" | "thisComputer">;

export function serverNamesWithOwners(
  servers: readonly NamedServer[],
  owners: ServerOwnerNames,
  text: { own: (name: string) => string; withOwner: (name: string, owner: string) => string },
): Map<string, string> {
  const counts = new Map<string, number>();
  for (const server of servers) {
    const key = server.name.trim().toLowerCase();
    counts.set(key, (counts.get(key) ?? 0) + 1);
  }
  const names = new Map<string, string>();
  for (const server of servers) {
    if ((counts.get(server.name.trim().toLowerCase()) ?? 0) < 2) {
      names.set(server.id, server.name);
      continue;
    }
    if (server.kind === "local" || server.thisComputer) {
      names.set(server.id, text.own(server.name));
      continue;
    }
    const owner = owners[server.id];
    names.set(server.id, owner ? text.withOwner(server.name, owner) : server.name);
  }
  return names;
}
