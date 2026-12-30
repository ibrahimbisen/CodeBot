import type { ServerSummary } from "@codebot/contracts/ipc";
import { createEffect, createMemo } from "solid-js";
import { pollWhileVisible } from "../../poll-while-visible";
import { useAuth } from "../account/account-context";
import { type InvitablePerson, mergeInvitablePeople } from "../people/invitable-people";
import { useKnownPeople } from "../people/use-known-people";
import { usePeopleDirectory } from "../people/use-people-directory";
import { createServerAppInvites, type ServerAppInvites } from "./server-app-invites";

const REFRESH_MS = 15_000;

export interface ServerAppInviteOptions {
  store: ServerAppInvites;
  /** The people that the owner may pick: known people first, then the others on this CodeBot. */
  people: () => readonly InvitablePerson[];
}

/** The invitations of a server to a person's app. `wanted`: the settings of this server are open. */
export function useServerAppInvites(input: {
  server: () => ServerSummary | undefined;
  wanted: () => boolean;
  revoke: (inviteId: string) => Promise<void>;
}): ServerAppInviteOptions {
  const { centralAuth } = useAuth();
  const store = createServerAppInvites({
    api: () => window.codebot?.chatInvitations,
    serverId: () => input.server()?.id ?? null,
    revoke: input.revoke,
  });
  const open = createMemo(() => input.wanted() && input.server() !== undefined);
  const known = useKnownPeople(open);
  const { directory } = usePeopleDirectory(open);
  createEffect(
    () => ({ open: open(), serverId: input.server()?.id ?? null }),
    ({ open: wanted }) => {
      if (!wanted) return undefined;
      void store.load();
      return pollWhileVisible(() => void store.load(), REFRESH_MS);
    },
  );
  const people = createMemo(() => {
    const auth = centralAuth();
    return mergeInvitablePeople({
      directory: directory().people,
      known: known(),
      earlier: [],
      ownEmail: auth.status === "signed_in" ? auth.user.email : null,
      taken: new Set<string>(),
    });
  });
  return { store, people };
}
