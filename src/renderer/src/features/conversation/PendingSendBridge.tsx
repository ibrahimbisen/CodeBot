import { createEffect } from "solid-js";
import { useServers } from "../servers/servers-context";
import { useConversationController } from "./conversation-controller-context";

export function PendingSendBridge() {
  const { servers } = useServers();
  const { pendingSends } = useConversationController();
  createEffect(
    () =>
      servers()
        .filter((server) => server.kind === "remote" && server.state === "online")
        .map((server) => ({ id: server.id, connection: server.connectionSequence ?? 0 })),
    (online) => {
      for (const server of online) pendingSends.connected(server.id, server.connection);
    },
  );
  return null;
}
