import type { AgentDockPeerServer, HostStatus, ServerSummary } from "@codebot/contracts/ipc";
import { CrossServerProvider, crossServerDirectory } from "@codebot/ui/features/conversation/cross-server";
import type { JSX } from "@solidjs/web";
import { createMemo } from "solid-js";
import { useServers } from "./servers-context";

/**
 * The servers that an agent of a message can run on, by their host id. The local entry of the list has no host id
 * and no real name, so this computer comes from the host status.
 */
export function peerServers(servers: readonly ServerSummary[], host: HostStatus): AgentDockPeerServer[] {
  const listed = servers
    .filter((server) => server.kind === "remote" && server.id !== host.serverId)
    .map(
      (server): AgentDockPeerServer => ({
        id: server.id,
        name: server.name,
        logoUrl: server.logoUrl,
        appearance: server.appearance ?? null,
        state: server.state === "offline" || server.state === "error" ? "offline" : "online",
      }),
    );
  if (host.serverId === null) return listed;
  return [
    ...listed,
    {
      id: host.serverId,
      name: host.serverName ?? "",
      logoUrl: host.logoUrl,
      appearance: host.appearance,
      state: "online",
    },
  ];
}

export function CrossServerServers(props: { children: JSX.Element }) {
  const { servers, serversLoaded, hostStatus, activeServer } = useServers();
  const directory = createMemo(() =>
    crossServerDirectory(peerServers(servers(), hostStatus()), serversLoaded() && activeServer()?.kind === "local"),
  );
  return <CrossServerProvider directory={(serverId) => directory()(serverId)}>{props.children}</CrossServerProvider>;
}
