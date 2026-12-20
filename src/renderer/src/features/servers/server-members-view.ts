import type { SentChatInvitation } from "@codebot/contracts/chat-invitations";
import { errorReference } from "@codebot/user-errors";

export function knownMemberLimit(server: { memberLimit?: number | null | undefined }, limited: boolean): number | null {
  return limited ? (server.memberLimit ?? null) : null;
}

export function shownAppInvitations(
  list: readonly SentChatInvitation[],
  memberEmails: ReadonlySet<string>,
): SentChatInvitation[] {
  return list.filter((entry) => entry.state !== "joined" || memberEmails.has(entry.email.toLowerCase()));
}

export function accountServiceLacksPath(error: unknown): boolean {
  return errorReference(error) === "http/404/not_found";
}

export function memberContact(member: {
  email?: string | null;
  username: string;
  name?: string | null;
}): string | null {
  const contact = member.email ?? member.username;
  return contact === (member.name?.trim() || member.username) && !member.email ? null : contact;
}
