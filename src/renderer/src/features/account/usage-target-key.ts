import type { AgentProviderStatus } from "@codebot/contracts/ipc";

export function accountUsageTargetKey(serverId: string, providers: readonly AgentProviderStatus[]): string {
  const connected = providers
    .filter((item) => item.state === "available" && item.connectionState !== "connecting")
    .map((item) => {
      const accounts = (item.accounts ?? [])
        .filter((account) => account.state === "connected")
        .map((account) => account.id)
        .sort();
      return [item.id, ...accounts].join(":");
    })
    .sort()
    .join(",");
  return `${serverId}:${connected}`;
}
