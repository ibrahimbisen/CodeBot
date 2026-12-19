import type {
  ChatInvitationBlock,
  IncomingChatInvitation,
  PeopleDirectory,
  PersonAccessEntry,
  SentChatInvitation,
} from "@codebot/contracts/chat-invitations";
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
      access: "waiting",
    },
  ],
  manage: true,
};

function previewAccess(now: number): PersonAccessEntry[] {
  return [
    {
      userId: "preview-person-cy",
      email: "cy@example.test",
      name: null,
      avatarUrl: null,
      access: "waiting",
      unconfirmed: true,
      createdAt: now - 2 * DAY,
    },
    {
      userId: "preview-person-dot",
      email: "dot@example.test",
      name: "Dot Example",
      avatarUrl: null,
      access: "waiting",
      unconfirmed: false,
      createdAt: now - 3_600_000,
    },
    {
      userId: "preview-person-ada",
      email: "ada@example.test",
      name: "Ada Example",
      avatarUrl: null,
      access: "allowed",
      unconfirmed: false,
      createdAt: now - 40 * DAY,
    },
    {
      userId: "preview-person-ben",
      email: "ben@example.test",
      name: "Ben Example",
      avatarUrl: null,
      access: "allowed",
      unconfirmed: false,
      createdAt: now - 12 * DAY,
    },
  ];
}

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

function previewServerInvitations(now: number): SentChatInvitation[] {
  const base = {
    kind: "server",
    role: "member",
    userId: null,
    createdAt: now - DAY,
    expiresAt: now + 29 * DAY,
  } as const;
  return [
    {
      ...base,
      inviteId: "preview-sent-1",
      email: "ada@example.test",
      name: "Ada Example",
      state: "seen",
      stateAt: now - 3_600_000,
      delivery: "app",
    },
    {
      ...base,
      inviteId: "preview-sent-2",
      email: "dot@example.test",
      name: "Dot Example",
      state: "declined",
      stateAt: now - 7_200_000,
      delivery: "app",
    },
  ];
}

export function createMockChatInvitations(): Pick<CodeBotDesktopApi, "chatInvitations"> {
  let invitations = previewInvitations(Date.now());
  let blocks: ChatInvitationBlock[] = [];
  let access = previewAccess(Date.now());
  let allowNew = false;
  let sentServer = previewServerInvitations(Date.now());
  const listeners = new Set<() => void>();
  const changed = () => {
    for (const listener of listeners) listener();
  };
  return {
    chatInvitations: {
      directory: async () => structuredClone(PREVIEW_DIRECTORY),
      access: async () => ({ supported: true, truncated: false, people: structuredClone(access), allowNew }),
      setAccess: async ({ userId, access: state }) => {
        access = access.map((person) => (person.userId === userId ? { ...person, access: state } : person));
        changed();
      },
      setAllowNew: async (input) => {
        ({ allowNew } = input);
      },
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
      server: async (input) => {
        if (input.action === "list") return { supported: true, invitations: structuredClone(sentServer) };
        const now = Date.now();
        const email =
          "email" in input
            ? input.email
            : (PREVIEW_DIRECTORY.people.find((p) => p.userId === input.userId)?.email ?? "");
        const sent: SentChatInvitation = {
          kind: "server",
          role: input.role,
          inviteId: `preview-sent-${now}`,
          email,
          userId: "userId" in input ? input.userId : null,
          name: null,
          state: "sent",
          stateAt: now,
          createdAt: now,
          expiresAt: now + 30 * DAY,
          delivery: "userId" in input ? "app" : "link",
        };
        sentServer = [sent, ...sentServer];
        return {
          supported: true,
          invitations: structuredClone(sentServer),
          sent,
          inviteUrl: `https://example.test/join?invite=${sent.inviteId}`,
        };
      },
      onChanged: (listener) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
    },
  };
}
