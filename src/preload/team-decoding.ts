import {
  type DirectConversationPage,
  type DirectConversationReadState,
  type DirectConversationSnapshot,
  type DirectMessage,
  type DirectThreadSummary,
  type HostStatus,
  type InvitePreview,
  type InviteSummary,
  isAvatarColor,
  isAvatarHue,
  isLockedScreenAccessState,
  isRemoteControlAccess,
  type LockedScreenAccessStatus,
  type LoginWindowAccessStatus,
  REMOTE_DESKTOP_ERROR_CODES,
  type RemoteControlPolicy,
  type RemoteDesktopConnectResult,
  type RemoteDesktopDisplay,
  type RemoteDesktopSession,
  type RemoteLockedAccess,
  type ScopedDirectMessageEvent,
  type ScopedDirectTypingEvent,
  type ScopedTeamPresenceSnapshot,
  SERVER_CONNECTION_PATHS,
  SERVER_LIST_PROBLEMS,
  SERVER_NOTIFICATION_LEVELS,
  type ServerAttention,
  type ServerAttentionChat,
  type ServerCompatibility,
  type ServerConnectionIssue,
  type ServerListProblem,
  type ServerSummary,
  type TeamInviteSummary,
  type TeamMemberSummary,
  type TeamPresenceMember,
  type TeamPresenceSnapshot,
  type TeamRole,
  type TeamSessionSummary,
} from "@codebot/contracts/ipc";
import {
  decodeList,
  decodeRecord,
  nullableNumber,
  nullableString,
  optionalHistoryExtent,
  requiredBoolean,
  requiredNumber,
  requiredString,
} from "@codebot/contracts/ipc-decoding";
import { type DynamicRecord, isBoolean, isNumber, isOneOf, isString } from "@codebot/contracts/runtime-values";
import { type ServerAppearance, serverAppearanceOrNull } from "@codebot/contracts/team-protocol/host-appearance-v1";

const HOST_PHASES = ["unconfigured", "idle", "starting", "online", "stopping", "error"] as const;
const TEAM_ROLES = ["owner", "admin", "member"] as const;
const INVITE_ROLES = ["admin", "member"] as const;
const REMOTE_DESKTOP_PHASES = ["starting_host", "connecting", "connected", "disconnecting", "error"] as const;
const REMOTE_DESKTOP_TRANSPORTS = ["unknown", "p2p", "relay"] as const;
const SERVER_KINDS = ["local", "remote"] as const;
const SERVER_STATES = ["online", "connecting", "offline", "error", "incompatible"] as const;
const SERVER_PLATFORMS = ["darwin", "win32", "linux"] as const;
const SERVER_ISSUE_CODES = [
  "client_update_required",
  "host_update_required",
  "protocol_error",
  "server_safe_mode",
  "authentication_required",
  "network_unavailable",
] as const;

export function decodeServer(value: unknown): ServerSummary {
  return server(decodeRecord(value, "server"));
}

export function decodeServers(value: unknown): ServerSummary[] {
  return decodeList(value, "server list", server);
}

export function decodeServerListProblem(value: unknown): ServerListProblem | null {
  if (value === null) return null;
  const problem = decodeRecord(value, "server list problem");
  if (!isOneOf(SERVER_LIST_PROBLEMS, problem.kind)) throw new Error("Invalid server list problem.");
  return { kind: problem.kind, file: nullableString(problem, "file") };
}

export function decodeInvitePreview(value: unknown): InvitePreview {
  const preview = decodeRecord(value, "invite preview");
  if (!isOneOf(INVITE_ROLES, preview.role)) throw new Error("Invalid role.");
  return {
    serverId: requiredString(preview, "serverId"),
    serverName: requiredString(preview, "serverName"),
    apiHostname: requiredString(preview, "apiHostname"),
    role: preview.role,
    expiresAt: requiredString(preview, "expiresAt"),
    emailBound: requiredBoolean(preview, "emailBound"),
    permanent: requiredBoolean(preview, "permanent"),
  };
}

export function decodeInviteUrl(value: unknown): string {
  if (!isString(value)) throw new Error("Invalid invite link.");
  return value;
}

