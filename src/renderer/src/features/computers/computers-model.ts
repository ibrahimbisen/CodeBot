import type { MachineMetrics, ServerConnectionPath, ServerSummary } from "@codebot/contracts/ipc";
import { machineMetricPercent } from "@codebot/contracts/ipc";
import { ADVANCED_FEATURES_CAPABILITY } from "@codebot/contracts/team-protocol/advanced-features-v1";
import { MACHINE_LOAD_CAPABILITY } from "@codebot/contracts/team-protocol/machine-load-v1";
import { MACHINE_RESOURCES_CAPABILITY } from "@codebot/contracts/team-protocol/machine-resources-v1";
import type { AppTextKey } from "@codebot/i18n";
import {
  hostIsOlder,
  serverCanAdminister,
  serverRoleCanAdminister,
  serverSupportsCapability,
} from "../servers/server-capabilities";
import type { ComputerUpdate } from "./computer-update";
import type { ComputerUsageState } from "./computer-usage-model";

export const COMPUTER_STATS_REFRESH_MS = 5_000;

export type ComputerPlatform = NonNullable<ServerSummary["platform"]>;

export type RemoteDesktopBlock =
  | "this-computer"
  | "feature-off"
  | "offline"
  | "sign-in"
  | "update"
  | "not-offered"
  | "not-ready";

export const REMOTE_DESKTOP_BLOCK_TEXT = {
  "this-computer": "remoteDesktop.computers.block.thisComputer",
  "feature-off": "remoteDesktop.computers.block.featureOff",
  offline: "remoteDesktop.computers.block.offline",
  "sign-in": "remoteDesktop.computers.block.signIn",
  update: "remoteDesktop.computers.block.update",
  "not-offered": "remoteDesktop.computers.block.notOffered",
  "not-ready": "remoteDesktop.computers.block.notReady",
} as const satisfies Record<RemoteDesktopBlock, AppTextKey>;

export const COMPUTER_PLATFORM_TEXT = {
  darwin: "remoteDesktop.computers.os.darwin",
  win32: "remoteDesktop.computers.os.win32",
  linux: "remoteDesktop.computers.os.linux",
} as const satisfies Record<ComputerPlatform, AppTextKey>;

export const CONNECTION_PATH_TEXT = {
  direct: "remoteDesktop.stats.direct",
  tailscale: "remoteDesktop.stats.tailscale",
  relay: "remoteDesktop.stats.relay",
} as const satisfies Record<ServerConnectionPath, AppTextKey>;

export function connectionPathText(server: ServerSummary): AppTextKey | null {
  if (server.state !== "online" || !server.connectionPath || isThisComputer(server)) return null;
  return CONNECTION_PATH_TEXT[server.connectionPath];
}

export type ComputerStats =
  | { kind: "reading"; metrics: MachineMetrics }
  | { kind: "loading" }
  | { kind: "admin-only" }
  | { kind: "read-failed" }
  | { kind: "update" }
  | { kind: "unavailable" };

/**
 * The last reading of one computer: its metrics, `"unsupported"` when it answered without metrics (an app too old to
 * give them), or `"failed"` when the reading failed or timed out. `undefined` while no reading has ended.
 */
export type ComputerReading = MachineMetrics | "unsupported" | "failed";

export interface ComputerRow {
  server: ServerSummary;
  thisComputer: boolean;
  platform: ComputerPlatform | null;
  stats: ComputerStats | null;
  usage?: ComputerUsageState | null;
  block: RemoteDesktopBlock | null;
  settings: ComputerSettings;
  /** The CodeBot version, the update and restart actions, and the update stage of the row. */
  update?: ComputerUpdate;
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
  if (!serverSupportsCapability(server, "remote-desktop")) return hostIsOlder(server) ? "update" : "not-offered";
  return server.remoteDesktopAvailable ? null : "not-ready";
}

/**
 * The other computers that My computers asks again. When the page opens: the online ones whose remote desktop is not
 * ready. On Refresh: also the ones that are out of reach, so that they are tried at once.
 */
