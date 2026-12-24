import { isBoundedString, isIdentifier } from "./ipc-bounded-values";
import { isBoolean, isDynamicRecord, isNumber, isOneOf } from "./runtime-values";

export const AGENT_CHECKER_LIMITS = {
  message: 4_000,
  minIntervalMinutes: 1,
  maxIntervalMinutes: 1_440,
  maxHours: 72,
  maxMessages: 200,
  doneOnlyHours: 24,
  doneOnlyMessages: 100,
  countOnlyHours: 168,
  running: 5,
  listed: 15,
} as const;

export const AGENT_CHECKER_STATUSES = ["running", "paused", "ended"] as const;
export type AgentCheckerStatus = (typeof AGENT_CHECKER_STATUSES)[number];

export const AGENT_CHECKER_END_REASONS = ["done", "count", "time", "stopped", "access", "send-failed"] as const;
export type AgentCheckerEndReason = (typeof AGENT_CHECKER_END_REASONS)[number];

export const AGENT_CHECKER_ACTIONS = ["pause", "resume", "stop", "remove"] as const;
export type AgentCheckerAction = (typeof AGENT_CHECKER_ACTIONS)[number];

export interface AgentChecker {
  id: string;
  agentId: string;
  message: string;
  intervalMinutes: number;
  onDone: boolean;
  hours: number | null;
  count: number | null;
  maxMessages: number;
  sent: number;
  endsAt: string;
  nextAt: string | null;
  waiting: boolean;
  status: AgentCheckerStatus;
  endReason: AgentCheckerEndReason | null;
  endedAt: string | null;
}

export interface AgentCheckerList {
  checkers: AgentChecker[];
}

export interface AgentCheckerListInput {
  agentId: string;
}

export interface StartAgentCheckerInput {
  agentId: string;
  message: string;
  intervalMinutes: number;
  onDone: boolean;
  hours?: number;
  count?: number;
}

export interface ControlAgentCheckerInput {
  agentId: string;
  checkerId: string;
  action: AgentCheckerAction;
}

function invalidCheckerRequest(): Error {
  return new Error("Invalid checker request.");
}

function isWholeNumber(value: unknown, low: number, high: number): value is number {
  return isNumber(value) && Number.isSafeInteger(value) && value >= low && value <= high;
}

export function parseAgentCheckerListInput(value: unknown): AgentCheckerListInput {
  if (!isDynamicRecord(value) || !isIdentifier(value.agentId)) throw invalidCheckerRequest();
  return { agentId: value.agentId };
}

export function parseStartAgentChecker(value: unknown): StartAgentCheckerInput {
  const limits = AGENT_CHECKER_LIMITS;
  if (
    !isDynamicRecord(value) ||
    !isIdentifier(value.agentId) ||
    !isBoundedString(value.message, limits.message) ||
    value.message.trim().length === 0 ||
    !isWholeNumber(value.intervalMinutes, limits.minIntervalMinutes, limits.maxIntervalMinutes) ||
    !isBoolean(value.onDone) ||
    !(value.hours === undefined || isWholeNumber(value.hours, 1, limits.maxHours)) ||
    !(value.count === undefined || isWholeNumber(value.count, 1, limits.maxMessages))
  ) {
    throw invalidCheckerRequest();
  }
  return {
    agentId: value.agentId,
    message: value.message,
    intervalMinutes: value.intervalMinutes,
    onDone: value.onDone,
    ...(value.hours === undefined ? {} : { hours: value.hours }),
    ...(value.count === undefined ? {} : { count: value.count }),
  };
}

export function parseControlAgentChecker(value: unknown): ControlAgentCheckerInput {
  if (
    !isDynamicRecord(value) ||
    !isIdentifier(value.agentId) ||
    !isIdentifier(value.checkerId) ||
    !isOneOf(AGENT_CHECKER_ACTIONS, value.action)
  ) {
    throw invalidCheckerRequest();
  }
  return { agentId: value.agentId, checkerId: value.checkerId, action: value.action };
}

function isAgentChecker(value: unknown): value is AgentChecker {
  const count = (entry: unknown) => isWholeNumber(entry, 0, Number.MAX_SAFE_INTEGER);
  const time = (entry: unknown) => isBoundedString(entry, 64);
  return (
    isDynamicRecord(value) &&
    isIdentifier(value.id) &&
    isIdentifier(value.agentId) &&
    isBoundedString(value.message, AGENT_CHECKER_LIMITS.message * 4) &&
    count(value.intervalMinutes) &&
    isBoolean(value.onDone) &&
    (value.hours === null || count(value.hours)) &&
    (value.count === null || count(value.count)) &&
    count(value.maxMessages) &&
    count(value.sent) &&
    time(value.endsAt) &&
    (value.nextAt === null || time(value.nextAt)) &&
    isBoolean(value.waiting) &&
    isOneOf(AGENT_CHECKER_STATUSES, value.status) &&
    (value.endReason === null || isOneOf(AGENT_CHECKER_END_REASONS, value.endReason)) &&
    (value.endedAt === null || time(value.endedAt))
  );
}

export function isAgentCheckerList(value: unknown): value is AgentCheckerList {
  return isDynamicRecord(value) && Array.isArray(value.checkers) && value.checkers.every(isAgentChecker);
}
