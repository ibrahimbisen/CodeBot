import type { MachineMetrics, ServerSummary } from "@codebot/contracts/ipc";
import { ADVANCED_FEATURES_CAPABILITY } from "@codebot/contracts/team-protocol/advanced-features-v1";
import { MACHINE_LOAD_CAPABILITY } from "@codebot/contracts/team-protocol/machine-load-v1";
import { MACHINE_RESOURCES_CAPABILITY } from "@codebot/contracts/team-protocol/machine-resources-v1";
import type { AppTextKey } from "@codebot/i18n";
import { serverCanAdminister, serverRoleCanAdminister, serverSupportsCapability } from "../servers/server-capabilities";

export const COMPUTER_STATS_REFRESH_MS = 10_000;

export type ComputerPlatform = NonNullable<ServerSummary["platform"]>;

export type RemoteDesktopBlock = "this-computer" | "feature-off" | "offline" | "sign-in" | "update" | "not-ready";

export const REMOTE_DESKTOP_BLOCK_TEXT = {
  "this-computer": "remoteDesktop.computers.block.thisComputer",
  "feature-off": "remoteDesktop.computers.block.featureOff",
  offline: "remoteDesktop.computers.block.offline",
  "sign-in": "remoteDesktop.computers.block.signIn",
  update: "remoteDesktop.computers.block.update",
  "not-ready": "remoteDesktop.computers.block.notReady",
} as const satisfies Record<RemoteDesktopBlock, AppTextKey>;

export const COMPUTER_PLATFORM_TEXT = {
  darwin: "remoteDesktop.computers.os.darwin",
  win32: "remoteDesktop.computers.os.win32",
  linux: "remoteDesktop.computers.os.linux",
} as const satisfies Record<ComputerPlatform, AppTextKey>;

export type ComputerStats =
  | { kind: "reading"; metrics: MachineMetrics }
  | { kind: "admin-only" }
  | { kind: "read-failed" }
  | { kind: "unavailable" };

export interface ComputerRow {
  server: ServerSummary;
  thisComputer: boolean;
  platform: ComputerPlatform | null;
  stats: ComputerStats | null;
  block: RemoteDesktopBlock | null;
  settings: ComputerSettings;
}

export function isThisComputer(server: ServerSummary): boolean {
  return server.kind === "local" || server.thisComputer === true;
}

export function remoteDesktopBlock(server: ServerSummary, featureOn: boolean): RemoteDesktopBlock | null {
  if (isThisComputer(server)) return "this-computer";
  if (!featureOn) return "feature-off";
  if (server.issue?.code === "authentication_required") return "sign-in";
  if (
    server.state === "incompatible" ||
    server.issue?.code === "client_update_required" ||
    server.issue?.code === "host_update_required"
  )
    return "update";
  if (server.state !== "online") return "offline";
  if (!serverSupportsCapability(server, "remote-desktop")) return "update";
  return server.remoteDesktopAvailable ? null : "not-ready";
}

function computerStatsAllowed(server: ServerSummary): boolean {
  return serverRoleCanAdminister(server);
}

export function computerStatsReadable(server: ServerSummary): boolean {
  return (
    server.state === "online" &&
    computerStatsAllowed(server) &&
    (server.kind === "local" ||
      serverSupportsCapability(server, MACHINE_LOAD_CAPABILITY) ||
      serverSupportsCapability(server, MACHINE_RESOURCES_CAPABILITY))
  );
}

export function computerStats(server: ServerSummary, metrics: MachineMetrics | null | undefined): ComputerStats | null {
  if (server.state !== "online") return null;
  if (!computerStatsAllowed(server)) return { kind: "admin-only" };
  if (metrics) return { kind: "reading", metrics };
  if (!isThisComputer(server))
    return metrics === null && computerStatsReadable(server) ? { kind: "read-failed" } : null;
  return metrics === null || !computerStatsReadable(server) ? { kind: "unavailable" } : null;
}

export interface ComputerSettings {
  canRename: boolean;
  remoteDesktopAllowed: boolean | null;
  usageHandoff: boolean | null;
  streamSettings: boolean;
  canOpenSettings: boolean;
  canRemove: boolean;
}

export function computerSettings(
  server: ServerSummary,
  remoteDesktopAllowed: boolean | undefined,
  featureOn: boolean,
): ComputerSettings {
  const thisComputer = isThisComputer(server);
  return {
    canRename: thisComputer || (server.state === "online" && serverCanAdminister(server, "host-admin-v1")),
    remoteDesktopAllowed: remoteDesktopAllowed ?? null,
    usageHandoff: !thisComputer && server.usageHandoff !== undefined ? server.usageHandoff : null,
    streamSettings: !thisComputer && featureOn && serverSupportsCapability(server, "remote-desktop"),
    canOpenSettings: server.state === "online" || thisComputer,
    canRemove: !thisComputer,
  };
}

export function computerAdvancedFeaturesReadable(server: ServerSummary): boolean {
  if (isThisComputer(server)) return server.kind === "local";
  return server.state === "online" && serverCanAdminister(server, ADVANCED_FEATURES_CAPABILITY);
}

export function orderComputers(rows: readonly ComputerRow[]): ComputerRow[] {
  return [...rows.filter((row) => row.thisComputer), ...rows.filter((row) => !row.thisComputer)];
}
