import type { SetSidebarArchiveInput, SidebarArchiveChange, SidebarArchiveSnapshot } from "@codebot/contracts/ipc";
import { SIDEBAR_ARCHIVE_CHANGE_LIMIT } from "@codebot/contracts/ipc";

export interface ArchiveServer {
  read: () => Promise<SidebarArchiveSnapshot>;
  write: (input: SetSidebarArchiveInput) => Promise<SidebarArchiveSnapshot>;
}

export interface ArchiveLists {
  agents: ReadonlySet<string>;
  channels: ReadonlySet<string>;
}

/**
 * The archive of this person on the server. The server keeps it, so the phone and other computers show the same
 * list. Before the first sync of a server, the archive that this computer kept alone is added to the server once (it
 * only adds, so nothing that the person archived comes back). After that the server wins.
 */
export async function loadArchive(
  server: ArchiveServer,
  local: ArchiveLists,
  migrated: boolean,
): Promise<SidebarArchiveSnapshot> {
  let saved = await server.read();
  if (migrated) return saved;
  const known = { agent: new Set(saved.agents), channel: new Set(saved.channels) };
  const changes: SidebarArchiveChange[] = [
    ...[...local.agents]
      .filter((id) => !known.agent.has(id))
      .map((id) => ({ kind: "agent" as const, id, archived: true })),
    ...[...local.channels]
      .filter((id) => !known.channel.has(id))
      .map((id) => ({ kind: "channel" as const, id, archived: true })),
  ];
  for (let start = 0; start < changes.length; start += SIDEBAR_ARCHIVE_CHANGE_LIMIT)
    saved = await server.write({ changes: changes.slice(start, start + SIDEBAR_ARCHIVE_CHANGE_LIMIT) });
  return saved;
}

/**
 * The list to show after another device changed the archive. Until this computer has moved its own list to the
 * server, the lists are merged, so a change from another device cannot wipe the ids that only this computer has.
 */
export function archiveAfterRemoteChange(
  saved: SidebarArchiveSnapshot,
  local: ArchiveLists,
  migrated: boolean,
): { agents: string[]; channels: string[] } {
  if (migrated) return { agents: [...saved.agents], channels: [...saved.channels] };
  return {
    agents: [...new Set([...saved.agents, ...local.agents])],
    channels: [...new Set([...saved.channels, ...local.channels])],
  };
}
