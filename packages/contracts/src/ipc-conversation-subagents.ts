import { isBoundedString, isIdentifier, isNullableBoundedString } from "./ipc-bounded-values";
import { isDynamicRecord, isOneOf } from "./runtime-values";

export const CONVERSATION_SUBAGENTS_ITEM_TYPE = "subagents";

export const CONVERSATION_SUBAGENT_STATUSES = ["running", "completed", "failed", "stopped"] as const;
export type ConversationSubagentStatus = (typeof CONVERSATION_SUBAGENT_STATUSES)[number];

export const CONVERSATION_SUBAGENT_STEP_KINDS = [
  "thinking",
  "text",
  "search",
  "read",
  "edit",
  "command",
  "web",
  "tool",
] as const;
export type ConversationSubagentStepKind = (typeof CONVERSATION_SUBAGENT_STEP_KINDS)[number];

export interface ConversationSubagentStep {
  id: string;
  kind: ConversationSubagentStepKind;
  text: string;
}

export interface ConversationSubagent {
  id: string;
  title: string;
  agentType: string | null;
  prompt: string | null;
  status: ConversationSubagentStatus;
  startedAt: string;
  endedAt: string | null;
  steps: ConversationSubagentStep[];
  error: string | null;
  background?: true;
  taskId?: string;
  /** The card of the subagent that started this one. Missing for a subagent of the main agent. */
  parentId?: string;
  /** The model name that the provider reported for this subagent, as it gave it. */
  model?: string;
  effort?: string;
}

/** `agent:stop-subagents`: stop these tasks (a subagent and the helpers it started). The turn goes on. */
export interface StopSubagentsInput {
  agentId: string;
  taskIds: string[];
}

export interface ReadSubagentTranscriptInput {
  agentId: string;
  taskId: string;
}

/** The saved transcript of one subagent. `omitted` steps at its start and a cut file start are said in the view. */
export interface SubagentTranscript {
  task: string | null;
  steps: ConversationSubagentStep[];
  answer: string | null;
  omitted: number;
  partial: boolean;
}

export const CONVERSATION_SUBAGENT_LIMIT = 24;
export const CONVERSATION_SUBAGENT_STEP_LIMIT = 40;
export const CONVERSATION_SUBAGENT_TITLE_LIMIT = 300;
const AGENT_TYPE_LIMIT = 80;
const MODEL_LIMIT = 80;
const EFFORT_LIMIT = 20;
const PROMPT_LIMIT = 2_000;
const STEP_TEXT_LIMIT = 500;
const ERROR_LIMIT = 500;
const TIME_LIMIT = 160;

export function isConversationSubagents(value: unknown): value is ConversationSubagent[] {
  return Array.isArray(value) && value.length <= CONVERSATION_SUBAGENT_LIMIT && value.every(isConversationSubagent);
}

function isConversationSubagent(value: unknown): value is ConversationSubagent {
  return (
    isDynamicRecord(value) &&
    isIdentifier(value.id) &&
    isBoundedString(value.title, CONVERSATION_SUBAGENT_TITLE_LIMIT) &&
    isNullableBoundedString(value.agentType, AGENT_TYPE_LIMIT) &&
    isNullableBoundedString(value.prompt, PROMPT_LIMIT) &&
    isOneOf(CONVERSATION_SUBAGENT_STATUSES, value.status) &&
    isBoundedString(value.startedAt, TIME_LIMIT) &&
    isNullableBoundedString(value.endedAt, TIME_LIMIT) &&
    Array.isArray(value.steps) &&
    value.steps.length <= CONVERSATION_SUBAGENT_STEP_LIMIT &&
    value.steps.every(isConversationSubagentStep) &&
    isNullableBoundedString(value.error, ERROR_LIMIT) &&
    (value.background === undefined || value.background === true) &&
    (value.taskId === undefined || isIdentifier(value.taskId)) &&
    (value.parentId === undefined || isIdentifier(value.parentId)) &&
    (value.model === undefined || isBoundedString(value.model, MODEL_LIMIT)) &&
    (value.effort === undefined || isBoundedString(value.effort, EFFORT_LIMIT))
  );
}