export function decodePendingInvite(value: unknown): string | null {
  return value === null ? null : decodeInviteUrl(value);
}

export function decodeHostStatus(value: unknown): HostStatus {
  const status = decodeRecord(value, "host status");
  if (!isOneOf(HOST_PHASES, status.phase)) throw new Error("Invalid phase.");
  return {
    phase: status.phase,
    configured: requiredBoolean(status, "configured"),
    enabledOnLaunch: requiredBoolean(status, "enabledOnLaunch"),
    serverId: nullableString(status, "serverId"),
    serverName: nullableString(status, "serverName"),
    apiUrl: nullableString(status, "apiUrl"),
    logoUrl: nullableString(status, "logoUrl"),
    appearance: serverAppearance(status.appearance),
    apiOnline: requiredBoolean(status, "apiOnline"),
    remoteDesktopReady: requiredBoolean(status, "remoteDesktopReady"),
    remoteDesktopScreenRecordingDenied: requiredBoolean(status, "remoteDesktopScreenRecordingDenied"),
    remoteDesktopNeedsX11Session: requiredBoolean(status, "remoteDesktopNeedsX11Session"),
    remoteDesktopUnattended: requiredBoolean(status, "remoteDesktopUnattended"),
    remoteDesktopActiveSessions: requiredNumber(status, "remoteDesktopActiveSessions"),
    remoteDesktopMaxSessions: requiredNumber(status, "remoteDesktopMaxSessions"),
    message: nullableString(status, "message"),
  };
}

export function decodeRemoteControlPolicy(value: unknown): RemoteControlPolicy {
  const policy = decodeRecord(value, "remote control policy");
  if (!isRemoteControlAccess(policy.access)) throw new Error("Invalid remote control access.");
  return { access: policy.access, askOnHost: requiredBoolean(policy, "askOnHost") };
}

export function decodeRemoteLockedAccess(value: unknown): RemoteLockedAccess {
  const status = decodeLockedScreenAccessStatus(value);
  const record: { screenRecording?: unknown; accessibility?: unknown } =
    typeof value === "object" && value !== null ? value : {};
  if (typeof record.screenRecording !== "boolean" || typeof record.accessibility !== "boolean")
    throw new Error("Invalid locked screen access state.");
  return { ...status, screenRecording: record.screenRecording, accessibility: record.accessibility };
}

export function decodeLockedScreenAccessStatus(value: unknown): LockedScreenAccessStatus {
  const status = decodeRecord(value, "locked screen access");
  if (!isLockedScreenAccessState(status.state)) throw new Error("Invalid locked screen access state.");
  if (status.platform !== "darwin" && status.platform !== "win32" && status.platform !== "linux")
    throw new Error("Invalid locked screen access platform.");
  const decoded: LockedScreenAccessStatus = { state: status.state, platform: status.platform };
  if (status.beforeSignIn === undefined) return decoded;
  const before = decodeRecord(status.beforeSignIn, "access before sign-in");
  if (!isLockedScreenAccessState(before.state)) throw new Error("Invalid access before sign-in state.");
  return { ...decoded, beforeSignIn: { state: before.state, openAtLogin: requiredBoolean(before, "openAtLogin") } };
}

export function decodeLoginWindowAccessStatus(value: unknown): LoginWindowAccessStatus {
  const status = decodeRecord(value, "login window access");
  if (!isLockedScreenAccessState(status.state)) throw new Error("Invalid login window access state.");
  const allowed = (key: "screenRecording" | "accessibility") =>
    status[key] === null ? null : requiredBoolean(status, key);
  return {
    state: status.state,
    screenRecording: allowed("screenRecording"),
    accessibility: allowed("accessibility"),
    fileVault: requiredBoolean(status, "fileVault"),
  };
}

export function decodeTeamMember(value: unknown): TeamMemberSummary {
  return teamMember(decodeRecord(value, "team member"));
}

export function decodeTeamMembers(value: unknown): TeamMemberSummary[] {
  return decodeList(value, "team member list", teamMember);
}

