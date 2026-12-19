import type { ChatInvitationBlock, IncomingChatInvitation, PeopleDirectory } from "@codebot/contracts/chat-invitations";
import type { CodeBotDesktopApi } from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";

const DAY = 24 * 60 * 60 * 1_000;

const PREVIEW_DIRECTORY: PeopleDirectory = {
  scope: "known",
  truncated: false,
  people: [
    {
      userId: "preview-person-ada",
      email: "ada@example.test",
      name: "Ada Example",
      avatarUrl: null,
      known: true,
      unconfirmed: false,
    },
    {
      userId: "preview-person-ben",
      email: "ben@example.test",
      name: "Ben Example",
      avatarUrl: null,
      known: true,
      unconfirmed: false,
    },
    {
      userId: "preview-person-cy",
      email: "cy@example.test",
      name: null,
      avatarUrl: null,
      known: false,
      unconfirmed: true,
    },
  ],
};

function previewInvitations(now: number): IncomingChatInvitation[] {
  return [
    {
      inviteId: "preview-invite-1",
      hostId: "preview-host-1",
      chatName: "Launch plans",
      from: { userId: "preview-person-ada", name: "Ada Example", avatarUrl: null },
      createdAt: now - 60_000,
      expiresAt: now + 30 * DAY,
    },
  ];
}

export function createMockChatInvitations(): Pick<CodeBotDesktopApi, "chatInvitations"> {
  let invitations = previewInvitations(Date.now());
  let blocks: ChatInvitationBlock[] = [];
  const listeners = new Set<() => void>();
  const changed = () => {
    for (const listener of listeners) listener();
  };
  return {
    chatInvitations: {
      directory: async () => structuredClone(PREVIEW_DIRECTORY),
      list: async () => ({ supported: true, invitations: structuredClone(invitations) }),
      seen: async () => undefined,
      accept: async ({ inviteId }) => {
        const invitation = invitations.find((item) => item.inviteId === inviteId);
        if (!invitation) throw new Error(sourceText("error.chat.guestNotFound"));
        invitations = invitations.filter((item) => item.inviteId !== inviteId);
        changed();
        return { serverId: invitation.hostId };
      },
      decline: async ({ inviteId, block }) => {
        const invitation = invitations.find((item) => item.inviteId === inviteId);
        invitations = invitations.filter((item) => item.inviteId !== inviteId);
        if (invitation && block)
          blocks = [
            ...blocks.filter((item) => item.userId !== invitation.from.userId),
            { userId: invitation.from.userId, name: invitation.from.name },
          ];
        changed();
      },
      blocks: async () => ({ people: structuredClone(blocks) }),
      unblock: async ({ userId }) => {
        blocks = blocks.filter((item) => item.userId !== userId);
      },
      onChanged: (listener) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
    },
  };
}
