import { INPUT_LIMITS } from "./input-limits";
import { type AgentLook, decodeAgentLook } from "./ipc-agent-identity";
import type { AvatarImageInput } from "./ipc-agents";
import { isBoundedString, isIdentifier } from "./ipc-bounded-values";
import { isChannelFolderPaths } from "./ipc-channel-folders";
import { type ConversationMessage, isConversationMessage } from "./ipc-conversation-messages";
import { optionalHistoryExtent } from "./ipc-decoding";
import { type DynamicRecord, isDynamicRecord, isOneOf, isString } from "./runtime-values";

export const CHANNEL_CHATS_CAPABILITY = "channel-chats-v1";
export const CHANNEL_DELETE_CAPABILITY = "channel-delete-v1";
export const CHANNEL_TASK_CANCEL_CAPABILITY = "channel-task-cancel-v1";
export const SIGNED_OUT_CHANNEL_MEMBER_ID = "local";
export const CHANNEL_PARALLEL_LIMIT = 2;
export const CHANNEL_ASSIGNMENT_LIMIT = 8;
export const CHANNEL_ASSIGNMENT_LIMIT_ERROR =
  "The automatic assignment limit was reached. Continue or reassign this task.";

export interface ChannelMember {
  agentId: string;
}

export interface ChannelIcon {
  name: string;
  hue: number;
}

export const CHANNEL_ICON_NAMES = [
  "megaphone",
  "chart",
  "lifebuoy",
  "search",
  "briefcase",
  "code",
  "globe",
  "mail",
  "calendar",
  "gift",
  "palette",
  "brain",
  "book",
  "sparkles",
  "star",
  "zap",
  "shield",
  "store",
  "workflow",
  "card",
] as const;

export type ChannelIconName = (typeof CHANNEL_ICON_NAMES)[number];

export const CHANNEL_TALK_MODES = ["agents", "people"] as const;
export type ChannelTalk = (typeof CHANNEL_TALK_MODES)[number];
export const CHANNEL_AGENTS_ANSWER_MODES = ["auto", "mention"] as const;
export type ChannelAgentsAnswer = (typeof CHANNEL_AGENTS_ANSWER_MODES)[number];
export const CHANNEL_PEOPLE_LIMIT = 200;
export const CHANNEL_MENTION_LIMIT = 50;

export type ChannelPersonSince = "start" | number;

export interface ChannelPerson {
  memberId: string;
  since?: ChannelPersonSince;
}

export interface ChannelDraft {
  name: string;
  title: string;
  instructions: string;
  members: ChannelMember[];
  leadAgentId: string | null;
  isolated?: boolean;
  browser?: ChannelBrowser;
  icon?: ChannelIcon | null;
  people?: ChannelPerson[];
  talk?: ChannelTalk;
  agentsAnswer?: ChannelAgentsAnswer;
}

export type ChannelBrowser = { kind: "members" } | { kind: "none" } | { kind: "member"; agentId: string };

export const CHANNEL_BROWSER_MEMBERS: ChannelBrowser = { kind: "members" };

export function isChannelBrowser(value: unknown): value is ChannelBrowser {
  if (!isDynamicRecord(value)) return false;
  if (value.kind === "members" || value.kind === "none") return Object.keys(value).length === 1;
  return value.kind === "member" && isIdentifier(value.agentId) && Object.keys(value).length === 2;
}

export function channelBrowserAgent(channel: Pick<ChannelDraft, "browser">): string | boolean {
  const browser = channel.browser ?? CHANNEL_BROWSER_MEMBERS;
  if (browser.kind === "member") return browser.agentId;
  return browser.kind === "members";
}

export function channelAllowsBrowser(channel: Pick<ChannelDraft, "browser">, agentId: string): boolean {
  const agent = channelBrowserAgent(channel);
  return typeof agent === "string" ? agent === agentId : agent;
}

export function withBrowserMember<T extends ChannelDraft>(channel: T): T {
  const browser = channel.browser;
  if (browser?.kind !== "member" || channel.members.some((member) => member.agentId === browser.agentId))
    return channel;
  return { ...channel, browser: { kind: "none" } };
}

export interface Channel extends ChannelDraft {
  id: string;
  archived: boolean;
  revision: number;
  createdAt: string;
  imageUrl?: string | null;
  folders?: string[];
  projectId?: string;
}

export interface SetChannelImageInput {
  channelId: string;
  image: AvatarImageInput | null;
}