export function decodeTeamPresenceSnapshot(value: unknown): TeamPresenceSnapshot {
  const snapshot = decodeRecord(value, "team presence");
  return {
    serverId: nullableString(snapshot, "serverId"),
    members: decodeList(snapshot.members, "team presence member list", presenceMember),
    updatedAt: requiredString(snapshot, "updatedAt"),
  };
}

export function decodeScopedTeamPresence(value: unknown): ScopedTeamPresenceSnapshot {
  const scoped = decodeRecord(value, "server presence");
  return { serverId: requiredString(scoped, "serverId"), snapshot: decodeTeamPresenceSnapshot(scoped.snapshot) };
}

export function decodeTeamSessions(value: unknown): TeamSessionSummary[] {
  return decodeList(value, "team session list", (session) => ({
    id: requiredString(session, "id"),
    memberId: requiredString(session, "memberId"),
    username: requiredString(session, "username"),
    createdAt: requiredString(session, "createdAt"),
    expiresAt: requiredString(session, "expiresAt"),
  }));
}

export function decodeTeamInvites(value: unknown): TeamInviteSummary[] {
  return decodeList(value, "team invite list", teamInvite);
}

export function decodeInviteSummary(value: unknown): InviteSummary {
  const invite = decodeRecord(value, "invite");
  return { ...teamInvite(invite), inviteUrl: requiredString(invite, "inviteUrl") };
}

export function decodeDirectThreads(value: unknown): DirectThreadSummary[] {
  return decodeList(value, "direct thread list", (thread) => ({
    threadId: requiredString(thread, "threadId"),
    otherMemberId: requiredString(thread, "otherMemberId"),
    lastMessage: decodeDirectMessage(thread.lastMessage),
    unreadCount: requiredNumber(thread, "unreadCount"),
    updatedAt: requiredString(thread, "updatedAt"),
  }));
}

export function decodeDirectConversation(value: unknown): DirectConversationSnapshot {
  const conversation = decodeRecord(value, "direct conversation");
  return {
    threadId: requiredString(conversation, "threadId"),
    otherMemberId: requiredString(conversation, "otherMemberId"),
    messages: decodeList(conversation.messages, "direct message list", directMessage),
    revision: requiredNumber(conversation, "revision"),
    ...optionalReadState(conversation),
  };
}

export function decodeDirectConversationPage(value: unknown): DirectConversationPage {
  const page = decodeRecord(value, "direct conversation page");
  const pageInfo = decodeRecord(page.pageInfo, "direct conversation page info");
  return {
    threadId: requiredString(page, "threadId"),
    otherMemberId: requiredString(page, "otherMemberId"),
    messages: decodeList(page.messages, "direct message list", directMessage),
    revision: requiredNumber(page, "revision"),
    pageInfo: {
      hasOlder: requiredBoolean(pageInfo, "hasOlder"),
      olderCursor: nullableString(pageInfo, "olderCursor"),
      ...optionalHistoryExtent(pageInfo),
    },
    ...optionalReadState(page),
  };
}

export function decodeDirectMessage(value: unknown): DirectMessage {
  return directMessage(decodeRecord(value, "direct message"));
}

export function decodeDirectReadState(value: unknown): DirectConversationReadState {
  const state = decodeRecord(value, "direct read state");
  return {
    unreadCount: requiredNumber(state, "unreadCount"),
    firstUnreadMessageId: nullableString(state, "firstUnreadMessageId"),
    throughSequence: requiredNumber(state, "throughSequence"),
  };
}

export function decodeScopedDirectMessage(value: unknown): ScopedDirectMessageEvent {
  const scoped = decodeRecord(value, "direct message event");
  const event = decodeRecord(scoped.event, "direct message event");
  if (event.type !== "team-direct-message") throw new Error("Invalid direct message event.");
  const memberIds = Array.isArray(event.memberIds) ? event.memberIds : [];
  const [senderMemberId, recipientMemberId] = memberIds;
  if (memberIds.length !== 2 || !isString(senderMemberId) || !isString(recipientMemberId)) {
    throw new Error("Invalid memberIds.");
  }
  return {
    serverId: requiredString(scoped, "serverId"),
    event: {
      type: event.type,
      message: decodeDirectMessage(event.message),
      memberIds: [senderMemberId, recipientMemberId],
    },
  };
}

