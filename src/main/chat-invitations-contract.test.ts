import {
  decodeChannelInvitations,
  decodeChatInvitationBlocks,
  decodeChatInvitationList,
  decodeChatInvitationsConfig,
  decodeIncomingChatInvitations,
  decodePeopleAccess,
  decodePeopleDirectory,
  decodeSentChatInvitations,
  decodeServerInvitations,
  parseAllowNewPeople,
  parseChannelInvitations,
  parseChatInvitationDecline,
  parseChatInvitationSeen,
  parsePersonAccess,
  parseServerInvitation,
} from "@codebot/contracts/chat-invitations";
import {
  CHAT_INVITATIONS_CAPABILITY,
  CHAT_INVITATIONS_ROUTES,
} from "@codebot/contracts/team-protocol/chat-invitations-v1";
import { TEAM_CURRENT_CAPABILITIES } from "@codebot/contracts/team-protocol/current";
import { optionalRouteCodec } from "@codebot/contracts/team-protocol/optional-routes";
import { VISITING_AGENTS_CAPABILITY } from "@codebot/contracts/team-protocol/visiting-agents-v1";
import { describe, expect, it } from "vitest";

const person = {
  userId: "user-1",
  email: "a@example.test",
  name: "Person A",
  avatarUrl: null,
  known: true,
  unconfirmed: false,
};

const sent = {
  inviteId: "invite-1",
  email: "a@example.test",
  userId: "user-1",
  name: "Person A",
  state: "seen",
  stateAt: 1_000,
  createdAt: 900,
  expiresAt: 5_000,
  delivery: "app",
};

const incoming = {
  inviteId: "invite-1",
  hostId: "host-1",
  chatName: "Plans",
  from: { userId: "user-2", name: "Person B", avatarUrl: null },
  createdAt: 900,
  expiresAt: 5_000,
};

describe("people directory", () => {
  it("reads a good answer and ignores unknown fields", () => {
    const decoded = decodePeopleDirectory({
      scope: "all",
      truncated: true,
      extra: 1,
      people: [{ ...person, extra: 2 }],
    });
    expect(decoded).toEqual({ scope: "all", truncated: true, people: [person] });
  });

  it("reads an old answer that has no flags", () => {
    const decoded = decodePeopleDirectory({ people: [{ userId: "user-1", email: "a@example.test" }] });
    expect(decoded.scope).toBe("known");
    expect(decoded.truncated).toBe(false);
    expect(decoded.people[0]).toMatchObject({ name: null, avatarUrl: null, known: false, unconfirmed: false });
  });

  it("drops a broken item and keeps the others", () => {
    const decoded = decodePeopleDirectory({
      scope: "known",
      truncated: false,
      people: [
        person,
        { userId: 5, email: "b@example.test" },
        null,
        { userId: "user-3" },
        { ...person, userId: "user-4" },
      ],
    });
    expect(decoded.people.map((item) => item.userId)).toEqual(["user-1", "user-4"]);
  });

  it("refuses an answer that is not a record", () => {
    expect(() => decodePeopleDirectory(null)).toThrow();
    expect(() => decodePeopleDirectory("text")).toThrow();
  });

  it("gives an empty list when the people are not a list", () => {
    expect(decodePeopleDirectory({ scope: "none", people: "x" }).people).toEqual([]);
  });
});

describe("service settings", () => {
  it("reads the version and the mail flag", () => {
    expect(decodeChatInvitationsConfig({ version: 1, email: true, extra: 1 })).toEqual({
      version: 1,
      email: true,
      serverInvitations: false,
    });
    expect(decodeChatInvitationsConfig({ version: 1 })).toEqual({
      version: 1,
      email: false,
      serverInvitations: false,
    });
  });

  it("refuses a broken answer", () => {
    expect(() => decodeChatInvitationsConfig({ version: "1" })).toThrow();
    expect(() => decodeChatInvitationsConfig({ version: 0 })).toThrow();
    expect(() => decodeChatInvitationsConfig([])).toThrow();
  });
});