function isConversationSubagentStep(value: unknown): value is ConversationSubagentStep {
  return (
    isDynamicRecord(value) &&
    isIdentifier(value.id) &&
    isOneOf(CONVERSATION_SUBAGENT_STEP_KINDS, value.kind) &&
    isBoundedString(value.text, STEP_TEXT_LIMIT)
  );
}

export function clampConversationSubagents(subagents: readonly ConversationSubagent[]): ConversationSubagent[] | null {
  const result: ConversationSubagent[] = [];
  const ids = new Set<string>();
  for (const subagent of subagents) {
    if (result.length >= CONVERSATION_SUBAGENT_LIMIT) break;
    if (!isIdentifier(subagent.id) || ids.has(subagent.id)) continue;
    ids.add(subagent.id);
    const steps = subagent.steps.flatMap((step): ConversationSubagentStep[] => {
      const text = clampText(step.text, STEP_TEXT_LIMIT);
      return text && isIdentifier(step.id) ? [{ id: step.id, kind: step.kind, text }] : [];
    });
    const model = nullableText(subagent.model ?? null, MODEL_LIMIT);
    const effort = nullableText(subagent.effort ?? null, EFFORT_LIMIT);
    result.push({
      id: subagent.id,
      title: clampText(subagent.title, CONVERSATION_SUBAGENT_TITLE_LIMIT),
      agentType: nullableText(subagent.agentType, AGENT_TYPE_LIMIT),
      prompt: nullableText(subagent.prompt, PROMPT_LIMIT, false),
      status: subagent.status,
      startedAt: subagent.startedAt.slice(0, TIME_LIMIT),
      endedAt: subagent.endedAt === null ? null : subagent.endedAt.slice(0, TIME_LIMIT),
      steps: steps.slice(-CONVERSATION_SUBAGENT_STEP_LIMIT),
      error: nullableText(subagent.error, ERROR_LIMIT),
      ...(subagent.background ? { background: true as const } : {}),
      ...(isIdentifier(subagent.taskId) ? { taskId: subagent.taskId } : {}),
      ...(isIdentifier(subagent.parentId) && subagent.parentId !== subagent.id ? { parentId: subagent.parentId } : {}),
      ...(model ? { model } : {}),
      ...(effort ? { effort } : {}),
    });
  }
  return result.length ? result : null;
}

function clampText(value: string, limit: number, oneLine = true): string {
  return (oneLine ? value.replace(/\s+/gu, " ") : value).trim().slice(0, limit);
}

function nullableText(value: string | null, limit: number, oneLine = true): string | null {
  return value === null ? null : clampText(value, limit, oneLine) || null;
}

export function conversationSubagentsText(subagents: readonly ConversationSubagent[]): string {
  return subagents.map((subagent) => `- ${subagent.title || subagent.agentType || subagent.id}`).join("\n");
}

const TRANSCRIPT_STEP_LIMIT = 400;
const TRANSCRIPT_STEP_TEXT_LIMIT = 4_000;
const TRANSCRIPT_TASK_LIMIT = 20_000;

export function isSubagentTranscript(value: unknown): value is SubagentTranscript {
  return (
    isDynamicRecord(value) &&
    isNullableBoundedString(value.task, TRANSCRIPT_TASK_LIMIT) &&
    isNullableBoundedString(value.answer, TRANSCRIPT_STEP_TEXT_LIMIT) &&
    typeof value.omitted === "number" &&
    Number.isSafeInteger(value.omitted) &&
    value.omitted >= 0 &&
    typeof value.partial === "boolean" &&
    Array.isArray(value.steps) &&
    value.steps.length <= TRANSCRIPT_STEP_LIMIT &&
    value.steps.every(
      (step) =>
        isDynamicRecord(step) &&
        isIdentifier(step.id) &&
        isOneOf(CONVERSATION_SUBAGENT_STEP_KINDS, step.kind) &&
        isBoundedString(step.text, TRANSCRIPT_STEP_TEXT_LIMIT),
    )
  );
}
