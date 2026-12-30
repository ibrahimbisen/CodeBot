import { type AgentLook, decodeAgentLook } from "./ipc-agent-identity";
import { isDynamicRecord, isOneOf, isString } from "./runtime-values";
import { MACHINE_USAGE_KINDS, MACHINE_USAGE_LIMITS } from "./team-protocol/machine-usage-v1";

export type ComputerUsageKind = (typeof MACHINE_USAGE_KINDS)[number];

export interface ComputerUsageAgent {
  id: string;
  name: string;
  look: AgentLook | null;
}

export interface ComputerUsagePart {
  kind: ComputerUsageKind;
  share: number;
  agents: ComputerUsageAgent[];
}

export interface ComputerUsageProgram {
  name: string;
  share: number;
}

export interface ComputerUsageDivision {
  parts: ComputerUsagePart[];
  programs: ComputerUsageProgram[];
}

export interface ComputerUsage {
  cpu: ComputerUsageDivision | null;
  memory: ComputerUsageDivision | null;
  memoryTotalBytes: number | null;
}

function invalid(): Error {
  return new Error("Invalid computer use.");
}

function isShare(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 && value <= MACHINE_USAGE_LIMITS.whole;
}

function isName(value: unknown): value is string {
  return isString(value) && value.length <= MACHINE_USAGE_LIMITS.name;
}

function decodeAgent(value: unknown): ComputerUsageAgent {
  if (!isDynamicRecord(value) || !isName(value.id) || !isName(value.name)) throw invalid();
  return { id: value.id, name: value.name, look: decodeAgentLook(value) };
}

function decodePart(value: unknown): ComputerUsagePart {
  if (
    !isDynamicRecord(value) ||
    !isOneOf(MACHINE_USAGE_KINDS, value.kind) ||
    !isShare(value.share) ||
    !Array.isArray(value.agents)
  )
    throw invalid();
  return { kind: value.kind, share: value.share, agents: value.agents.map(decodeAgent) };
}

function decodeProgram(value: unknown): ComputerUsageProgram {
  if (!isDynamicRecord(value) || !isName(value.name) || !isShare(value.share)) throw invalid();
  return { name: value.name, share: value.share };
}

function decodeDivision(value: unknown): ComputerUsageDivision | null {
  if (value === null) return null;
  if (!isDynamicRecord(value) || !Array.isArray(value.parts)) throw invalid();
  const parts = value.parts.map(decodePart);
  if (parts.reduce((total, part) => total + part.share, 0) !== MACHINE_USAGE_LIMITS.whole) throw invalid();
  return { parts, programs: Array.isArray(value.programs) ? value.programs.map(decodeProgram) : [] };
}

export function decodeComputerUsage(value: unknown): ComputerUsage {
  if (!isDynamicRecord(value)) throw invalid();
  const total = value.memoryTotalBytes;
  if (total !== null && !(typeof total === "number" && Number.isSafeInteger(total) && total >= 0)) throw invalid();
  return { cpu: decodeDivision(value.cpu), memory: decodeDivision(value.memory), memoryTotalBytes: total };
}

export function decodeOptionalComputerUsage(value: unknown): ComputerUsage | null {
  return value === null ? null : decodeComputerUsage(value);
}