describe("sent invitations", () => {
  it("reads a good item and drops a broken one", () => {
    const decoded = decodeSentChatInvitations({
      invitations: [
        sent,
        { ...sent, inviteId: "invite-2", state: "cancelled" },
        { ...sent, inviteId: "invite-3", userId: null, name: null, delivery: "link" },
      ],
    });
    expect(decoded.map((item) => item.inviteId)).toEqual(["invite-1", "invite-3"]);
    expect(decoded[1]).toMatchObject({ userId: null, name: null, delivery: "link" });
  });
});

describe("incoming invitations", () => {
  it("reads the inbox", () => {
    expect(
      decodeIncomingChatInvitations({ invitations: [incoming, { ...incoming, inviteId: "invite-2", from: null }] }),
    ).toEqual([incoming]);
  });

  it("gives a list for the screens", () => {
    expect(decodeChatInvitationList({ supported: true, invitations: [incoming] })).toEqual({
      supported: true,
      invitations: [incoming],
    });
    expect(decodeChatInvitationList({ invitations: [incoming] }).supported).toBe(false);
    expect(() => decodeChatInvitationList(undefined)).toThrow();
  });

  it("reads the blocked people", () => {
    expect(
      decodeChatInvitationBlocks({ people: [{ userId: "user-2", name: "Person B" }, { name: "x" }] }).people,
    ).toEqual([{ userId: "user-2", name: "Person B" }]);
  });
});

describe("channel invitations", () => {
  const answer = {
    invites: [
      {
        inviteId: "invite-1",
        email: "a@example.test",
        expiresAt: "2027-01-01T00:00:00.000Z",
        expired: false,
        showEarlier: true,
        state: "sent",
        stateAt: 1_000,
        delivery: "link",
        inviteUrl: "https://account.example.test/join#x=1",
      },
    ],
    guests: [{ memberId: "member-1", name: "Person A", avatarUrl: null }],
    mayAskAgents: false,
    canManage: true,
    canSetAgents: true,
    sentInviteId: "invite-1",
  };

  it("reads a good answer", () => {
    expect(decodeChannelInvitations(answer)).toEqual(answer);
  });

  it("drops an old item without a state", () => {
    const old = { ...answer.invites[0], state: undefined };
    expect(decodeChannelInvitations({ ...answer, invites: [old] }).invites).toEqual([]);
  });

  it("refuses an answer without the flags", () => {
    expect(() => decodeChannelInvitations({ invites: [], guests: [] })).toThrow();
  });

  it("accepts a request by person or by email, not both", () => {
    expect(parseChannelInvitations({ channelId: "c1", action: "invite", userId: "u1", showEarlier: false })).toEqual({
      channelId: "c1",
      action: "invite",
      userId: "u1",
      showEarlier: false,
    });
    expect(
      parseChannelInvitations({ channelId: "c1", action: "invite", email: "a@example.test", showEarlier: true }),
    ).toMatchObject({ email: "a@example.test" });
    expect(() =>
      parseChannelInvitations({
        channelId: "c1",
        action: "invite",
        userId: "u1",
        email: "a@example.test",
        showEarlier: true,
      }),
    ).toThrow();
    expect(() => parseChannelInvitations({ channelId: "c1", action: "invite", showEarlier: true })).toThrow();
    expect(() => parseChannelInvitations({ channelId: "c1", action: "cancel" })).toThrow();
    expect(parseChannelInvitations({ channelId: "c1", action: "cancel", inviteId: "i1" })).toEqual({
      channelId: "c1",
      action: "cancel",
      inviteId: "i1",
    });
  });

  it("checks the other inputs", () => {
    expect(parseChatInvitationSeen({ inviteIds: ["a"] })).toEqual({ inviteIds: ["a"] });
    expect(() => parseChatInvitationSeen({ inviteIds: [] })).toThrow();
    expect(() =>
      parseChatInvitationSeen({ inviteIds: Array.from({ length: 51 }, (_, index) => `i${index}`) }),
    ).toThrow();
    expect(() => parseChatInvitationDecline({ inviteId: "a" })).toThrow();
    expect(parseChatInvitationDecline({ inviteId: "a", block: true })).toEqual({ inviteId: "a", block: true });
  });
});

