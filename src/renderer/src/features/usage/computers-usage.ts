import type {
  CodeBotDesktopApi,
  ProviderAccountUse,
  ServerSummary,
  UseProviderAccountInput,
} from "@codebot/contracts/ipc";
import { PROVIDER_ACCOUNT_USE_CAPABILITY } from "@codebot/contracts/team-protocol/provider-account-use-v1";
import { PROVIDER_ACCOUNTS_CAPABILITY } from "@codebot/contracts/team-protocol/provider-accounts-v1";
import type {
  AccountUsageProviderRow,
  ComputersUsage,
  ComputerUsageGroup,
} from "@codebot/ui/features/account/account-usage-view";
import { useText } from "@codebot/ui/text";
import { type Accessor, createMemo, createStore, onCleanup } from "solid-js";
import { serverCanAdminister } from "../servers/server-capabilities";
import { useServers } from "../servers/servers-context";
import { computerName, computerUsageRows, ownOtherComputers, unreadComputerStatus } from "./computers-usage-model";

const COMPUTERS_USAGE_REFRESH_MS = 5 * 60_000;
const COMPUTERS_USAGE_OPEN_REFRESH_MS = 60_000;
const COMPUTERS_USAGE_SWITCHING_REFRESH_MS = 5_000;

export interface ComputersUsagePort {
  agent: Pick<CodeBotDesktopApi["agent"], "getStatus" | "getUsage">;
  providerAdmin: Pick<CodeBotDesktopApi["providerAdmin"], "accounts" | "accountUsage" | "useAccount">;
  useProviderAccount: CodeBotDesktopApi["useProviderAccount"];
}

function computersUsagePort(): ComputersUsagePort {
  return window.codebot;
}

async function readComputerUsage(
  port: ComputersUsagePort,
  server: ServerSummary,
  text: ReturnType<typeof useText>,
): Promise<AccountUsageProviderRow[]> {
  const accountsReadable = server.kind === "remote" && serverCanAdminister(server, PROVIDER_ACCOUNTS_CAPABILITY);
  const [status, usage, accounts, accountUsage] = await Promise.all([
    port.agent.getStatus(server.id),
    port.agent.getUsage(undefined, server.id),
    accountsReadable ? port.providerAdmin.accounts(server.id).catch(() => null) : null,
    accountsReadable ? port.providerAdmin.accountUsage(server.id).catch(() => null) : null,
  ]);
  const rows = computerUsageRows(status, usage, accounts, accountUsage, text);
  return serverCanAdminister(server, PROVIDER_ACCOUNT_USE_CAPABILITY)
    ? rows
    : rows.map((row) => ({ ...row, use: undefined }));
}

export function createComputersUsage(port: ComputersUsagePort = computersUsagePort()): {
  usage: Accessor<ComputersUsage | undefined>;
  opened: () => void;
  useAccount: (serverId: string, input: UseProviderAccountInput) => Promise<ProviderAccountUse | undefined>;
} {
  const text = useText();
  const { servers, activeServer } = useServers();
  const [readings, setReadings] = createStore<Record<string, ComputerUsageGroup>>({});
  const others = createMemo(() => ownOtherComputers(servers(), activeServer()?.id));
  let lastReadAt = Number.NEGATIVE_INFINITY;
  const reading = new Set<string>();

  async function read(server: ServerSummary): Promise<void> {
    if (reading.has(server.id)) return;
    reading.add(server.id);
    const name = computerName(server, servers());
    setReadings((draft) => {
      draft[server.id] = {
        id: server.id,
        name,
        rows: draft[server.id]?.rows ?? [],
        status: draft[server.id]?.status ?? "loading",
      };
    });
    try {
      const rows = await readComputerUsage(port, server, text);
      setReadings((draft) => {
        draft[server.id] = { id: server.id, name, rows, status: "ready" };
      });
    } catch {
      setReadings((draft) => {
        draft[server.id] = { id: server.id, name, rows: [], status: "failed" };
      });
    } finally {
      reading.delete(server.id);
    }
  }

  function refresh(): void {
    lastReadAt = Date.now();
    for (const server of others()) if (unreadComputerStatus(server) === null) void read(server);
  }

  const timer = window.setInterval(() => {
    if (others().length > 0) refresh();
  }, COMPUTERS_USAGE_REFRESH_MS);
  const switchingTimer = window.setInterval(() => {
    for (const server of others()) {
      const switching = readings[server.id]?.rows.some((row) => row.use?.waiting.length);
      if (switching && unreadComputerStatus(server) === null) void read(server);
    }
  }, COMPUTERS_USAGE_SWITCHING_REFRESH_MS);
  onCleanup(() => {
    window.clearInterval(timer);
    window.clearInterval(switchingTimer);
  });

  async function useAccount(serverId: string, input: UseProviderAccountInput) {
    const server = others().find((candidate) => candidate.id === serverId);
    if (!server) return undefined;
    let use: ProviderAccountUse | undefined;
    if (server.kind === "local") {
      const status = await port.useProviderAccount(input);
      use = status.providers?.find((row) => row.id === input.provider)?.accountUse;
    } else {
      await port.providerAdmin.useAccount(input, serverId);
      const accounts = await port.providerAdmin.accounts(serverId).catch(() => null);
      use = accounts?.uses?.find((row) => row.provider === input.provider)?.use;
    }
    await read(server);
    return use;
  }

  const usage = createMemo((): ComputersUsage | undefined => {
    const list = others();
    if (list.length === 0) return undefined;
    const active = activeServer();
    return {
      thisComputer: active ? computerName(active, servers()) : text.t("app.host.thisComputer"),
      ...(active?.kind === "remote"
        ? { thisRemote: { platform: active.platform, online: active.state === "online" } }
        : {}),
      others: list.map((server): ComputerUsageGroup => {
        const reading = readings[server.id];
        return {
          id: server.id,
          name: computerName(server, servers()),
          rows: reading?.rows ?? [],
          status: unreadComputerStatus(server) ?? reading?.status ?? "loading",
          platform: server.platform,
        };
      }),
    };
  });

  return {
    usage,
    useAccount,
    opened() {
      const missing = others().some(
        (server) => unreadComputerStatus(server) === null && readings[server.id] === undefined,
      );
      if (missing || Date.now() - lastReadAt >= COMPUTERS_USAGE_OPEN_REFRESH_MS) refresh();
    },
  };
}
