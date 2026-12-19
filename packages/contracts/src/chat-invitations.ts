import { INPUT_LIMITS } from "./input-limits";
import { isBoundedString, isIdentifier } from "./ipc-bounded-values";
import type { ChatGuest } from "./ipc-chat-channels";
import { decodeRecord } from "./ipc-decoding";
import { isBoolean, isDynamicRecord, isNumber, isOneOf, isString } from "./runtime-values";

export const CHAT_INVITATIONS_CONFIG_VERSION = 1;
export const PEOPLE_DIRECTORY_LIMIT = 1_000;
export const CHAT_INVITATION_SEEN_LIMIT = 50;
export const CHAT_INVITATION_LIST_LIMIT = 200;
export const CHAT_INVITATION_BLOCK_LIMIT = 1_000;
export const CHAT_KEY_LIMIT = 128;
export const CHAT_NAME_LIMIT = 120;
const CHANNEL_INVITE_ITEMS_LIMIT = 50;

export const DIRECTORY_SCOPES = ["all", "known", "none"] as const;
export const PERSON_ACCESS_STATES = ["allowed", "waiting", "refused"] as const;
export const CHAT_INVITATION_STATES = ["sent", "delivered", "seen", "joined", "declined", "expired"] as const;
export const CHAT_INVITATION_DELIVERIES = ["app", "email", "link"] as const;

export type DirectoryScope = (typeof DIRECTORY_SCOPES)[number];
export type PersonAccess = (typeof PERSON_ACCESS_STATES)[number];
export type ChatInvitationState = (typeof CHAT_INVITATION_STATES)[number];
export type ChatInvitationDelivery = (typeof CHAT_INVITATION_DELIVERIES)[number];
/** `server`: an invitation to the whole server. No `kind`: an invitation to one chat. */
export const SERVER_INVITATION_ROLES = ["member", "admin"] as const;
export type ServerInvitationRole = (typeof SERVER_INVITATION_ROLES)[number];

export interface DirectoryPerson {
  userId: string;
  email: string;
  name: string | null;
  avatarUrl: string | null;
  known: boolean;
  unconfirmed: boolean;
  /** Only the owner of the service gets this field. Absent: the person is allowed. */
  access?: PersonAccess;
}

export interface PeopleDirectory {
  scope: DirectoryScope;
  truncated: boolean;
  people: DirectoryPerson[];
  /** True only for the owner of the service: the owner may allow and refuse people. */
  manage?: true;
}

export interface PersonAccessEntry {
  userId: string;
  email: string;
  name: string | null;
  avatarUrl: string | null;
  access: PersonAccess;
  unconfirmed: boolean;
  /** Sign-up time in milliseconds. */
  createdAt: number;
}

export interface PeopleAccess {
  /** False when the service is too old: it has no list of access. */
  supported: boolean;
  people: PersonAccessEntry[];
  truncated: boolean;
  /** True: a new account is allowed at once. Absent: the service is too old for this switch. */
  allowNew?: boolean;
}

export interface AllowNewPeopleInput {
  allowNew: boolean;
}

export interface PersonAccessInput {
  userId: string;
  access: PersonAccess;
}

export interface SentChatInvitation {
  /** Only for an invitation to a whole server. */
  kind?: "server";
  role?: ServerInvitationRole;
  inviteId: string;
  email: string;
  userId: string | null;
  name: string | null;
  state: ChatInvitationState;
  stateAt: number;
  createdAt: number;
  expiresAt: number;
  delivery: ChatInvitationDelivery;
}

export interface IncomingChatInvitationSender {
  userId: string;
  name: string | null;
  avatarUrl: string | null;
}

export interface IncomingChatInvitation {
  /** Only for an invitation to a whole server: `chatName` is then the name of the server. */
  kind?: "server";
  /** The role that the owner chose. Only with `kind: "server"`. */
  role?: ServerInvitationRole;
  inviteId: string;
  hostId: string;
  chatName: string;
  from: IncomingChatInvitationSender;
  createdAt: number;
  expiresAt: number;
}

export interface ChatInvitationsConfig {
  version: number;
  email: boolean;
  /** False or absent: the service is older and cannot invite a person to a whole server. */
  serverInvitations: boolean;
}