describe("the Team API route", () => {
  const codec = optionalRouteCodec(CHAT_INVITATIONS_ROUTES.channel);

  it("is registered right before the visiting agents and is a new capability", () => {
    const at = TEAM_CURRENT_CAPABILITIES.indexOf(CHAT_INVITATIONS_CAPABILITY);
    expect(at).toBeGreaterThan(-1);
    expect(TEAM_CURRENT_CAPABILITIES[at + 1]).toBe(VISITING_AGENTS_CAPABILITY);
  });

  it("keeps the fields of the request and drops the others", () => {
    expect(codec?.request({ channelId: "c1", action: "invite", userId: "u1", showEarlier: false, extra: 1 })).toEqual({
      channelId: "c1",
      action: "invite",
      userId: "u1",
      showEarlier: false,
    });
    expect(() => codec?.request({ channelId: "c1", action: "remove" })).toThrow();
  });

  it("keeps the fields of the answer, and an error stays an error", () => {
    const decoded = codec?.response(200, {
      invites: [
        {
          inviteId: "i1",
          email: "a@example.test",
          expiresAt: "x",
          expired: false,
          showEarlier: false,
          state: "sent",
          stateAt: 1,
          delivery: "email",
          extra: 1,
        },
      ],
      guests: [],
      mayAskAgents: false,
      canManage: true,
      canSetAgents: true,
      extra: 2,
    });
    expect(decoded).toEqual({
      invites: [
        {
          inviteId: "i1",
          email: "a@example.test",
          expiresAt: "x",
          expired: false,
          showEarlier: false,
          state: "sent",
          stateAt: 1,
          delivery: "email",
        },
      ],
      guests: [],
      mayAskAgents: false,
      canManage: true,
      canSetAgents: true,
    });
    expect(codec?.response(409, { error: "no", code: "already_joined" })).toEqual({
      error: "no",
      code: "already_joined",
    });
    expect(() =>
      codec?.response(200, {
        invites: [{ inviteId: "i1" }],
        guests: [],
        mayAskAgents: false,
        canManage: true,
        canSetAgents: true,
      }),
    ).toThrow();
  });
});

describe("people access", () => {
  it("reads the owner marks of the list of people, and drops them for an old service", () => {
    const owner = decodePeopleDirectory({
      scope: "all",
      truncated: false,
      manage: true,
      people: [{ ...person, access: "waiting" }, { ...person, userId: "user-2", access: "owner" }, person],
    });
    expect(owner.manage).toBe(true);
    expect(owner.people.map((entry) => entry.access)).toEqual(["waiting", undefined, undefined]);
    const old = decodePeopleDirectory({ scope: "known", truncated: false, people: [person] });
    expect(old).toEqual({ scope: "known", truncated: false, people: [person] });
    expect(decodePeopleDirectory({ scope: "none", truncated: false, people: [] }).scope).toBe("none");
  });

  it("reads the list of access, and the answer of an old service", () => {
    const entry = {
      userId: "user-1",
      email: "a@example.test",
      name: null,
      avatarUrl: null,
      access: "waiting",
      unconfirmed: true,
      createdAt: 5,
    };
    const read = decodePeopleAccess({ people: [entry, { ...entry, access: "x" }, { ...entry, userId: "" }] });
    expect(read).toEqual({ supported: true, truncated: false, people: [entry] });
    expect(decodePeopleAccess({ supported: false, people: [] })).toEqual({
      supported: false,
      truncated: false,
      people: [],
    });
  });

  it("reads the switch for new people, and leaves it out for an old service", () => {
    expect(decodePeopleAccess({ people: [], allowNew: true }).allowNew).toBe(true);
    expect(decodePeopleAccess({ people: [], allowNew: false }).allowNew).toBe(false);
    for (const answer of [{ people: [] }, { people: [], allowNew: 1 }]) {
      expect("allowNew" in decodePeopleAccess(answer)).toBe(false);
    }
    expect(parseAllowNewPeople({ allowNew: true })).toEqual({ allowNew: true });
    for (const bad of [{ allowNew: 1 }, {}, null]) expect(() => parseAllowNewPeople(bad)).toThrow();
  });

  it("accepts only the three states for a change", () => {
    expect(parsePersonAccess({ userId: "user-1", access: "allowed" })).toEqual({ userId: "user-1", access: "allowed" });
    for (const bad of [
      { userId: "user-1", access: "owner" },
      { userId: "", access: "allowed" },
      { access: "allowed" },
      null,
    ]) {
      expect(() => parsePersonAccess(bad)).toThrow();
    }
  });
});

