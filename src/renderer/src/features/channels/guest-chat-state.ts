import type { ChatGuestView, ServerConnectionIssueCode, ServerConnectionState } from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { createSignal } from "solid-js";

export type GuestChatPhase = "connecting" | "ready" | "offline" | "removed" | "update" | "failed";
export type GuestViewFailure = "none" | "removed" | "update" | "failed";

export interface GuestChatSnapshot {
  state: ServerConnectionState;
  issue: ServerConnectionIssueCode | null;
  workspaceLoaded: boolean;
  view: ChatGuestView | null;
  viewFailure: GuestViewFailure;
  removedFromList: boolean;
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
  if (snapshot.state === "connecting" || !snapshot.workspaceLoaded) return "connecting";
  if (snapshot.view) return "ready";
  return snapshot.viewFailure === "failed" ? "failed" : "connecting";
}

export function guestViewFailure(error: unknown, message: string): Exclude<GuestViewFailure, "none"> {
  const status = typeof error === "object" && error !== null && "status" in error ? error.status : undefined;
  if (status === 426 || message === sourceText("error.chat.guestAppUpdate")) return "update";
  if (
    status === 403 ||
    message === sourceText("error.chat.guestNotFound") ||
    message === sourceText("error.chat.notInChat")
  )
    return "removed";
  return "failed";
}

const [guestSelfMemberId, setGuestSelfMemberId] = createSignal<string | null>(null);

export { guestSelfMemberId, setGuestSelfMemberId };

const HOST_NAME_KEY = "codebot.guestChatHost.";

export function rememberGuestHostName(serverId: string, hostName: string): void {
  window.localStorage.setItem(HOST_NAME_KEY + serverId, hostName);
}

export function rememberedGuestHostName(serverId: string | undefined): string | null {
  return serverId === undefined ? null : window.localStorage.getItem(HOST_NAME_KEY + serverId);
}