export type ServerInvitationInput =
  | { serverId: string; action: "list" }
  | { serverId: string; action: "invite"; role: ServerInvitationRole; userId: string }
  | { serverId: string; action: "invite"; role: ServerInvitationRole; email: string };

export interface ServerInvitations {
  /** False when the service or the server is too old: show the link and the QR code only. */
  supported: boolean;
  invitations: SentChatInvitation[];
  /** The invitation that this call made. */
  sent?: SentChatInvitation;
  /** The link of the invitation that this call made, for the owner who wants to send it by hand. */
  inviteUrl?: string;
}

export const EMPTY_SERVER_INVITATIONS: ServerInvitations = { supported: false, invitations: [] };

export interface ChatInvitationList {
  supported: boolean;
  invitations: IncomingChatInvitation[];
}

export interface ChatInvitationSeenInput {
  inviteIds: string[];
}

export interface ChatInvitationAcceptInput {
  inviteId: string;
}

export interface ChatInvitationAccepted {
  serverId: string;
}

export interface ChatInvitationDeclineInput {
  inviteId: string;
  block: boolean;
}

export interface ChatInvitationBlock {
  userId: string;
  name: string | null;
}

export interface ChatInvitationBlocks {
  people: ChatInvitationBlock[];
}

export interface ChatInvitationUnblockInput {
  userId: string;
}

export type ChannelInvitationsInput =
  | { channelId: string; action: "list" }
  | { channelId: string; action: "invite"; userId: string; showEarlier: boolean }
  | { channelId: string; action: "invite"; email: string; showEarlier: boolean }
  | { channelId: string; action: "cancel"; inviteId: string };

export interface ChannelInvitation {
  inviteId: string;
  email: string;
  expiresAt: string;
  expired: boolean;
  showEarlier: boolean;
  state: ChatInvitationState;
  stateAt: number;
  delivery: ChatInvitationDelivery;
  userId?: string;
  name?: string;
  inviteUrl?: string;
}

export interface ChannelInvitations {
  invites: ChannelInvitation[];
  guests: ChatGuest[];
  mayAskAgents: boolean;
  canManage: boolean;
  canSetAgents: boolean;
  sentInviteId?: string;
  addedMemberId?: string;
  memberInviteUrl?: string;
}

export const EMPTY_PEOPLE_DIRECTORY: PeopleDirectory = { scope: "none", truncated: false, people: [] };

export const EMPTY_PEOPLE_ACCESS: PeopleAccess = { supported: false, people: [], truncated: false };

export function emptyChatInvitationList(): ChatInvitationList {
  return { supported: false, invitations: [] };
}

function nullableText(value: unknown, limit: number): string | null {
  return isBoundedString(value, limit) ? value : null;
}

function finiteTime(value: unknown): value is number {
  return isNumber(value) && Number.isFinite(value) && value >= 0;
}

function decodeItems<T>(value: unknown, limit: number, decode: (item: unknown) => T | null): T[] {
  if (!Array.isArray(value)) return [];
  const items: T[] = [];
  for (const item of value.slice(0, limit)) {
    const decoded = decode(item);
    if (decoded !== null) items.push(decoded);
  }
  return items;
}

function decodeDirectoryPerson(value: unknown): DirectoryPerson | null {
  if (!isDynamicRecord(value) || !isIdentifier(value.userId) || !isBoundedString(value.email, INPUT_LIMITS.email))
    return null;
  return {
    userId: value.userId,
    email: value.email,
    name: nullableText(value.name, INPUT_LIMITS.accountName),
    avatarUrl: nullableText(value.avatarUrl, INPUT_LIMITS.avatarUrl),
    known: value.known === true,
    unconfirmed: value.unconfirmed === true,
    ...(value.access === "waiting" || value.access === "refused" ? { access: value.access } : {}),
  };
}

function decodePersonAccessEntry(value: unknown): PersonAccessEntry | null {
  if (
    !isDynamicRecord(value) ||
    !isIdentifier(value.userId) ||
    !isBoundedString(value.email, INPUT_LIMITS.email) ||
    !isOneOf(PERSON_ACCESS_STATES, value.access)
  )
    return null;
  return {
    userId: value.userId,
    email: value.email,
    name: nullableText(value.name, INPUT_LIMITS.accountName),
    avatarUrl: nullableText(value.avatarUrl, INPUT_LIMITS.avatarUrl),
    access: value.access,
    unconfirmed: value.unconfirmed === true,
    createdAt: finiteTime(value.createdAt) ? value.createdAt : 0,
  };
}