describe("invitations to a whole server", () => {
  it("reads the kind and the role of a card, and keeps a chat card as it was", () => {
    const [server, chat] = decodeIncomingChatInvitations({
      invitations: [{ ...incoming, kind: "server", role: "admin" }, incoming],
    });
    expect(server).toMatchObject({ kind: "server", role: "admin" });
    expect(chat && "kind" in chat).toBe(false);
    expect(chat && "role" in chat).toBe(false);
  });

  it("does not take a role for a chat card, or a role that is not known", () => {
    const [chat, odd] = decodeIncomingChatInvitations({
      invitations: [
        { ...incoming, role: "admin" },
        { ...incoming, inviteId: "invite-2", kind: "server", role: "owner" },
      ],
    });
    expect(chat && "role" in chat).toBe(false);
    expect(odd?.kind).toBe("server");
    expect(odd && "role" in odd).toBe(false);
  });

  it("reads the sent list with the role, and the answer of the service for the window", () => {
    const answer = decodeServerInvitations({
      supported: true,
      invitations: [{ ...sent, kind: "server", role: "member" }],
      sent: { ...sent, kind: "server", role: "admin", state: "sent" },
      inviteUrl: "codebot://join?invite=x",
    });
    expect(answer.supported).toBe(true);
    expect(answer.invitations[0]).toMatchObject({ kind: "server", role: "member", state: "seen" });
    expect(answer.sent).toMatchObject({ role: "admin", state: "sent" });
    expect(answer.inviteUrl).toBe("codebot://join?invite=x");
    expect(decodeServerInvitations({})).toEqual({ supported: false, invitations: [] });
  });

  it("asks for a person or an email, with a role of member or admin", () => {
    expect(parseServerInvitation({ serverId: "s", action: "list" })).toEqual({ serverId: "s", action: "list" });
    expect(parseServerInvitation({ serverId: "s", action: "invite", role: "admin", userId: "u" })).toEqual({
      serverId: "s",
      action: "invite",
      role: "admin",
      userId: "u",
    });
    expect(parseServerInvitation({ serverId: "s", action: "invite", role: "member", email: "a@example.test" })).toEqual(
      {
        serverId: "s",
        action: "invite",
        role: "member",
        email: "a@example.test",
      },
    );
    for (const bad of [
      {},
      { serverId: "s", action: "invite", role: "member" },
      { serverId: "s", action: "invite", role: "owner", userId: "u" },
      { serverId: "s", action: "invite", userId: "u" },
      { serverId: "s", action: "invite", role: "member", userId: "u", email: "a@example.test" },
      { serverId: "s", action: "invite", role: "member", email: "  " },
      { serverId: "", action: "list" },
      { serverId: "s", action: "remove" },
    ]) {
      expect(() => parseServerInvitation(bad)).toThrow();
    }
  });
});
