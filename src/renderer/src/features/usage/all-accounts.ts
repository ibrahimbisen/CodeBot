import type { CodeBotDesktopApi, ServerSummary } from "@codebot/contracts/ipc";
import { HOST_BORROW_CAPABILITY } from "@codebot/contracts/team-protocol/host-borrow-v1";
import { LEFTOVER_LIMITS_CAPABILITY } from "@codebot/contracts/team-protocol/leftover-limits-v1";
import { PROVIDER_ACCOUNT_USAGE_DETAILS_CAPABILITY } from "@codebot/contracts/team-protocol/provider-account-usage-details-v1";
import { PROVIDER_ACCOUNTS_CAPABILITY } from "@codebot/contracts/team-protocol/provider-accounts-v1";
import { useText } from "@codebot/ui/text";
import { type Accessor, createEffect, createMemo, createStore, onCleanup } from "solid-js";
import { serverCanAdminister, serverRoleCanAdminister, serverSupportsCapability } from "../servers/server-capabilities";
import { hostAccountsList, listedServers, memberAccountsList, type ServerAccounts } from "./all-accounts-model";
import { computerName } from "./computers-usage-model";

const ALL_ACCOUNTS_REFRESH_MS = 5 * 60_000;

export interface AllAccountsPort {
  agent: Pick<CodeBotDesktopApi["agent"], "getStatus" | "getUsage">;
  providerAdmin: Pick<CodeBotDesktopApi["providerAdmin"], "accounts" | "accountUsage">;
  hostBorrow: Pick<CodeBotDesktopApi["hostBorrow"], "getStatus">;
  leftover: Pick<CodeBotDesktopApi["leftover"], "overview">;
}

export type ServerGroupStatus = "loading" | "ready" | "failed" | "connecting" | "offline" | "incompatible";

export interface ServerGroup {
  id: string;
  name: string;
  status: ServerGroupStatus;
  reading: ServerAccounts | null;
}

type Text = ReturnType<typeof useText>;

export async function readServerAccounts(
  port: AllAccountsPort,
  server: ServerSummary,
  text: Text,
): Promise<ServerAccounts> {
  if (!serverRoleCanAdminister(server)) {
    const sharing = serverSupportsCapability(server, HOST_BORROW_CAPABILITY);
    const leftover = serverSupportsCapability(server, LEFTOVER_LIMITS_CAPABILITY);
    const [status, overview] = await Promise.all([
      sharing ? port.hostBorrow.getStatus(server.id) : null,
      leftover ? port.leftover.overview(server.id).catch(() => null) : null,
    ]);
    return { accounts: memberAccountsList(status, overview, text), outdated: !sharing, ownOnly: true };
  }
  const local = server.kind === "local";
  const listsAccounts = !local && serverCanAdminister(server, PROVIDER_ACCOUNTS_CAPABILITY);
  const [status, usage, accounts, accountUsage] = await Promise.all([
    port.agent.getStatus(server.id),
    port.agent.getUsage(undefined, server.id),
    listsAccounts ? port.providerAdmin.accounts(server.id) : null,
    listsAccounts ? port.providerAdmin.accountUsage(server.id).catch(() => null) : null,
  ]);
  return {
    accounts: hostAccountsList({ status, usage, accounts, accountUsage }, text),
    outdated: !local && !serverSupportsCapability(server, PROVIDER_ACCOUNT_USAGE_DETAILS_CAPABILITY),
    ownOnly: false,
  };
}

function unreadStatus(server: ServerSummary): ServerGroupStatus | null {
  if (server.kind === "local" || server.state === "online") return null;
  if (server.state === "connecting" || server.state === "incompatible") return server.state;
  return "offline";
}

export function createAllAccounts(
  servers: Accessor<readonly ServerSummary[]>,
  port: AllAccountsPort,
): { groups: Accessor<ServerGroup[]>; reading: Accessor<boolean>; refresh: () => void } {
  const text = useText();
  const [readings, setReadings] = createStore<
    Record<string, { status: "loading" | "ready" | "failed"; value: ServerAccounts | null }>
  >({});
  const listed = createMemo(() => listedServers(servers()));
  const readable = createMemo(() => listed().filter((server) => unreadStatus(server) === null));
  const inFlight = new Set<string>();
  let closed = false;

  async function read(server: ServerSummary): Promise<void> {
    if (inFlight.has(server.id)) return;
    inFlight.add(server.id);
    setReadings((draft) => {
      draft[server.id] = { status: "loading", value: draft[server.id]?.value ?? null };
    });
    try {
      const value = await readServerAccounts(port, server, text);
      if (closed) return;
      setReadings((draft) => {
        draft[server.id] = { status: "ready", value };
      });
    } catch {
      if (closed) return;
      setReadings((draft) => {
        draft[server.id] = { status: "failed", value: draft[server.id]?.value ?? null };
      });
    } finally {
      inFlight.delete(server.id);
    }
  }

  function refresh(): void {
    for (const server of readable()) void read(server);
  }

  createEffect(
    () =>
      readable()
        .map((server) => server.id)
        .join("\n"),
    (ids, previous) => {
      const before = new Set(previous?.split("\n"));
      const added = new Set(ids.split("\n").filter((id) => !before.has(id)));
      for (const server of readable()) if (added.has(server.id)) void read(server);
    },
  );
  const timer = window.setInterval(refresh, ALL_ACCOUNTS_REFRESH_MS);
  onCleanup(() => {
    closed = true;
    window.clearInterval(timer);
  });

  return {
    groups: createMemo(() =>
      listed().map((server): ServerGroup => {
        const current = readings[server.id];
        return {
          id: server.id,
          name: computerName(server, servers()),
          status: unreadStatus(server) ?? current?.status ?? "loading",
          reading: current?.value ?? null,
        };
      }),
    ),
    reading: createMemo(() => readable().some((server) => readings[server.id]?.status === "loading")),
    refresh,
  };
}
