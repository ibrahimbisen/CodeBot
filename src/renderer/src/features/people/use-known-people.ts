import type { ServerSummary } from "@codebot/contracts/ipc";
import { createEffect, createSignal, untrack } from "solid-js";
import { useAuth } from "../account/account-context";
import { serverRoleCanAdminister } from "../servers/server-capabilities";
import { useServers } from "../servers/servers-context";
import { serverAdminPort } from "../servers/servers-port";
import { collectKnownPeople, type KnownPeopleSource, type KnownPerson } from "./known-people";

async function readSource(server: ServerSummary): Promise<KnownPeopleSource> {
  const port = serverAdminPort(server);
  const [presence, invites] = await Promise.allSettled([
    port.getPresence(),
    serverRoleCanAdminister(server) ? port.listInvites() : Promise.resolve([]),
  ]);
  return {
    members: presence.status === "fulfilled" ? presence.value.members : [],
    invites: invites.status === "fulfilled" ? invites.value : [],
  };
}

export function useKnownPeople(wanted: () => boolean = () => true): () => KnownPerson[] {
  const { servers } = useServers();
  const { centralAuth } = useAuth();
  const [sources, setSources] = createSignal<Record<string, KnownPeopleSource>>({});
  createEffect(wanted, (open) => {
    if (!open) return;
    let current = true;
    const reachable = untrack(servers).filter((server) => server.kind === "local" || server.state === "online");
    for (const server of reachable) {
      void readSource(server).then((source) => {
        if (current) setSources((held) => ({ ...held, [server.id]: source }));
      });
    }
    return () => {
      current = false;
    };
  });
  return () => {
    const auth = centralAuth();
    return collectKnownPeople(Object.values(sources()), auth.status === "signed_in" ? auth.user.email : null);
  };
}
