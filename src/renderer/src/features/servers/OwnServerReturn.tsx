import { createEffect, untrack } from "solid-js";
import { rememberOpenGuestChat } from "../channels/guest-chat-state";
import { isGuestChatServer } from "./server-capabilities";
import { useServerSwitch } from "./server-switch";
import { useServers } from "./servers-context";
import { serversPort } from "./servers-port";

export function OwnServerReturn() {
  const { activeServer, beginServerSelection, refreshServers, servers, setServers } = useServers();
  const { previousServerId } = useServerSwitch();

  async function returnToOwnServer(guestServerId: string): Promise<void> {
    const own = servers().filter((server) => !isGuestChatServer(server));
    const target =
      own.find((server) => server.id === previousServerId()) ?? own.find((server) => server.kind === "local") ?? own[0];
    if (!target) return;
    rememberOpenGuestChat(target.id, guestServerId);
    const selectionIsCurrent = beginServerSelection();
    try {
      const next = await serversPort().servers.select(target.id);
      if (selectionIsCurrent()) setServers(next);
    } catch {
      if (selectionIsCurrent()) await refreshServers();
    }
  }

  createEffect(
    () => activeServer()?.id,
    (serverId) => {
      if (serverId) void untrack(() => returnToOwnServer(serverId));
    },
  );
  return null;
}