export function computersToAsk(servers: readonly ServerSummary[], unreachable: boolean): ServerSummary[] {
  return servers.filter((server) => {
    if (isThisComputer(server)) return false;
    if (server.state === "offline" || server.state === "error") return unreachable;
    return (
      server.state === "online" &&
      !(server.remoteDesktopAvailable && serverSupportsCapability(server, "remote-desktop"))
    );
  });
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

/** The capabilities of another computer are not known yet (its connection is still being checked). */
function capabilitiesUnknown(server: ServerSummary): boolean {
  return server.kind === "remote" && (!server.compatibility || server.capabilitiesPending === true);
}

export function computerStats(server: ServerSummary, reading: ComputerReading | undefined): ComputerStats | null {
  if (server.state !== "online") return null;
  if (!computerStatsAllowed(server)) return { kind: "admin-only" };
  const thisComputer = isThisComputer(server);
  if (!computerStatsReadable(server)) {
    if (thisComputer) return { kind: "unavailable" };
    return capabilitiesUnknown(server) ? { kind: "loading" } : { kind: "update" };
  }
  if (reading === undefined) return { kind: "loading" };
  if (reading === "unsupported") return thisComputer ? { kind: "unavailable" } : { kind: "update" };
  if (reading === "failed") return thisComputer ? { kind: "unavailable" } : { kind: "read-failed" };
  return { kind: "reading", metrics: reading };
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

/** One bar of a computer row: the CPU, the memory, one GPU or one drive. */
export type ComputerStatLine =
  | { kind: "cpu" | "memory" | "gpu"; name: string | null; percent: number | null; free: null; total: null }
  | { kind: "disk"; name: string | null; percent: number | null; free: number | null; total: number };

/** The bars shown before the "+N more" button; every bar shows once it is pressed. */
export const COMPUTER_STATS_SHOWN = 8;

const GPU_NAME_NOISE = [/\((?:R|TM)\)/gi, /^NVIDIA\s+(?:GeForce\s+)?/i, /^AMD\s+/i, /^Intel\s+/i];

/** `NVIDIA GeForce RTX 4070 Ti` → `RTX 4070 Ti`, `Intel(R) UHD Graphics 770` → `UHD Graphics 770`. */
export function shortGpuName(name: string): string {
  const short = GPU_NAME_NOISE.reduce((text, noise) => text.replace(noise, ""), name)
    .replace(/\s+/g, " ")
    .trim();
  return short || name.trim();
}

/** `C:` with its volume name: `Data (D:)`; a Mac volume by its name, else its mount point. */
export function driveName(drive: { name: string; mount: string }): string {
  const name = drive.name.trim();
  if (/^[A-Za-z]:$/.test(drive.mount)) return name ? `${name} (${drive.mount})` : drive.mount;
  return name || drive.mount;
}

function usedPercent(free: number, total: number): number | null {
  return total > 0 ? Math.floor(Math.min(1, Math.max(0, (total - free) / total)) * 100) : null;
}

/**
 * The bars of one reading: CPU and memory, then every GPU and every drive of a newer host, else its single GPU and
 * disk numbers (an older host).
 */
export function computerStatLines(metrics: MachineMetrics): ComputerStatLine[] {
  const lines: ComputerStatLine[] = [
    { kind: "cpu", name: null, percent: machineMetricPercent(metrics, "cpu"), free: null, total: null },
    { kind: "memory", name: null, percent: machineMetricPercent(metrics, "memory"), free: null, total: null },
  ];
  if (metrics.gpus)
    for (const gpu of metrics.gpus)
      lines.push({
        kind: "gpu",
        name: shortGpuName(gpu.name),
        percent: gpu.percent,
        free: null,
        total: null,
      });
  else if (metrics.gpuPercent !== undefined && metrics.gpuPercent !== null)
    lines.push({ kind: "gpu", name: null, percent: metrics.gpuPercent, free: null, total: null });
  if (metrics.disks?.length)
    for (const disk of metrics.disks)
      lines.push({
        kind: "disk",
        name: driveName(disk),
        percent: usedPercent(disk.freeBytes, disk.totalBytes),
        free: disk.freeBytes,
        total: disk.totalBytes,
      });
  else if (metrics.diskTotalBytes !== null)
    lines.push({
      kind: "disk",
      name: null,
      percent: machineMetricPercent(metrics, "disk"),
      free: metrics.diskFreeBytes,
      total: metrics.diskTotalBytes,
    });
  return lines;
}