export type ChannelTaskState = "queued" | "running" | "waiting" | "paused" | "completed" | "failed" | "cancelled";

export interface ChannelTask {
  id: string;
  channelId: string;
  parentTaskId: string | null;
  rootTaskId: string;
  ownerAgentId: string | null;
  requestMessageId: string;
  instruction: string;
  attachmentDraftIds: string[];
  expectedResult: string;
  sourceMessageIds: string[];
  dependencies: string[];
  resources: string[];
  state: ChannelTaskState;
  revision: number;
  assignmentCount: number;
  error: string | null;
  seenDependencies?: string[];
}

export interface ChannelMessage {
  id: string;
  channelId: string;
  sequence: number;
  author: { kind: "member" | "agent" | "coordinator"; id: string; name: string };
  taskId: string | null;
  superseded: boolean;
  message: ConversationMessage;
}

export interface DeleteChannelMessageInput {
  channelId: string;
  messageId: string;
}

export interface ChannelPreview {
  authorName: string;
  author?: { kind: ChannelMessage["author"]["kind"]; id: string };
  status?: ConversationMessage["status"];
  text: string;
  at: string;
}

export interface ChannelThread {
  agentId: string;
  threadId: string;
}

export const CHANNEL_PREVIEW_LIMIT = 160;

export interface ChannelSummary extends Channel {
  unreadCount: number;
  activeTasks: number;
  openTasks?: number;
  lastMessage: ChannelPreview | null;
  threads?: ChannelThread[];
}

export type ChannelTaskWait =
  | { taskId: string; agentId: string; reason: "agent-busy"; channelId: string; channelName: string }
  | { taskId: string; agentId: string; reason: "channel-full" };

export interface ChannelPage {
  channel: Channel;
  messages: ChannelMessage[];
  tasks: ChannelTask[];
  olderCursor: number | null;
  throughSequence: number;
  olderCount?: number;
  oldestAt?: string;
  waits?: ChannelTaskWait[];
  agentStates?: ChannelAgentState[];
}

export const CHANNEL_MESSAGE_TEXT_LIMIT = 100_000;
export const CHANNEL_AGENT_STATES = ["working", "approval", "failed"] as const;
export const CHANNEL_AGENT_STATE_LIMIT = 200;
export const CHANNEL_AGENT_STATE_REASON_LIMIT = 500;

export interface ChannelAgentState {
  taskId: string;
  agentId: string;
  name: string;
  state: (typeof CHANNEL_AGENT_STATES)[number];
  reason?: string | null;
  retry?: boolean;
  stop?: boolean;
}

export type ChannelCommand =
  | {
      type: "save";
      operationId: string;
      channelId: string;
      draft: ChannelDraft;
      update?: boolean;
    }
  | { type: "restore"; operationId: string; channelId: string }
  | { type: "archive"; operationId: string; channelId: string }
  | {
      type: "send";
      operationId: string;
      channelId: string;
      text: string;
      recipientAgentId: string | null;
      replyToMessageId: string | null;
      attachmentDraftIds: string[];
      mentionMemberIds?: string[];
      askAgents?: boolean;
    }
  | {
      type: "request";
      operationId: string;
      channelId: string;
      text: string;
      recipientAgentId: string | null;
      requestMessageId: string;
      origin: { kind: "routine"; routineId: string; routineName: string; runId: string };
    }
  | {
      type: "stop" | "resume" | "reassign" | "cancel";
      operationId: string;
      channelId: string;
      taskId: string;
      recipientAgentId: string | null;
    }
  | { type: "read"; operationId: string; channelId: string; throughSequence: number };

export interface ChannelReadInput {
  channelId: string;
  beforeSequence?: number | undefined;
}

export function normalizeChannelDraft(value: unknown): DynamicRecord | undefined {
  if (!isDynamicRecord(value)) return undefined;
  if (!("purpose" in value)) return value;
  const { purpose, ...rest } = value;
  return { title: "", instructions: isString(purpose) ? purpose : "", ...rest };
}

function normalizeSavedChannel(value: unknown): DynamicRecord | undefined {
  const channel = readableLead(readableBrowser(normalizeChannelDraft(value)));
  if (!channel || channel.icon === undefined || channel.icon === null || isChannelIcon(channel.icon)) return channel;
  const { icon: _unreadable, ...rest } = channel;
  return rest;
}

