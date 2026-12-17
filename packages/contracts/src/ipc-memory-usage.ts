import { integerInRange, isBoundedString, isNullableBoundedString } from "./ipc-bounded-values";
import { isDynamicRecord, isOneOf } from "./runtime-values";

export const MEMORY_PART_KINDS = [
  "app",
  "windows",
  "graphics",
  "browser",
  "agent",
  "shared-agents",
  "dev-servers",
  "servers",
  "other",
] as const;
export type MemoryPartKind = (typeof MEMORY_PART_KINDS)[number];

export const MEMORY_ROLE_KINDS = ["main", "tools", "dev-server"] as const;
export type MemoryRoleKind = (typeof MEMORY_ROLE_KINDS)[number];

export const MEMORY_MEASURES = ["footprint", "resident"] as const;
export type MemoryMeasure = (typeof MEMORY_MEASURES)[number];

export const MEMORY_HISTORY_HOURS = [1, 24, 168] as const;
export type MemoryHistoryHours = (typeof MEMORY_HISTORY_HOURS)[number];

export interface MemoryAmount {
  bytes: number;
  processCount: number;
}

export interface MemoryRole extends MemoryAmount {
  kind: MemoryRoleKind;
}

export interface MemoryProgram extends MemoryAmount {
  name: string;
}

export interface MemoryAgent {
  id: string;
  name: string | null;
}

export interface MemoryLeakMark {
  growthBytes: number;
  minutes: number;
  whileIdle: boolean;
}

export interface MemoryPart extends MemoryAmount {
  id: string;
  kind: MemoryPartKind;
  agents: MemoryAgent[];
  roles: MemoryRole[];
  programs: MemoryProgram[];
  hourChangeBytes: number | null;
  possibleLeak: MemoryLeakMark | null;
}

export interface MemoryPartHistory {
  id: string;
  bytes: (number | null)[];
}

export interface MemoryHistory {
  at: number[];
  parts: MemoryPartHistory[];
}

export interface MemoryUsage extends MemoryAmount {
  at: number;
  measure: MemoryMeasure;
  computerBytes: number;
  parts: MemoryPart[];
  history: MemoryHistory;
}

export interface ReadMemoryUsageInput {
  hours: MemoryHistoryHours;
}

export interface MemoryUsageReport {
  text: string;
}

const MAX_TEXT = 1_000;
const MAX_REPORT_TEXT = 1_000_000;

function isSize(value: unknown): value is number {
  return integerInRange(value, 0, Number.MAX_SAFE_INTEGER);
}

function isAmount(value: unknown): value is MemoryAmount {
  return isDynamicRecord(value) && isSize(value.bytes) && isSize(value.processCount);
}

function isRole(value: unknown): value is MemoryRole {
  return isDynamicRecord(value) && isOneOf(MEMORY_ROLE_KINDS, value.kind) && isAmount(value);
}

function isProgram(value: unknown): value is MemoryProgram {
  return isDynamicRecord(value) && isBoundedString(value.name, MAX_TEXT) && isAmount(value);
}

function isAgent(value: unknown): value is MemoryAgent {
  return isDynamicRecord(value) && isBoundedString(value.id, MAX_TEXT) && isNullableBoundedString(value.name, MAX_TEXT);
}

function isLeakMark(value: unknown): value is MemoryLeakMark {
  return (
    isDynamicRecord(value) && isSize(value.growthBytes) && isSize(value.minutes) && typeof value.whileIdle === "boolean"
  );
}

function isPart(value: unknown): value is MemoryPart {
  return (
    isDynamicRecord(value) &&
    isBoundedString(value.id, MAX_TEXT) &&
    isOneOf(MEMORY_PART_KINDS, value.kind) &&
    isAmount(value) &&
    Array.isArray(value.agents) &&
    value.agents.every(isAgent) &&
    Array.isArray(value.roles) &&
    value.roles.every(isRole) &&
    Array.isArray(value.programs) &&
    value.programs.every(isProgram) &&
    (value.hourChangeBytes === null ||
      integerInRange(value.hourChangeBytes, Number.MIN_SAFE_INTEGER, Number.MAX_SAFE_INTEGER)) &&
    (value.possibleLeak === null || isLeakMark(value.possibleLeak))
  );
}

function isHistory(value: unknown): value is MemoryHistory {
  if (!isDynamicRecord(value) || !Array.isArray(value.at) || !value.at.every(isSize)) return false;
  const points = value.at.length;
  return (
    Array.isArray(value.parts) &&
    value.parts.every(
      (part) =>
        isDynamicRecord(part) &&
        isBoundedString(part.id, MAX_TEXT) &&
        Array.isArray(part.bytes) &&
        part.bytes.length === points &&
        part.bytes.every((bytes) => bytes === null || isSize(bytes)),
    )
  );
}

export function isMemoryUsage(value: unknown): value is MemoryUsage {
  return (
    isDynamicRecord(value) &&
    isSize(value.at) &&
    isOneOf(MEMORY_MEASURES, value.measure) &&
    isSize(value.computerBytes) &&
    isAmount(value) &&
    Array.isArray(value.parts) &&
    value.parts.every(isPart) &&
    isHistory(value.history)
  );
}

export function isReadMemoryUsageInput(value: unknown): value is ReadMemoryUsageInput {
  return isDynamicRecord(value) && isOneOf(MEMORY_HISTORY_HOURS, value.hours);
}

export function isMemoryUsageReport(value: unknown): value is MemoryUsageReport {
  return isDynamicRecord(value) && isBoundedString(value.text, MAX_REPORT_TEXT);
}