export function decodePeopleAccess(value: unknown): PeopleAccess {
  const record = decodeRecord(value, "people access");
  return {
    supported: record.supported !== false,
    truncated: record.truncated === true,
    people: decodeItems(record.people, PEOPLE_DIRECTORY_LIMIT, decodePersonAccessEntry),
    ...(isBoolean(record.allowNew) ? { allowNew: record.allowNew } : {}),
  };
}

export function parseAllowNewPeople(value: unknown): AllowNewPeopleInput {
  const record = decodeRecord(value, "allow new people");
  if (!isBoolean(record.allowNew)) throw new Error("Invalid choice for new people.");
  return { allowNew: record.allowNew };
}

export function parsePersonAccess(value: unknown): PersonAccessInput {
  const record = decodeRecord(value, "person access");
  if (!isIdentifier(record.userId) || !isOneOf(PERSON_ACCESS_STATES, record.access))
    throw new Error("Invalid person access.");
  return { userId: record.userId, access: record.access };
}
export function decodePeopleDirectory(value: unknown): PeopleDirectory {
  const record = decodeRecord(value, "people directory");
  return {
    scope: isOneOf(DIRECTORY_SCOPES, record.scope) ? record.scope : "known",
    truncated: record.truncated === true,
    people: decodeItems(record.people, PEOPLE_DIRECTORY_LIMIT, decodeDirectoryPerson),
    ...(record.manage === true ? { manage: true as const } : {}),
  };
}

export function decodeChatInvitationsConfig(value: unknown): ChatInvitationsConfig {
  const record = decodeRecord(value, "chat invitations settings");
  if (!isNumber(record.version) || !Number.isSafeInteger(record.version) || record.version < 1)
    throw new Error("Invalid chat invitations settings.");
  return {
    version: record.version,
    email: record.email === true,
    serverInvitations: record.serverInvitations === true,
  };
}

function decodeSentChatInvitation(value: unknown): SentChatInvitation | null {
  if (
    !isDynamicRecord(value) ||
    !isIdentifier(value.inviteId) ||
    !isBoundedString(value.email, INPUT_LIMITS.email) ||
    !isOneOf(CHAT_INVITATION_STATES, value.state) ||
    !isOneOf(CHAT_INVITATION_DELIVERIES, value.delivery) ||
    !finiteTime(value.stateAt) ||
    !finiteTime(value.createdAt) ||
    !finiteTime(value.expiresAt)
  )
    return null;
  return {
    ...(value.kind === "server" ? { kind: "server" as const } : {}),
    ...(isOneOf(SERVER_INVITATION_ROLES, value.role) ? { role: value.role } : {}),
    inviteId: value.inviteId,
    email: value.email,
    userId: isIdentifier(value.userId) ? value.userId : null,
    name: nullableText(value.name, INPUT_LIMITS.accountName),
    state: value.state,
    stateAt: value.stateAt,
    createdAt: value.createdAt,
    expiresAt: value.expiresAt,
    delivery: value.delivery,
  };
}

export function decodeSentChatInvitations(value: unknown): SentChatInvitation[] {
  return decodeItems(
    decodeRecord(value, "sent chat invitations").invitations,
    CHANNEL_INVITE_ITEMS_LIMIT,
    decodeSentChatInvitation,
  );
}

function decodeIncomingChatInvitation(value: unknown): IncomingChatInvitation | null {
  if (
    !isDynamicRecord(value) ||
    !isIdentifier(value.inviteId) ||
    !isIdentifier(value.hostId) ||
    !isBoundedString(value.chatName, CHAT_NAME_LIMIT) ||
    !isDynamicRecord(value.from) ||
    !isIdentifier(value.from.userId) ||
    !finiteTime(value.createdAt) ||
    !finiteTime(value.expiresAt)
  )
    return null;
  return {
    ...(value.kind === "server" ? { kind: "server" as const } : {}),
    ...(value.kind === "server" && isOneOf(SERVER_INVITATION_ROLES, value.role) ? { role: value.role } : {}),
    inviteId: value.inviteId,
    hostId: value.hostId,
    chatName: value.chatName,
    from: {
      userId: value.from.userId,
      name: nullableText(value.from.name, INPUT_LIMITS.accountName),
      avatarUrl: nullableText(value.from.avatarUrl, INPUT_LIMITS.avatarUrl),
    },
    createdAt: value.createdAt,
    expiresAt: value.expiresAt,
  };
}

