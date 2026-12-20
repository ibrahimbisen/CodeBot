import type { ChatGuestView, ServerConnectionIssueCode, ServerConnectionState } from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";

export type GuestChatPhase =
  | "connecting"
  | "ready"
  | "offline"
  | "silent"
  | "waiting"
  | "removed"
  | "update"
  | "failed";
export type GuestViewFailure = "none" | "removed" | "update" | "waiting" | "failed";

export interface GuestChatSnapshot {
  state: ServerConnectionState;
  issue: ServerConnectionIssueCode | null;
  view: ChatGuestView | null;
  viewFailure: GuestViewFailure;
  removedFromList: boolean;
  unreachable: boolean;
  stalled: boolean;
}

const UPDATE_ISSUES: readonly ServerConnectionIssueCode[] = [
  "client_update_required",
  "host_update_required",
  "protocol_error",
];

export function guestChatPhase(snapshot: GuestChatSnapshot): GuestChatPhase {
  if (snapshot.removedFromList || snapshot.viewFailure === "removed" || snapshot.issue === "authentication_required")
    return "removed";
  if (
    snapshot.state === "incompatible" ||
    snapshot.viewFailure === "update" ||
    (snapshot.issue !== null && UPDATE_ISSUES.includes(snapshot.issue))
  )
    return "update";
  if (snapshot.state === "offline" || snapshot.state === "error" || snapshot.issue === "network_unavailable")
    return "offline";
  if (snapshot.state === "connecting") return snapshot.unreachable ? "offline" : "connecting";
  if (snapshot.view) return "ready";
  if (snapshot.viewFailure !== "none") return snapshot.viewFailure;
  return snapshot.stalled ? "silent" : "connecting";
}

export function guestViewFailure(error: unknown, message: string): Exclude<GuestViewFailure, "none"> {
  const status = typeof error === "object" && error !== null && "status" in error ? error.status : undefined;
  if (status === 426 || message === sourceText("error.chat.guestAppUpdate")) return "update";
  if (message === sourceText("error.backend.channelNotFound")) return "waiting";
  if (
    status === 403 ||
    message === sourceText("error.chat.guestNotFound") ||
    message === sourceText("error.chat.notInChat")
  )
    return "removed";
  return "failed";
}

const HOST_NAME_KEY = "codebot.guestChatHost.";

export function rememberGuestHostName(serverId: string, hostName: string): void {
  window.localStorage.setItem(HOST_NAME_KEY + serverId, hostName);
}

export function rememberedGuestHostName(serverId: string | undefined): string | null {
  return serverId === undefined ? null : window.localStorage.getItem(HOST_NAME_KEY + serverId);
}

export function forgetGuestHostName(serverId: string): void {
  window.localStorage.removeItem(HOST_NAME_KEY + serverId);
}

const UNKNOWN_HOST_PREFIX = "host:";

export function unknownGuestHostId(serverId: string): string {
  return UNKNOWN_HOST_PREFIX + serverId;
}

export function guestHeaderNames(
  others: readonly { memberId: string; name: string }[],
  hostMemberId: string,
): string[] {
  if (hostMemberId.startsWith(UNKNOWN_HOST_PREFIX)) return [];
  return others.filter((person) => person.memberId !== hostMemberId).map((person) => person.name);
}

const GUEST_CHAT_ID_PREFIX = "guest:";

export function guestChatId(serverId: string): string {
  return GUEST_CHAT_ID_PREFIX + serverId;
}

export function guestChatServerId(chatId: string): string | null {
  return chatId.startsWith(GUEST_CHAT_ID_PREFIX) ? chatId.slice(GUEST_CHAT_ID_PREFIX.length) : null;
}

const OPEN_CHAT_KEY = "codebot.guestChatOpen.";

export function rememberOpenGuestChat(ownServerId: string, serverId: string | null): void {
  if (serverId === null) window.localStorage.removeItem(OPEN_CHAT_KEY + ownServerId);
  else window.localStorage.setItem(OPEN_CHAT_KEY + ownServerId, serverId);
}

export function rememberedOpenGuestChat(ownServerId: string): string | null {
  return window.localStorage.getItem(OPEN_CHAT_KEY + ownServerId);
}
