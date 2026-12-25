import { isIdentifier } from "./ipc-bounded-values";
import { isBoolean, isDynamicRecord, isString } from "./runtime-values";

export interface ReadChatRewindInput {
  agentId: string;
  messageId?: string;
}

export interface RewindChatInput {
  agentId: string;
  messageId: string;
}

export interface UndoChatRewindInput {
  agentId: string;
  rewindId: string;
}

export interface ChatRewindOffer {
  laterMessages: number;
  stoppingHelpers: number;
  working: boolean;
  pausesWork: boolean;
}

export interface ChatRewindUndo {
  rewindId: string;
  messageCount: number;
}

export interface ChatRewindState {
  offer: ChatRewindOffer | null;
  undo: ChatRewindUndo | null;
}

function count(value: unknown): value is number {
  return Number.isSafeInteger(value) && Number(value) >= 0;
}

export function isChatRewindUndo(value: unknown): value is ChatRewindUndo {
  return isDynamicRecord(value) && isString(value.rewindId) && count(value.messageCount);
}

function isChatRewindOffer(value: unknown): value is ChatRewindOffer {
  return (
    isDynamicRecord(value) &&
    count(value.laterMessages) &&
    count(value.stoppingHelpers) &&
    isBoolean(value.working) &&
    isBoolean(value.pausesWork)
  );
}

export function isChatRewindState(value: unknown): value is ChatRewindState {
  return (
    isDynamicRecord(value) &&
    (value.offer === null || isChatRewindOffer(value.offer)) &&
    (value.undo === null || isChatRewindUndo(value.undo))
  );
}

function invalidRewindRequest(): TypeError {
  return new TypeError("Invalid chat rewind request.");
}

export function parseReadChatRewind(value: unknown): ReadChatRewindInput {
  if (!isDynamicRecord(value) || !isIdentifier(value.agentId)) throw invalidRewindRequest();
  if (value.messageId === undefined) return { agentId: value.agentId };
  if (!isIdentifier(value.messageId)) throw invalidRewindRequest();
  return { agentId: value.agentId, messageId: value.messageId };
}

export function parseRewindChat(value: unknown): RewindChatInput {
  if (!isDynamicRecord(value) || !isIdentifier(value.agentId) || !isIdentifier(value.messageId))
    throw invalidRewindRequest();
  return { agentId: value.agentId, messageId: value.messageId };
}

export function parseUndoChatRewind(value: unknown): UndoChatRewindInput {
  if (!isDynamicRecord(value) || !isIdentifier(value.agentId) || !isIdentifier(value.rewindId))
    throw invalidRewindRequest();
  return { agentId: value.agentId, rewindId: value.rewindId };
}