function readableLead(channel: DynamicRecord | undefined): DynamicRecord | undefined {
  if (!channel || !isIdentifier(channel.leadAgentId) || !Array.isArray(channel.members)) return channel;
  const members = channel.members.filter(isChannelMember);
  if (members.some((member) => member.agentId === channel.leadAgentId)) return channel;
  return { ...channel, leadAgentId: members[0]?.agentId ?? null };
}

function readableBrowser(channel: DynamicRecord | undefined): DynamicRecord | undefined {
  if (!channel || channel.browser === undefined) return channel;
  const members = Array.isArray(channel.members) ? channel.members.filter(isChannelMember) : [];
  if (isChannelBrowser(channel.browser) && browserIsMember(channel.browser, members)) return channel;
  return { ...channel, browser: { kind: "none" } };
}

export function isChannelDraft(
  value: unknown,
  instructionsLimit: number = INPUT_LIMITS.agentDescription,
): value is ChannelDraft {
  return (
    isDynamicRecord(value) &&
    isBoundedString(value.name, INPUT_LIMITS.agentName) &&
    value.name.trim().length > 0 &&
    isBoundedString(value.title, INPUT_LIMITS.agentTitle) &&
    isBoundedString(value.instructions, instructionsLimit) &&
    (value.isolated === undefined || typeof value.isolated === "boolean") &&
    (value.browser === undefined || isChannelBrowser(value.browser)) &&
    Array.isArray(value.members) &&
    value.members.length <= INPUT_LIMITS.agents &&
    value.members.every(isChannelMember) &&
    new Set(value.members.map((member) => member.agentId)).size === value.members.length &&
    (value.leadAgentId === null ||
      (isIdentifier(value.leadAgentId) && value.members.some((member) => member.agentId === value.leadAgentId))) &&
    (value.icon === undefined || value.icon === null || isChannelIcon(value.icon)) &&
    (value.people === undefined || isChannelPeople(value.people)) &&
    (value.talk === undefined || isOneOf(CHANNEL_TALK_MODES, value.talk)) &&
    (value.agentsAnswer === undefined || isOneOf(CHANNEL_AGENTS_ANSWER_MODES, value.agentsAnswer)) &&
    browserIsMember(value.browser, value.members)
  );
}

function isChannelPersonSince(value: unknown): value is ChannelPersonSince {
  return value === "start" || sequence(value);
}

function isChannelPerson(value: unknown): value is ChannelPerson {
  return (
    isDynamicRecord(value) &&
    isIdentifier(value.memberId) &&
    (value.since === undefined || isChannelPersonSince(value.since))
  );
}

export function isChannelPeople(value: unknown): value is ChannelPerson[] {
  return (
    Array.isArray(value) &&
    value.length <= CHANNEL_PEOPLE_LIMIT &&
    value.every(isChannelPerson) &&
    new Set(value.map((person) => person.memberId)).size === value.length
  );
}

function isStoredChannelPeople(value: unknown): boolean {
  return isChannelPeople(value) && value.every((person) => person.since !== undefined);
}

function browserIsMember(browser: unknown, members: readonly ChannelMember[]): boolean {
  return (
    !isChannelBrowser(browser) ||
    browser.kind !== "member" ||
    members.some((member) => member.agentId === browser.agentId)
  );
}

const CHANNEL_ICON_NAME = /^[a-z][a-z0-9-]{0,39}$/;

export function isChannelIcon(value: unknown): value is ChannelIcon {
  return (
    isDynamicRecord(value) &&
    isString(value.name) &&
    CHANNEL_ICON_NAME.test(value.name) &&
    typeof value.hue === "number" &&
    Number.isInteger(value.hue) &&
    value.hue >= 0 &&
    value.hue < 360
  );
}

function draftFields(draft: ChannelDraft): ChannelDraft {
  const { name, title, instructions, members, leadAgentId, isolated, browser, icon, people, talk, agentsAnswer } =
    draft;
  return {
    name,
    title,
    instructions,
    members,
    leadAgentId,
    ...(isolated === undefined ? {} : { isolated }),
    ...(browser === undefined ? {} : { browser }),
    ...(icon === undefined ? {} : { icon }),
    ...(people === undefined ? {} : { people: people.map(personFields) }),
    ...(talk === undefined ? {} : { talk }),
    ...(agentsAnswer === undefined ? {} : { agentsAnswer }),
  };
}