export function decodeScopedDirectTyping(value: unknown): ScopedDirectTypingEvent {
  const scoped = decodeRecord(value, "direct typing event");
  const event = decodeRecord(scoped.event, "direct typing event");
  if (event.type !== "team-direct-typing") throw new Error("Invalid direct typing event.");
  return {
    serverId: requiredString(scoped, "serverId"),
    event: {
      type: event.type,
      senderMemberId: requiredString(event, "senderMemberId"),
      recipientMemberId: requiredString(event, "recipientMemberId"),
      typing: requiredBoolean(event, "typing"),
    },
  };
}

export function decodeRemoteDesktopSessions(value: unknown): RemoteDesktopSession[] {
  return decodeList(value, "remote desktop session list", remoteDesktopSession);
}

export function decodeRemoteDesktopConnectResult(value: unknown): RemoteDesktopConnectResult {
  const result = decodeRecord(value, "remote desktop connection");
  switch (result.status) {
    case "connected":
      return {
        status: "connected",
        session: remoteDesktopSession(decodeRecord(result.session, "remote desktop session")),
      };
    case "refused":
      if (!isOneOf(REMOTE_DESKTOP_ERROR_CODES, result.errorCode)) throw new Error("Invalid errorCode.");
      return { status: "refused", errorCode: result.errorCode, message: requiredString(result, "message") };
    default:
      throw new Error("Invalid remote desktop connection status.");
  }
}

function server(summary: DynamicRecord): ServerSummary {
  const {
    attention,
    notificationLevel,
    kind,
    state,
    role,
    compatibility,
    issue,
    connectionSequence,
    connectionPath,
    capabilitiesPending,
    hostRestart,
    memberLimit,
    keyChangedAt,
    thisComputer,
    hidden,
    usageHandoff,
    appearance,
    platform,
  } = summary;
  if (!isOneOf(SERVER_NOTIFICATION_LEVELS, notificationLevel)) throw new Error("Invalid notificationLevel.");
  if (!isOneOf(SERVER_KINDS, kind)) throw new Error("Invalid kind.");
  if (!isOneOf(SERVER_STATES, state)) throw new Error("Invalid state.");
  if (connectionSequence !== undefined && !isNumber(connectionSequence)) throw new Error("Invalid connectionSequence.");
  if (connectionPath !== undefined && !isOneOf(SERVER_CONNECTION_PATHS, connectionPath)) {
    throw new Error("Invalid connectionPath.");
  }
  if (memberLimit !== undefined && !(isNumber(memberLimit) && Number.isSafeInteger(memberLimit) && memberLimit >= 1)) {
    throw new Error("Invalid memberLimit.");
  }
  if (
    keyChangedAt !== undefined &&
    !(isNumber(keyChangedAt) && Number.isSafeInteger(keyChangedAt) && keyChangedAt >= 0)
  ) {
    throw new Error("Invalid keyChangedAt.");
  }
  if (thisComputer !== undefined && thisComputer !== true) throw new Error("Invalid thisComputer.");
  if (hidden !== undefined && !isBoolean(hidden)) throw new Error("Invalid hidden.");
  if (usageHandoff !== undefined && !isBoolean(usageHandoff)) throw new Error("Invalid usageHandoff.");
  if (platform !== undefined && !isOneOf(SERVER_PLATFORMS, platform)) throw new Error("Invalid platform.");
  if (capabilitiesPending !== undefined && capabilitiesPending !== true) {
    throw new Error("Invalid capabilitiesPending.");
  }
  return {
    notificationsMuted: requiredBoolean(summary, "notificationsMuted"),
    notificationsMutedUntil: nullableNumber(summary, "notificationsMutedUntil"),
    notificationLevel,
    id: requiredString(summary, "id"),
    name: requiredString(summary, "name"),
    kind,
    state,
    apiUrl: nullableString(summary, "apiUrl"),
    remoteDesktopAvailable: requiredBoolean(summary, "remoteDesktopAvailable"),
    ...(platform === undefined ? {} : { platform }),
    logoUrl: nullableString(summary, "logoUrl"),
    ...(appearance === undefined ? {} : { appearance: serverAppearance(appearance) }),
    role: role === null ? null : teamRole(role),
    active: requiredBoolean(summary, "active"),
    ...(compatibility === undefined
      ? {}
      : { compatibility: compatibility === null ? null : serverCompatibility(compatibility) }),
    ...(issue === undefined ? {} : { issue: issue === null ? null : serverIssue(issue) }),
    ...(connectionSequence === undefined ? {} : { connectionSequence }),
    ...(connectionPath === undefined ? {} : { connectionPath }),
    ...(capabilitiesPending === undefined ? {} : { capabilitiesPending }),
    ...(hostRestart === undefined ? {} : { hostRestart: hostRestart === null ? null : serverHostRestart(hostRestart) }),
    ...(memberLimit === undefined ? {} : { memberLimit }),
    ...(keyChangedAt === undefined ? {} : { keyChangedAt }),
    ...(thisComputer === undefined ? {} : { thisComputer }),
    ...(hidden === undefined ? {} : { hidden }),
    ...(usageHandoff === undefined ? {} : { usageHandoff }),
    ...(attention === undefined ? {} : { attention: serverAttention(attention) }),
  };
}