export function decodeIncomingChatInvitations(value: unknown): IncomingChatInvitation[] {
  return decodeItems(
    decodeRecord(value, "incoming chat invitations").invitations,
    CHAT_INVITATION_LIST_LIMIT,
    decodeIncomingChatInvitation,
  );
}

export function decodeChatInvitationList(value: unknown): ChatInvitationList {
  const record = decodeRecord(value, "chat invitation list");
  return { supported: record.supported === true, invitations: decodeIncomingChatInvitations(record) };
}

export function decodeChatInvitationAccepted(value: unknown): ChatInvitationAccepted {
  const record = decodeRecord(value, "accepted chat invitation");
  if (!isIdentifier(record.serverId)) throw new Error("Invalid accepted chat invitation.");
  return { serverId: record.serverId };
}

function decodeChatInvitationBlock(value: unknown): ChatInvitationBlock | null {
  if (!isDynamicRecord(value) || !isIdentifier(value.userId)) return null;
  return { userId: value.userId, name: nullableText(value.name, INPUT_LIMITS.accountName) };
}

export function decodeChatInvitationBlocks(value: unknown): ChatInvitationBlocks {
  return {
    people: decodeItems(
      decodeRecord(value, "blocked people").people,
      CHAT_INVITATION_BLOCK_LIMIT,
      decodeChatInvitationBlock,
    ),
  };
}

function decodeChannelInvitation(value: unknown): ChannelInvitation | null {
  if (
    !isDynamicRecord(value) ||
    !isIdentifier(value.inviteId) ||
    !isBoundedString(value.email, INPUT_LIMITS.email) ||
    !isBoundedString(value.expiresAt, 64) ||
    !isBoolean(value.expired) ||
    !isBoolean(value.showEarlier) ||
    !isOneOf(CHAT_INVITATION_STATES, value.state) ||
    !isOneOf(CHAT_INVITATION_DELIVERIES, value.delivery) ||
    !finiteTime(value.stateAt)
  )
    return null;
  return {
    inviteId: value.inviteId,
    email: value.email,
    expiresAt: value.expiresAt,
    expired: value.expired,
    showEarlier: value.showEarlier,
    state: value.state,
    stateAt: value.stateAt,
    delivery: value.delivery,
    ...(isIdentifier(value.userId) ? { userId: value.userId } : {}),
    ...(isBoundedString(value.name, INPUT_LIMITS.accountName) ? { name: value.name } : {}),
    ...(isBoundedString(value.inviteUrl, INPUT_LIMITS.inviteUrl) ? { inviteUrl: value.inviteUrl } : {}),
  };
}

function decodeChatGuest(value: unknown): ChatGuest | null {
  if (
    !isDynamicRecord(value) ||
    !isIdentifier(value.memberId) ||
    !isBoundedString(value.name, INPUT_LIMITS.accountName)
  )
    return null;
  return {
    memberId: value.memberId,
    name: value.name,
    ...(value.avatarUrl === null || isBoundedString(value.avatarUrl, INPUT_LIMITS.avatarUrl)
      ? { avatarUrl: value.avatarUrl }
      : {}),
    ...(isBoundedString(value.email, INPUT_LIMITS.email) ? { email: value.email } : {}),
  };
}

export function decodeChannelInvitations(value: unknown): ChannelInvitations {
  const record = decodeRecord(value, "chat invitations");
  if (!isBoolean(record.mayAskAgents) || !isBoolean(record.canManage) || !isBoolean(record.canSetAgents))
    throw new Error("Invalid chat invitations.");
  return {
    invites: decodeItems(record.invites, CHANNEL_INVITE_ITEMS_LIMIT, decodeChannelInvitation),
    guests: decodeItems(record.guests, PEOPLE_DIRECTORY_LIMIT, decodeChatGuest),
    mayAskAgents: record.mayAskAgents,
    canManage: record.canManage,
    canSetAgents: record.canSetAgents,
    ...(isIdentifier(record.sentInviteId) ? { sentInviteId: record.sentInviteId } : {}),
    ...(isIdentifier(record.addedMemberId) ? { addedMemberId: record.addedMemberId } : {}),
    ...(isBoundedString(record.memberInviteUrl, INPUT_LIMITS.inviteUrl)
      ? { memberInviteUrl: record.memberInviteUrl }
      : {}),
  };
}

