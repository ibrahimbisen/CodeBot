import { type DynamicRecord, isDynamicRecord, isString } from "./runtime-values";
import {
  MACHINE_ALERT_LEVEL_MAX,
  MACHINE_ALERT_LEVEL_MIN,
  MACHINE_METRICS,
  type MachineMetric,
} from "./team-protocol/machine-resources-v1";

export { MACHINE_ALERT_LEVEL_MAX, MACHINE_ALERT_LEVEL_MIN, MACHINE_METRICS, type MachineMetric };

/** One GPU of the computer: its name and its use (`null` while unknown). */
export interface MachineGpu {
  name: string;
  percent: number | null;
}

/** One real drive: its volume name (may be empty), `C:` on Windows or the mount point elsewhere, free of total. */
export interface MachineDrive {
  name: string;
  mount: string;
  freeBytes: number;
  totalBytes: number;
}

/** At most this many GPUs and drives in one reading, and this many characters of a name. */
export const MACHINE_DEVICES_MAX = 16;
export const MACHINE_DEVICE_NAME_MAX = 256;

export interface MachineMetrics {
  diskUsedBytes: number | null;
  diskFreeBytes: number | null;
  diskTotalBytes: number | null;
  memoryAvailableBytes: number | null;
  memoryTotalBytes: number | null;
  cpuPercent: number | null;
  cpuMillicores: number;
  gpuPercent?: number | null;
  /** Every GPU and every real drive (a newer host; older ones send only the single numbers above). */
  gpus?: MachineGpu[];
  disks?: MachineDrive[];
  checkedAt: string;
}

export interface MachineLoadReading {
  cpuPercent: number | null;
  cpuMillicores: number;
  memoryAvailableBytes: number | null;
  memoryTotalBytes: number | null;
  gpuPercent: number | null;
}

export function machineLoadReading(metrics: MachineMetrics): MachineLoadReading {
  return {
    cpuPercent: metrics.cpuPercent,
    cpuMillicores: metrics.cpuMillicores,
    memoryAvailableBytes: metrics.memoryAvailableBytes,
    memoryTotalBytes: metrics.memoryTotalBytes,
    gpuPercent: metrics.gpuPercent ?? null,
  };
}

export interface MachineAlertSettings {
  diskPercent: number;
  memoryPercent: number;
  cpuPercent: number;
  responsibleMemberId: string | null;
}

export const DEFAULT_MACHINE_ALERT_SETTINGS: MachineAlertSettings = {
  diskPercent: 90,
  memoryPercent: 90,
  cpuPercent: 95,
  responsibleMemberId: null,
};

export function machineAlertLevel(settings: MachineAlertSettings, metric: MachineMetric): number {
  return metric === "disk" ? settings.diskPercent : metric === "memory" ? settings.memoryPercent : settings.cpuPercent;
}

export function machineMetricRatio(metrics: MachineMetrics, metric: MachineMetric): number | null {
  if (metric === "cpu") return metrics.cpuPercent === null ? null : metrics.cpuPercent / 100;
  if (metric === "disk") {
    const { diskUsedBytes: used, diskFreeBytes: free } = metrics;
    if (used === null || free === null || used + free <= 0) return null;
    return Math.min(1, Math.max(0, used / (used + free)));
  }
  const { memoryTotalBytes: total, memoryAvailableBytes: free } = metrics;
  if (total === null || free === null || total <= 0) return null;
  return Math.min(1, Math.max(0, (total - free) / total));
}

export type MachineMetricTone = "normal" | "warning" | "danger";

export function machineMetricPercent(metrics: MachineMetrics, metric: MachineMetric): number | null {
  const ratio = machineMetricRatio(metrics, metric);
  return ratio === null ? null : Math.floor(ratio * 100);
}

export function machineMetricTone(percent: number | null, level: number | null): MachineMetricTone {
  if (percent === null || level === null || percent < level) return "normal";
  return percent >= Math.max(95, level + 10) ? "danger" : "warning";
}

const isCount = (value: unknown): value is number =>
  typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
const isNullableCount = (value: unknown): value is number | null => value === null || isCount(value);
const isPercent = (value: unknown): value is number => isCount(value) && value <= 100;
const isLevel = (value: unknown): value is number =>
  isCount(value) && value >= MACHINE_ALERT_LEVEL_MIN && value <= MACHINE_ALERT_LEVEL_MAX;

