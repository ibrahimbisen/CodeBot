import { integerInRange, isBoundedString } from "./ipc-bounded-values";
import { DEV_SERVER_LIMITS } from "./ipc-dev-servers";
import { TERMINAL_LIMITS, type TerminalSize } from "./ipc-terminal";
import { isDynamicRecord, isOneOf, isString } from "./runtime-values";

export const REMOTE_TERMINAL_LIMITS = {
  key: 128,
  input: 32_768,
  output: 262_144,
  waitMs: 10_000,
} as const;

export const REMOTE_TOOLS_ACCESS_LEVELS = ["owner", "admins"] as const;

export type RemoteToolsAccess = (typeof REMOTE_TOOLS_ACCESS_LEVELS)[number];

export interface RemoteToolsPolicy {
  access: RemoteToolsAccess;
}

export const DEFAULT_REMOTE_TOOLS_POLICY: RemoteToolsPolicy = { access: "owner" };

export interface RemoteTerminal {
  id: string;
  shell: string;
  cwd: string;
  startedAt: number;
  running: boolean;
}

export interface RemoteTerminalList {
  terminals: RemoteTerminal[];
}

export interface RemoteTerminalRef {
  id: string;
}

export interface OpenRemoteTerminalInput extends TerminalSize {
  key: string;
  cwd: string | null;
}

export interface ReadRemoteTerminalInput extends RemoteTerminalRef {
  after: number;
  waitMs: number;
}

export interface RemoteTerminalOutput {
  data: string;
  from: number;
  next: number;
  inputSequence: number;
  running: boolean;
  exitCode: number | null;
}

export interface WriteRemoteTerminalInput extends RemoteTerminalRef {
  sequence: number;
  data: string;
}

export interface RemoteTerminalInputWritten {
  sequence: number;
}

export interface ResizeRemoteTerminalInput extends RemoteTerminalRef, TerminalSize {}

export interface OpenRemoteDevServerInput {
  id: string;
  port: number;
  agentId?: string;
  threadId?: string;
}

export interface RemoteDevServerPage {
  tabId: string;
}

const isPosition = (value: unknown): value is number => integerInRange(value, 0, Number.MAX_SAFE_INTEGER);
const isId = (value: unknown): value is string => isBoundedString(value, TERMINAL_LIMITS.id) && value.length > 0;
const isDimension = (value: unknown): value is number =>
  integerInRange(value, TERMINAL_LIMITS.minSize, TERMINAL_LIMITS.maxSize);

export function isRemoteToolsPolicy(value: unknown): value is RemoteToolsPolicy {
  return isDynamicRecord(value) && isOneOf(REMOTE_TOOLS_ACCESS_LEVELS, value.access);
}

export function isRemoteTerminal(value: unknown): value is RemoteTerminal {
  return (
    isDynamicRecord(value) &&
    isId(value.id) &&
    isBoundedString(value.shell, TERMINAL_LIMITS.text) &&
    isBoundedString(value.cwd, TERMINAL_LIMITS.text) &&
    isPosition(value.startedAt) &&
    typeof value.running === "boolean"
  );
}

export function isRemoteTerminalList(value: unknown): value is RemoteTerminalList {
  return isDynamicRecord(value) && Array.isArray(value.terminals) && value.terminals.every(isRemoteTerminal);
}

export function isRemoteTerminalOutput(value: unknown): value is RemoteTerminalOutput {
  return (
    isDynamicRecord(value) &&
    isString(value.data) &&
    value.data.length <= REMOTE_TERMINAL_LIMITS.output &&
    isPosition(value.from) &&
    isPosition(value.next) &&
    isPosition(value.inputSequence) &&
    typeof value.running === "boolean" &&
    (value.exitCode === null || isPosition(value.exitCode))
  );
}

export function isRemoteTerminalInputWritten(value: unknown): value is RemoteTerminalInputWritten {
  return isDynamicRecord(value) && isPosition(value.sequence);
}

export function isRemoteTerminalRef(value: unknown): value is RemoteTerminalRef {
  return isDynamicRecord(value) && isId(value.id);
}

export function isOpenRemoteTerminalInput(value: unknown): value is OpenRemoteTerminalInput {
  return (
    isDynamicRecord(value) &&
    isBoundedString(value.key, REMOTE_TERMINAL_LIMITS.key) &&
    value.key.length > 0 &&
    (value.cwd === null || isBoundedString(value.cwd, TERMINAL_LIMITS.text)) &&
    isDimension(value.cols) &&
    isDimension(value.rows)
  );
}

export function isReadRemoteTerminalInput(value: unknown): value is ReadRemoteTerminalInput {
  return (
    isDynamicRecord(value) &&
    isId(value.id) &&
    isPosition(value.after) &&
    integerInRange(value.waitMs, 0, REMOTE_TERMINAL_LIMITS.waitMs)
  );
}

export function isWriteRemoteTerminalInput(value: unknown): value is WriteRemoteTerminalInput {
  return (
    isDynamicRecord(value) &&
    isId(value.id) &&
    isPosition(value.sequence) &&
    isBoundedString(value.data, REMOTE_TERMINAL_LIMITS.input)
  );
}

export function isResizeRemoteTerminalInput(value: unknown): value is ResizeRemoteTerminalInput {
  return isDynamicRecord(value) && isId(value.id) && isDimension(value.cols) && isDimension(value.rows);
}

export function isOpenRemoteDevServerInput(value: unknown): value is OpenRemoteDevServerInput {
  return (
    isDynamicRecord(value) &&
    isBoundedString(value.id, DEV_SERVER_LIMITS.id) &&
    value.id.length > 0 &&
    integerInRange(value.port, 1, 65_535) &&
    (value.agentId === undefined || isId(value.agentId)) &&
    (value.threadId === undefined || isId(value.threadId))
  );
}

export function isRemoteDevServerPage(value: unknown): value is RemoteDevServerPage {
  return isDynamicRecord(value) && isId(value.tabId);
}