function serverAttention(value: unknown): ServerAttention {
  const attention = decodeRecord(value, "server attention");
  return {
    chats: decodeList(attention.chats, "server attention chat list", serverAttentionChat),
    working: requiredBoolean(attention, "working"),
  };
}

function serverAttentionChat(chat: DynamicRecord): ServerAttentionChat {
  const { kind, avatarSeed, avatarHue, avatarColor, avatarUrl } = chat;
  if (kind !== "agent" && kind !== "channel") throw new Error("Invalid kind.");
  return {
    kind,
    id: requiredString(chat, "id"),
    name: requiredString(chat, "name"),
    waiting: requiredBoolean(chat, "waiting"),
    ...(isString(avatarSeed) ? { avatarSeed } : {}),
    ...(avatarHue === null || isAvatarHue(avatarHue) ? { avatarHue } : {}),
    ...(avatarColor === null || isAvatarColor(avatarColor) ? { avatarColor } : {}),
    ...(avatarUrl === null || isString(avatarUrl) ? { avatarUrl } : {}),
  };
}

function serverAppearance(value: unknown): ServerAppearance | null {
  if (value === null) return null;
  const appearance = serverAppearanceOrNull(value);
  if (!appearance) throw new Error("Invalid appearance.");
  return appearance;
}

function serverHostRestart(value: unknown): NonNullable<ServerSummary["hostRestart"]> {
  const restart = decodeRecord(value, "server host restart");
  const { state } = restart;
  if (state !== "waiting" && state !== "restarting") throw new Error("Invalid hostRestart.");
  return { state, version: nullableString(restart, "version") };
}

function serverCompatibility(value: unknown): ServerCompatibility {
  const compatibility = decodeRecord(value, "server compatibility");
  const { capabilities, hostProtocol } = compatibility;
  if (!Array.isArray(capabilities) || !capabilities.every(isString)) throw new Error("Invalid capabilities.");
  return {
    localAppVersion: requiredString(compatibility, "localAppVersion"),
    hostAppVersion: nullableString(compatibility, "hostAppVersion"),
    localProtocol: protocolRange(compatibility.localProtocol),
    hostProtocol: hostProtocol === null ? null : protocolRange(hostProtocol),
    negotiatedProtocol: nullableNumber(compatibility, "negotiatedProtocol"),
    capabilities,
  };
}

function protocolRange(value: unknown): { minimum: number; maximum: number } {
  const range = decodeRecord(value, "protocol range");
  return { minimum: requiredNumber(range, "minimum"), maximum: requiredNumber(range, "maximum") };
}

function serverIssue(value: unknown): ServerConnectionIssue {
  const issue = decodeRecord(value, "server connection issue");
  if (!isOneOf(SERVER_ISSUE_CODES, issue.code)) throw new Error("Invalid code.");
  const { reference } = issue;
  if (reference !== undefined && !isString(reference)) throw new Error("Invalid reference.");
  return {
    code: issue.code,
    message: requiredString(issue, "message"),
    retryable: requiredBoolean(issue, "retryable"),
    ...(reference === undefined ? {} : { reference }),
  };
}