export function decodeMachineMetrics(value: unknown): MachineMetrics {
  if (
    !isDynamicRecord(value) ||
    !isNullableCount(value.diskUsedBytes) ||
    !isNullableCount(value.diskFreeBytes) ||
    !isNullableCount(value.diskTotalBytes) ||
    !isNullableCount(value.memoryAvailableBytes) ||
    !isNullableCount(value.memoryTotalBytes) ||
    !(value.cpuPercent === null || (isCount(value.cpuPercent) && value.cpuPercent <= 100)) ||
    !isCount(value.cpuMillicores) ||
    !(value.gpuPercent === undefined || value.gpuPercent === null || isPercent(value.gpuPercent)) ||
    !isString(value.checkedAt) ||
    value.checkedAt.length > 64
  )
    throw new Error("Invalid machine metrics.");
  return {
    diskUsedBytes: value.diskUsedBytes,
    diskFreeBytes: value.diskFreeBytes,
    diskTotalBytes: value.diskTotalBytes,
    memoryAvailableBytes: value.memoryAvailableBytes,
    memoryTotalBytes: value.memoryTotalBytes,
    cpuPercent: value.cpuPercent,
    cpuMillicores: value.cpuMillicores,
    ...(value.gpuPercent === undefined ? {} : { gpuPercent: value.gpuPercent }),
    ...machineDevices(value),
    checkedAt: value.checkedAt,
  };
}

const isDeviceName = (value: unknown): value is string => isString(value) && value.length <= MACHINE_DEVICE_NAME_MAX;

function decodeList<T>(value: unknown, item: (entry: DynamicRecord) => T | null): T[] | undefined {
  if (!Array.isArray(value) || value.length > MACHINE_DEVICES_MAX) return undefined;
  const items: T[] = [];
  for (const entry of value) {
    const decoded = isDynamicRecord(entry) ? item(entry) : null;
    if (decoded === null) return undefined;
    items.push(decoded);
  }
  return items;
}

/** The optional `gpus` and `disks` lists: a list that is not valid is left out, so the single numbers still show. */
export function machineDevices(value: DynamicRecord): Pick<MachineMetrics, "gpus" | "disks"> {
  const gpus = decodeList<MachineGpu>(value.gpus, (gpu) =>
    isDeviceName(gpu.name) && (gpu.percent === null || gpu.percent === undefined || isPercent(gpu.percent))
      ? { name: gpu.name, percent: gpu.percent ?? null }
      : null,
  );
  const disks = decodeList<MachineDrive>(value.disks, (disk) =>
    isDeviceName(disk.name) &&
    isDeviceName(disk.mount) &&
    isCount(disk.freeBytes) &&
    isCount(disk.totalBytes) &&
    disk.freeBytes <= disk.totalBytes
      ? { name: disk.name, mount: disk.mount, freeBytes: disk.freeBytes, totalBytes: disk.totalBytes }
      : null,
  );
  return { ...(gpus ? { gpus } : {}), ...(disks ? { disks } : {}) };
}

export function decodeOptionalMachineMetrics(value: unknown): MachineMetrics | null {
  return value === null ? null : decodeMachineMetrics(value);
}

export function decodeMachineLoadReading(value: unknown): MachineLoadReading {
  if (
    !isDynamicRecord(value) ||
    !(value.cpuPercent === null || isPercent(value.cpuPercent)) ||
    !isCount(value.cpuMillicores) ||
    !isNullableCount(value.memoryAvailableBytes) ||
    !isNullableCount(value.memoryTotalBytes) ||
    !(value.gpuPercent === null || isPercent(value.gpuPercent))
  )
    throw new Error("Invalid machine load.");
  return {
    cpuPercent: value.cpuPercent,
    cpuMillicores: value.cpuMillicores,
    memoryAvailableBytes: value.memoryAvailableBytes,
    memoryTotalBytes: value.memoryTotalBytes,
    gpuPercent: value.gpuPercent,
  };
}

export function decodeOptionalMachineLoadReading(value: unknown): MachineLoadReading | null {
  return value === null ? null : decodeMachineLoadReading(value);
}

export function decodeMachineAlertSettings(value: unknown): MachineAlertSettings {
  if (
    !isDynamicRecord(value) ||
    !isLevel(value.diskPercent) ||
    !isLevel(value.memoryPercent) ||
    !isLevel(value.cpuPercent) ||
    !(
      value.responsibleMemberId === null ||
      (isString(value.responsibleMemberId) &&
        value.responsibleMemberId.length > 0 &&
        value.responsibleMemberId.length <= 128)
    )
  )
    throw new Error("Invalid machine alert settings.");
  return {
    diskPercent: value.diskPercent,
    memoryPercent: value.memoryPercent,
    cpuPercent: value.cpuPercent,
    responsibleMemberId: value.responsibleMemberId,
  };
}
