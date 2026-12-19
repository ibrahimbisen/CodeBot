import type { CodeBotDesktopApi } from "@codebot/contracts/ipc";

export type InvitationsPort = CodeBotDesktopApi["chatInvitations"];

export function invitationsPort(): InvitationsPort {
  return window.codebot.chatInvitations;
}
