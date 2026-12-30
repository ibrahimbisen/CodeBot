import type { CodeBotDesktopApi, ServerSummary } from "@codebot/contracts/ipc";
import type { TeamCurrentCapability } from "@codebot/contracts/team-protocol/current";
import { REMOTE_DEV_SERVERS_CAPABILITY } from "@codebot/contracts/team-protocol/remote-dev-servers-v1";
import { REMOTE_TERMINALS_CAPABILITY } from "@codebot/contracts/team-protocol/remote-terminals-v1";
import { createStore } from "solid-js";
import { serverSupportsCapability } from "./server-capabilities";

const [allowed, setAllowed] = createStore<Record<string, boolean>>({});
const asked = new Set<string>();

export function remoteToolsPort(): CodeBotDesktopApi["remoteTools"] | null {
  return typeof window !== "undefined" && window.codebot?.remoteTools ? window.codebot.remoteTools : null;
}

function ask(server: ServerSummary): void {
  const key = `${server.id}\u0000${server.role}\u0000${server.connectionSequence ?? 0}`;
  if (server.state !== "online" || asked.has(key)) return;
  asked.add(key);
  const answer = (value: boolean) =>
    setAllowed((state) => {
      state[server.id] = value;
    });
  void remoteToolsPort()
    ?.listTerminals(server.id)
    .then(
      () => answer(true),
      () => answer(false),
    );
}

function usesRemoteTools(server: ServerSummary | undefined, capability: TeamCurrentCapability): boolean {
  if (server?.kind !== "remote" || !remoteToolsPort() || !serverSupportsCapability(server, capability)) return false;
  if (server.role === "owner") return true;
  queueMicrotask(() => ask(server));
  return allowed[server.id] === true;
}

export function usesRemoteTerminals(server: ServerSummary | undefined): boolean {
  return usesRemoteTools(server, REMOTE_TERMINALS_CAPABILITY);
}

export function usesRemoteDevServers(server: ServerSummary | undefined): boolean {
  return usesRemoteTools(server, REMOTE_DEV_SERVERS_CAPABILITY);
}