export function parseChannelInvitations(value: unknown): ChannelInvitationsInput {
  const invalid = () => new Error("Provide a valid chat invitation request.");
  if (!isDynamicRecord(value) || !isIdentifier(value.channelId)) throw invalid();
  const { channelId, action } = value;
  if (action === "list") return { channelId, action };
  if (action === "cancel" && isIdentifier(value.inviteId)) return { channelId, action, inviteId: value.inviteId };
  if (action === "invite" && isBoolean(value.showEarlier)) {
    const hasUser = value.userId !== undefined;
    const hasEmail = value.email !== undefined;
    if (hasUser !== hasEmail) {
      if (hasUser && isIdentifier(value.userId))
        return { channelId, action, userId: value.userId, showEarlier: value.showEarlier };
      if (hasEmail && isBoundedString(value.email, INPUT_LIMITS.email) && value.email.trim())
        return { channelId, action, email: value.email, showEarlier: value.showEarlier };
    }
  }
  throw invalid();
}

export function decodeServerInvitations(value: unknown): ServerInvitations {
  const record = decodeRecord(value, "server invitations");
  const sent = decodeSentChatInvitation(record.sent);
  return {
    supported: record.supported === true,
    invitations: decodeSentChatInvitations(record),
    ...(sent ? { sent } : {}),
    ...(isBoundedString(record.inviteUrl, INPUT_LIMITS.inviteUrl) ? { inviteUrl: record.inviteUrl } : {}),
  };
}

export function parseServerInvitation(value: unknown): ServerInvitationInput {
  const invalid = () => new Error("Provide a valid server invitation request.");
  if (!isDynamicRecord(value) || !isIdentifier(value.serverId)) throw invalid();
  const { serverId, action } = value;
  if (action === "list") return { serverId, action };
  if (action === "invite" && isOneOf(SERVER_INVITATION_ROLES, value.role)) {
    const { role } = value;
    const hasUser = value.userId !== undefined;
    if (hasUser !== (value.email !== undefined)) {
      if (hasUser && isIdentifier(value.userId)) return { serverId, action, role, userId: value.userId };
      if (isBoundedString(value.email, INPUT_LIMITS.email) && value.email.trim()) {
        return { serverId, action, role, email: value.email };
      }
    }
  }
  throw invalid();
}

export function parseChatInvitationSeen(value: unknown): ChatInvitationSeenInput {
  const invalid = () => new Error("Provide valid invitations.");
  if (!isDynamicRecord(value) || !Array.isArray(value.inviteIds)) throw invalid();
  const { inviteIds } = value;
  if (inviteIds.length < 1 || inviteIds.length > CHAT_INVITATION_SEEN_LIMIT || !inviteIds.every(isIdentifier))
    throw invalid();
  return { inviteIds };
}

export function parseChatInvitationAccept(value: unknown): ChatInvitationAcceptInput {
  if (!isDynamicRecord(value) || !isIdentifier(value.inviteId)) throw new Error("Provide a valid invitation.");
  return { inviteId: value.inviteId };
}

export function parseChatInvitationDecline(value: unknown): ChatInvitationDeclineInput {
  if (!isDynamicRecord(value) || !isIdentifier(value.inviteId) || !isBoolean(value.block))
    throw new Error("Provide a valid invitation.");
  return { inviteId: value.inviteId, block: value.block };
}

export function parseChatInvitationUnblock(value: unknown): ChatInvitationUnblockInput {
  if (!isDynamicRecord(value) || !isIdentifier(value.userId)) throw new Error("Provide a valid person.");
  return { userId: value.userId };
}

export function isChatKey(value: unknown): value is string {
  return isString(value) && /^[A-Za-z0-9:_-]{1,128}$/.test(value);
}

export function isChatName(value: unknown): value is string {
  if (!isString(value) || value.length < 1 || value.length > CHAT_NAME_LIMIT) return false;
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code < 0x20 || code === 0x7f) return false;
  }
  return true;
}