function personFields(person: ChannelPerson): ChannelPerson {
  return person.since === undefined
    ? { memberId: person.memberId }
    : { memberId: person.memberId, since: person.since };
}

function isChannelMember(value: unknown): value is ChannelMember {
  return isDynamicRecord(value) && isIdentifier(value.agentId);
}

function identifiers(value: unknown): value is string[] {
  return (
    Array.isArray(value) &&
    value.length <= INPUT_LIMITS.agents &&
    value.every(isIdentifier) &&
    new Set(value).size === value.length
  );
}

function mentionIds(value: unknown): value is string[] {
  return (
    Array.isArray(value) &&
    value.length <= CHANNEL_MENTION_LIMIT &&
    value.every(isIdentifier) &&
    new Set(value).size === value.length
  );
}

function sequence(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

export function isChannel(value: unknown): value is Channel {
  return (
    isDynamicRecord(value) &&
    isChannelDraft(value, INPUT_LIMITS.storedChannelInstructions) &&
    isIdentifier(value.id) &&
    typeof value.archived === "boolean" &&
    sequence(value.revision) &&
    isBoundedString(value.createdAt, 80) &&
    (value.imageUrl === undefined || value.imageUrl === null || isBoundedString(value.imageUrl, 2048)) &&
    (value.folders === undefined || isChannelFolderPaths(value.folders)) &&
    (value.people === undefined || isStoredChannelPeople(value.people)) &&
    (value.projectId === undefined || isIdentifier(value.projectId))
  );
}

export function isChannelTask(value: unknown): value is ChannelTask {
  return (
    isDynamicRecord(value) &&
    isIdentifier(value.id) &&
    isIdentifier(value.channelId) &&
    isIdentifier(value.rootTaskId) &&
    (value.parentTaskId === null || isIdentifier(value.parentTaskId)) &&
    (value.ownerAgentId === null || isIdentifier(value.ownerAgentId)) &&
    isIdentifier(value.requestMessageId) &&
    identifiers(value.attachmentDraftIds) &&
    isBoundedString(value.instruction, INPUT_LIMITS.messageText) &&
    isBoundedString(value.expectedResult, INPUT_LIMITS.messageText) &&
    identifiers(value.sourceMessageIds) &&
    identifiers(value.dependencies) &&
    Array.isArray(value.resources) &&
    value.resources.length <= 64 &&
    value.resources.every((resource) => isBoundedString(resource, INPUT_LIMITS.path)) &&
    isOneOf(["queued", "running", "waiting", "paused", "completed", "failed", "cancelled"] as const, value.state) &&
    sequence(value.revision) &&
    sequence(value.assignmentCount) &&
    (value.error === null || isBoundedString(value.error, INPUT_LIMITS.messageText)) &&
    (value.seenDependencies === undefined || identifiers(value.seenDependencies))
  );
}

function finishedChannelTask(task: ChannelTask): boolean {
  return task.state === "completed" || task.state === "cancelled";
}

function linksMessages(messages: readonly ChannelMessage[]): (task: ChannelTask) => boolean {
  const taskIds = new Set(messages.map((item) => item.taskId));
  const messageIds = new Set(messages.map((item) => item.id));
  return (task) => taskIds.has(task.id) || messageIds.has(task.requestMessageId);
}

export function channelPageTasks(tasks: readonly ChannelTask[], messages: readonly ChannelMessage[]): ChannelTask[] {
  const openRuns = new Set(tasks.flatMap((task) => (finishedChannelTask(task) ? [] : [task.rootTaskId])));
  const linked = linksMessages(messages);
  return tasks.filter((task) => openRuns.has(task.rootTaskId) || linked(task));
}

export function mergeChannelTasks(
  newer: readonly ChannelTask[],
  older: readonly ChannelTask[],
  messages: readonly ChannelMessage[],
): ChannelTask[] {
  const newerIds = new Set(newer.map((task) => task.id));
  const linked = linksMessages(messages);
  const kept = older.filter((task) => !newerIds.has(task.id) && finishedChannelTask(task) && linked(task));
  return kept.length ? [...kept, ...newer] : [...newer];
}

export function closedChannelTaskSequences(
  newer: readonly ChannelTask[],
  older: readonly ChannelTask[],
  messages: readonly ChannelMessage[],
): number[] {
  const newerIds = new Set(newer.map((task) => task.id));
  const closed = older.filter((task) => !newerIds.has(task.id) && !finishedChannelTask(task));
  if (!closed.length) return [];
  const sequences = messages.filter((item) => closed.some(linksMessages([item]))).map((item) => item.sequence);
  return [...new Set(sequences)].sort((left, right) => right - left);
}

export function isChannelMessage(value: unknown): value is ChannelMessage {
  return (
    isDynamicRecord(value) &&
    isIdentifier(value.id) &&
    isIdentifier(value.channelId) &&
    sequence(value.sequence) &&
    isDynamicRecord(value.author) &&
    isOneOf(["member", "agent", "coordinator"] as const, value.author.kind) &&
    isIdentifier(value.author.id) &&
    isBoundedString(value.author.name, INPUT_LIMITS.accountName) &&
    (value.taskId === null || isIdentifier(value.taskId)) &&
    typeof value.superseded === "boolean" &&
    isConversationMessage(value.message)
  );
}

export function decodeChannel(value: unknown): Channel {
  const channel = normalizeSavedChannel(value);
  if (!isChannel(channel)) throw new Error("Invalid channel response.");
  return channel;
}

export function decodeChannelPage(value: unknown): ChannelPage {
  const channel = isDynamicRecord(value) ? normalizeSavedChannel(value.channel) : undefined;
  if (
    !isDynamicRecord(value) ||
    !isChannel(channel) ||
    !Array.isArray(value.messages) ||
    !value.messages.every(isChannelMessage) ||
    !Array.isArray(value.tasks) ||
    !value.tasks.every(isChannelTask) ||
    !(value.olderCursor === null || sequence(value.olderCursor)) ||
    !sequence(value.throughSequence) ||
    !(
      value.waits === undefined ||
      (Array.isArray(value.waits) && value.waits.length <= value.tasks.length && value.waits.every(isChannelTaskWait))
    )
  ) {
    throw new Error("Invalid channel conversation response.");
  }
  return {
    channel,
    messages: value.messages,
    tasks: value.tasks,
    olderCursor: value.olderCursor,
    throughSequence: value.throughSequence,
    ...optionalHistoryExtent(value),
    ...(value.waits === undefined ? {} : { waits: value.waits }),
    ...(Array.isArray(value.agentStates) ? { agentStates: value.agentStates.filter(isChannelAgentState) } : {}),
  };
}

function isChannelAgentState(value: unknown): value is ChannelAgentState {
  return (
    isDynamicRecord(value) &&
    isIdentifier(value.taskId) &&
    isIdentifier(value.agentId) &&
    isBoundedString(value.name, INPUT_LIMITS.accountName) &&
    isOneOf(CHANNEL_AGENT_STATES, value.state) &&
    (value.reason === undefined || value.reason === null || isString(value.reason)) &&
    (value.retry === undefined || typeof value.retry === "boolean")
  );
}

function isChannelTaskWait(value: unknown): value is ChannelTaskWait {
  if (!isDynamicRecord(value) || !isIdentifier(value.taskId) || !isIdentifier(value.agentId)) return false;
  if (value.reason === "channel-full") return true;
  return (
    value.reason === "agent-busy" &&
    isIdentifier(value.channelId) &&
    isBoundedString(value.channelName, INPUT_LIMITS.agentName)
  );
}

export function decodeChannelSummaries(value: unknown): ChannelSummary[] {
  if (!Array.isArray(value)) throw new Error("Invalid channel list response.");
  const summaries: unknown[] = value.map(normalizeSavedChannel);
  if (!summaries.every(isChannelSummary)) throw new Error("Invalid channel list response.");
  return summaries;
}

function isChannelSummary(value: unknown): value is ChannelSummary {
  return (
    isDynamicRecord(value) &&
    isChannel(value) &&
    sequence(value.unreadCount) &&
    sequence(value.activeTasks) &&
    (value.openTasks === undefined || sequence(value.openTasks)) &&
    (value.lastMessage === null || isChannelPreview(value.lastMessage)) &&
    (value.threads === undefined ||
      (Array.isArray(value.threads) &&
        value.threads.length <= INPUT_LIMITS.agents &&
        value.threads.every(isChannelThread)))
  );
}

function isChannelThread(value: unknown): value is ChannelThread {
  return isDynamicRecord(value) && isIdentifier(value.agentId) && isIdentifier(value.threadId);
}

function isChannelPreview(value: unknown): value is ChannelPreview {
  return (
    isDynamicRecord(value) &&
    isBoundedString(value.authorName, INPUT_LIMITS.accountName) &&
    (value.author === undefined ||
      (isDynamicRecord(value.author) &&
        (value.author.kind === "member" || value.author.kind === "agent" || value.author.kind === "coordinator") &&
        isIdentifier(value.author.id))) &&
    (value.status === undefined ||
      value.status === "streaming" ||
      value.status === "completed" ||
      value.status === "failed" ||
      value.status === "interrupted") &&
    isBoundedString(value.text, CHANNEL_PREVIEW_LIMIT) &&
    isBoundedString(value.at, 80)
  );
}

export function parseChannelRead(value: unknown): ChannelReadInput {
  if (
    !isDynamicRecord(value) ||
    !isIdentifier(value.channelId) ||
    !(value.beforeSequence === undefined || sequence(value.beforeSequence))
  ) {
    throw new Error("Provide a valid channel and message cursor.");
  }
  return { channelId: value.channelId, beforeSequence: value.beforeSequence };
}

export function parseChannelCommand(value: unknown): ChannelCommand {
  if (!isDynamicRecord(value) || !isIdentifier(value.operationId) || !isIdentifier(value.channelId))
    throw new Error("Provide a valid channel command.");
  const common = { operationId: value.operationId, channelId: value.channelId };
  const draft = normalizeChannelDraft(value.draft);
  if (value.type === "save" && isChannelDraft(draft, INPUT_LIMITS.storedChannelInstructions))
    return {
      ...common,
      type: value.type,
      draft: draftFields(draft),
      ...(value.update === true ? { update: true } : {}),
    };
  if (value.type === "archive" || value.type === "restore") return { ...common, type: value.type };
  if (value.type === "read" && sequence(value.throughSequence))
    return { ...common, type: value.type, throughSequence: value.throughSequence };
  if (
    (value.type === "stop" || value.type === "resume" || value.type === "reassign" || value.type === "cancel") &&
    isIdentifier(value.taskId) &&
    (value.recipientAgentId === null || isIdentifier(value.recipientAgentId))
  ) {
    return { ...common, type: value.type, taskId: value.taskId, recipientAgentId: value.recipientAgentId };
  }
  if (
    value.type === "send" &&
    isBoundedString(value.text, INPUT_LIMITS.messageText) &&
    (value.recipientAgentId === null || isIdentifier(value.recipientAgentId)) &&
    (value.replyToMessageId === null || isIdentifier(value.replyToMessageId)) &&
    identifiers(value.attachmentDraftIds) &&
    (value.mentionMemberIds === undefined || mentionIds(value.mentionMemberIds)) &&
    (value.askAgents === undefined || typeof value.askAgents === "boolean") &&
    (value.text.trim().length > 0 || value.attachmentDraftIds.length > 0)
  ) {
    return {
      ...common,
      type: value.type,
      text: value.text,
      recipientAgentId: value.recipientAgentId,
      replyToMessageId: value.replyToMessageId,
      attachmentDraftIds: value.attachmentDraftIds,
      ...(value.mentionMemberIds === undefined ? {} : { mentionMemberIds: value.mentionMemberIds }),
      ...(value.askAgents === true ? { askAgents: true } : {}),
    };
  }
  if (
    value.type === "request" &&
    isBoundedString(value.text, INPUT_LIMITS.messageText) &&
    value.text.trim().length > 0 &&
    (value.recipientAgentId === null || isIdentifier(value.recipientAgentId)) &&
    isIdentifier(value.requestMessageId) &&
    isDynamicRecord(value.origin) &&
    value.origin.kind === "routine" &&
    isIdentifier(value.origin.routineId) &&
    isBoundedString(value.origin.routineName, INPUT_LIMITS.routineName) &&
    isIdentifier(value.origin.runId)
  ) {
    return {
      ...common,
      type: value.type,
      text: value.text,
      recipientAgentId: value.recipientAgentId,
      requestMessageId: value.requestMessageId,
      origin: {
        kind: "routine",
        routineId: value.origin.routineId,
        routineName: value.origin.routineName,
        runId: value.origin.runId,
      },
    };
  }
  throw new Error("Provide a valid channel command.");
}

export interface SetChannelPeopleInput {
  channelId: string;
  revision: number;
  people: ChannelPerson[];
  talk?: ChannelTalk;
}

export interface ChannelTypingInput {
  channelId: string;
  typing: boolean;
}

export const CHANNEL_INVITE_LIMIT = 50;

export type ChannelInvitesInput =
  | { channelId: string; action: "list" }
  | { channelId: string; action: "invite"; email: string; showEarlier: boolean }
  | { channelId: string; action: "cancel"; inviteId: string };

export interface ChannelInvite {
  inviteId: string;
  email: string;
  expiresAt: string;
  expired: boolean;
  showEarlier: boolean;
  inviteUrl?: string;
}

export interface ChannelInvites {
  invites: ChannelInvite[];
}

export type ChannelGuestsInput =
  | { channelId: string; action: "list" }
  | { channelId: string; action: "invite"; email: string; showEarlier: boolean }
  | { channelId: string; action: "cancel"; inviteId: string }
  | { channelId: string; action: "set-agents"; mayAskAgents: boolean }
  | { channelId: string; action: "remove" | "make-member"; memberId: string };

export interface ChatGuest {
  memberId: string;
  name: string;
  avatarUrl?: string | null;
  email?: string;
}

export interface ChannelGuests extends ChannelInvites {
  guests: ChatGuest[];
  mayAskAgents: boolean;
  canManage: boolean;
  canSetAgents: boolean;
  addedMemberId?: string;
  memberInviteUrl?: string;
}

export interface ServerGuest {
  memberId: string;
  name: string;
  email: string;
  avatarUrl?: string | null;
  channelId: string;
  chatName: string | null;
  memberInvited: boolean;
}

export interface ServerGuests {
  guests: ServerGuest[];
}

export interface ChatGuestView {
  channelId: string;
  memberId: string;
  chatName: string;
  hostName: string;
  mayAskAgents: boolean;
  agents: { id: string; name: string }[];
  looks?: GuestAgentLook[];
}

export type GuestAgentLook = AgentLook & { id: string };

export interface TeamPerson {
  memberId: string;
  name: string;
  avatarUrl?: string | null;
}

export interface TeamPeople {
  people: TeamPerson[];
}

export function parseSetChannelPeople(value: unknown): SetChannelPeopleInput {
  if (
    !isDynamicRecord(value) ||
    !isIdentifier(value.channelId) ||
    !sequence(value.revision) ||
    !isChannelPeople(value.people) ||
    !(value.talk === undefined || isOneOf(CHANNEL_TALK_MODES, value.talk))
  )
    throw new Error("Provide a valid chat and people list.");
  return {
    channelId: value.channelId,
    revision: value.revision,
    people: value.people.map(personFields),
    ...(value.talk === undefined ? {} : { talk: value.talk }),
  };
}

export function parseChannelTyping(value: unknown): ChannelTypingInput {
  if (!isDynamicRecord(value) || !isIdentifier(value.channelId) || typeof value.typing !== "boolean")
    throw new Error("Provide a valid chat and typing state.");
  return { channelId: value.channelId, typing: value.typing };
}

export function parseChannelInvites(value: unknown): ChannelInvitesInput {
  const invalid = () => new Error("Provide a valid chat invitation.");
  if (!isDynamicRecord(value) || !isIdentifier(value.channelId)) throw invalid();
  const { channelId } = value;
  if (value.action === "list") return { channelId, action: value.action };
  if (value.action === "cancel" && isIdentifier(value.inviteId))
    return { channelId, action: value.action, inviteId: value.inviteId };
  if (value.action !== "invite" || !isBoundedString(value.email, INPUT_LIMITS.email)) throw invalid();
  return { channelId, action: value.action, email: value.email, showEarlier: value.showEarlier === true };
}

function isChannelInvite(value: unknown): value is ChannelInvite {
  return (
    isDynamicRecord(value) &&
    isIdentifier(value.inviteId) &&
    isBoundedString(value.email, INPUT_LIMITS.email) &&
    isBoundedString(value.expiresAt, 64) &&
    typeof value.expired === "boolean" &&
    typeof value.showEarlier === "boolean" &&
    (value.inviteUrl === undefined || isBoundedString(value.inviteUrl, 4096))
  );
}

export function decodeChannelInvites(value: unknown): ChannelInvites {
  if (!isDynamicRecord(value) || !Array.isArray(value.invites) || !value.invites.every(isChannelInvite))
    throw new Error("Invalid chat invitations.");
  return { invites: value.invites };
}

function isTeamPerson(value: unknown): value is TeamPerson {
  return (
    isDynamicRecord(value) &&
    isIdentifier(value.memberId) &&
    isBoundedString(value.name, INPUT_LIMITS.accountName) &&
    (value.avatarUrl === undefined || value.avatarUrl === null || isBoundedString(value.avatarUrl, 2048))
  );
}

export function decodeTeamPeople(value: unknown): TeamPeople {
  if (!isDynamicRecord(value) || !Array.isArray(value.people) || !value.people.every(isTeamPerson))
    throw new Error("Invalid people response.");
  return { people: value.people };
}

export function parseChannelGuests(value: unknown): ChannelGuestsInput {
  const invalid = () => new Error("Provide a valid chat guest request.");
  if (!isDynamicRecord(value) || !isIdentifier(value.channelId)) throw invalid();
  const { channelId, action } = value;
  if (action === "list" || action === "invite" || action === "cancel") return parseChannelInvites(value);
  if (action === "set-agents" && typeof value.mayAskAgents === "boolean")
    return { channelId, action, mayAskAgents: value.mayAskAgents };
  if ((action === "remove" || action === "make-member") && isIdentifier(value.memberId))
    return { channelId, action, memberId: value.memberId };
  throw invalid();
}

function isChatGuest(value: unknown): value is ChatGuest {
  return (
    isTeamPerson(value) &&
    (!isDynamicRecord(value) || value.email === undefined || isBoundedString(value.email, INPUT_LIMITS.email))
  );
}

export function decodeChannelGuests(value: unknown): ChannelGuests {
  const { invites } = decodeChannelInvites(value);
  if (
    !isDynamicRecord(value) ||
    !Array.isArray(value.guests) ||
    !value.guests.every(isChatGuest) ||
    typeof value.mayAskAgents !== "boolean" ||
    typeof value.canManage !== "boolean" ||
    typeof value.canSetAgents !== "boolean" ||
    !(value.addedMemberId === undefined || isIdentifier(value.addedMemberId)) ||
    !(value.memberInviteUrl === undefined || isBoundedString(value.memberInviteUrl, 4096))
  )
    throw new Error("Invalid chat guests.");
  return {
    invites,
    guests: value.guests,
    mayAskAgents: value.mayAskAgents,
    canManage: value.canManage,
    canSetAgents: value.canSetAgents,
    ...(value.addedMemberId === undefined ? {} : { addedMemberId: value.addedMemberId }),
    ...(value.memberInviteUrl === undefined ? {} : { memberInviteUrl: value.memberInviteUrl }),
  };
}

function isServerGuest(value: unknown): value is ServerGuest {
  return (
    isTeamPerson(value) &&
    isDynamicRecord(value) &&
    isBoundedString(value.email, INPUT_LIMITS.email) &&
    isIdentifier(value.channelId) &&
    (value.chatName === null || isBoundedString(value.chatName, 200)) &&
    typeof value.memberInvited === "boolean"
  );
}

export function decodeServerGuests(value: unknown): ServerGuests {
  if (!isDynamicRecord(value) || !Array.isArray(value.guests) || !value.guests.every(isServerGuest))
    throw new Error("Invalid server guests.");
  return { guests: value.guests };
}

function isGuestAgent(value: unknown): value is { id: string; name: string } {
  return isDynamicRecord(value) && isIdentifier(value.id) && isBoundedString(value.name, 200);
}

function guestAgentLook(value: unknown): GuestAgentLook[] {
  const look = decodeAgentLook(value);
  return look && isDynamicRecord(value) && isIdentifier(value.id) ? [{ id: value.id, ...look }] : [];
}

export function decodeChatGuestView(value: unknown): ChatGuestView {
  if (
    !isDynamicRecord(value) ||
    !isIdentifier(value.channelId) ||
    !isIdentifier(value.memberId) ||
    !isBoundedString(value.chatName, 200) ||
    !isBoundedString(value.hostName, INPUT_LIMITS.accountName) ||
    typeof value.mayAskAgents !== "boolean" ||
    !Array.isArray(value.agents) ||
    !value.agents.every(isGuestAgent)
  )
    throw new Error("Invalid guest chat.");
  return {
    channelId: value.channelId,
    memberId: value.memberId,
    chatName: value.chatName,
    hostName: value.hostName,
    mayAskAgents: value.mayAskAgents,
    agents: value.agents,
    ...(Array.isArray(value.looks) ? { looks: value.looks.flatMap(guestAgentLook) } : {}),
  };
}