function directMessage(message: DynamicRecord): DirectMessage {
  return {
    id: requiredString(message, "id"),
    threadId: requiredString(message, "threadId"),
    senderMemberId: requiredString(message, "senderMemberId"),
    recipientMemberId: requiredString(message, "recipientMemberId"),
    text: requiredString(message, "text"),
    createdAt: requiredString(message, "createdAt"),
    sequence: requiredNumber(message, "sequence"),
  };
}

function optionalReadState(conversation: DynamicRecord): { readState?: DirectConversationReadState } {
  return conversation.readState === undefined ? {} : { readState: decodeDirectReadState(conversation.readState) };
}

function teamMember(member: DynamicRecord): TeamMemberSummary {
  const { avatarUrl, chatColor } = member;
  if (avatarUrl !== undefined && avatarUrl !== null && !isString(avatarUrl)) {
    throw new Error("Invalid avatarUrl.");
  }
  if (chatColor !== undefined && !isAvatarColor(chatColor)) throw new Error("Invalid chatColor.");
  return {
    id: requiredString(member, "id"),
    username: requiredString(member, "username"),
    email: nullableString(member, "email"),
    name: nullableString(member, "name"),
    ...(avatarUrl === undefined ? {} : { avatarUrl }),
    role: teamRole(member.role),
    createdAt: requiredString(member, "createdAt"),
    disabled: requiredBoolean(member, "disabled"),
    ...(chatColor === undefined ? {} : { chatColor }),
  };
}

function presenceMember(member: DynamicRecord): TeamPresenceMember {
  return {
    ...teamMember(member),
    online: requiredBoolean(member, "online"),
    typingAgentId: nullableString(member, "typingAgentId"),
  };
}

function teamInvite(invite: DynamicRecord): TeamInviteSummary {
  if (!isOneOf(INVITE_ROLES, invite.role)) throw new Error("Invalid role.");
  return {
    id: requiredString(invite, "id"),
    role: invite.role,
    expiresAt: requiredString(invite, "expiresAt"),
    usedAt: nullableString(invite, "usedAt"),
    email: nullableString(invite, "email"),
    permanent: requiredBoolean(invite, "permanent"),
    useCount: requiredNumber(invite, "useCount"),
  };
}

function remoteDesktopSession(session: DynamicRecord): RemoteDesktopSession {
  const { phase, transport, errorCode } = session;
  if (!isOneOf(REMOTE_DESKTOP_PHASES, phase)) throw new Error("Invalid phase.");
  if (!isOneOf(REMOTE_DESKTOP_TRANSPORTS, transport)) throw new Error("Invalid transport.");
  if (errorCode !== null && !isOneOf(REMOTE_DESKTOP_ERROR_CODES, errorCode)) throw new Error("Invalid errorCode.");
  return {
    id: requiredString(session, "id"),
    serverId: requiredString(session, "serverId"),
    viewerUrl: requiredString(session, "viewerUrl"),
    viewerGrant: requiredString(session, "viewerGrant"),
    displays: decodeList(session.displays, "remote desktop display list", remoteDesktopDisplay),
    selectedDisplayId: nullableString(session, "selectedDisplayId"),
    phase,
    transport,
    errorCode,
    message: nullableString(session, "message"),
    createdAt: requiredString(session, "createdAt"),
    grantExpiresAt: requiredString(session, "grantExpiresAt"),
  };
}

function remoteDesktopDisplay(display: DynamicRecord): RemoteDesktopDisplay {
  return {
    id: requiredString(display, "id"),
    label: requiredString(display, "label"),
    width: requiredNumber(display, "width"),
    height: requiredNumber(display, "height"),
    primary: requiredBoolean(display, "primary"),
  };
}

function teamRole(value: unknown): TeamRole {
  if (!isOneOf(TEAM_ROLES, value)) throw new Error("Invalid role.");
  return value;
}
