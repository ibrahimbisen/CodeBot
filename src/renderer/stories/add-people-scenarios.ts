import type {
  ChannelInvitation,
  ChannelInvitations,
  ChannelInvitationsInput,
  ChatInvitationDelivery,
  ChatInvitationState,
  DirectoryPerson,
  PeopleDirectory,
} from "@codebot/contracts/chat-invitations";
import type { CodeBotDesktopApi } from "@codebot/contracts/ipc";
import { createMockCodeBot, type MockCodeBotOptions } from "../src/preview/mock-codebot";

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

const FIRST = [
  "Dana",
  "Sam",
  "Jordan",
  "Lee",
  "Toni",
  "Robin",
  "Kim",
  "Alex",
  "Maria",
  "Noor",
  "Chen",
  "Priya",
  "Omar",
  "Lena",
  "Tariq",
];
const LAST = [
  "Okafor",
  "Carter",
  "Reyes",
  "Park",
  "Berg",
  "Ivanova",
  "Haddad",
  "Nakamura",
  "Silva",
  "Kowalski",
  "Mbeki",
  "Larsen",
  "Moreau",
  "Gupta",
];

export function fakePeople(count: number, unconfirmedEvery = 0): DirectoryPerson[] {
  return Array.from({ length: count }, (_, index) => {
    const first = FIRST[index % FIRST.length] ?? "Pat";
    const last = LAST[Math.floor(index / FIRST.length) % LAST.length] ?? "Doe";
    const number = Math.floor(index / (FIRST.length * LAST.length));
    const handle = `${first}.${last}${number > 0 ? number : ""}`.toLowerCase();
    return {
      userId: `person-${index}`,
      email: `${handle}@example.com`,
      name: `${first} ${last}${number > 0 ? ` ${number + 1}` : ""}`,
      avatarUrl: null,
      known: index % 3 === 0,
      unconfirmed: unconfirmedEvery > 0 && index % unconfirmedEvery === unconfirmedEvery - 1,
    };
  });
}

export const THREE_PEOPLE: DirectoryPerson[] = [
  {
    userId: "p-dana",
    email: "dana@example.com",
    name: "Dana Okafor",
    avatarUrl: null,
    known: true,
    unconfirmed: false,
  },
  {
    userId: "p-jordan",
    email: "jordan@example.com",
    name: "Jordan Reyes",
    avatarUrl: null,
    known: false,
    unconfirmed: false,
  },
  { userId: "p-lee", email: "lee@example.com", name: "Lee Park", avatarUrl: null, known: false, unconfirmed: true },
];

export const LONG_PEOPLE: DirectoryPerson[] = [
  {
    userId: "p-long-1",
    email: "alexandria.montgomery-fitzgerald.the.third@a-very-long-company-domain-name.example.com",
    name: "Alexandria Montgomery-Fitzgerald the Third of Westmoreland",
    avatarUrl: null,
    known: true,
    unconfirmed: false,
  },
  {
    userId: "p-long-2",
    email: "ola@example.com",
    name: "Ola",
    avatarUrl: null,
    known: false,
    unconfirmed: true,
  },
  ...THREE_PEOPLE.slice(0, 1),
];

export interface SeedInvitation {
  email: string;
  name: string | null;
  userId: string | null;
  state: ChatInvitationState;
  ageMs: number;
  delivery: ChatInvitationDelivery;
}

export const EVERY_STATE: SeedInvitation[] = [
  { email: "sam@example.com", name: "Sam Carter", userId: "p-sam", state: "sent", ageMs: 20_000, delivery: "app" },
  {
    email: "toni@example.com",
    name: "Toni Berg",
    userId: "p-toni",
    state: "delivered",
    ageMs: 3 * HOUR,
    delivery: "app",
  },
  {
    email: "dana@example.com",
    name: "Dana Okafor",
    userId: "p-dana",
    state: "seen",
    ageMs: 40 * MINUTE,
    delivery: "app",
  },
  { email: "kim@example.com", name: "Kim Haddad", userId: "p-kim", state: "sent", ageMs: 2 * HOUR, delivery: "app" },
  { email: "robin@example.com", name: null, userId: null, state: "sent", ageMs: 2 * HOUR, delivery: "email" },
  { email: "avery@example.com", name: null, userId: null, state: "sent", ageMs: 30 * MINUTE, delivery: "link" },
  {
    email: "jordan@example.com",
    name: "Jordan Reyes",
    userId: "p-jordan",
    state: "declined",
    ageMs: DAY,
    delivery: "app",
  },
  { email: "lee@example.com", name: "Lee Park", userId: "p-lee", state: "expired", ageMs: 31 * DAY, delivery: "app" },
];

export interface Scenario {
  directory: "ok" | "old" | "offline";
  people: DirectoryPerson[];
  invitations: SeedInvitation[];
  sendMs: number;
  failWith: string | null;
  delivery: ChatInvitationDelivery;
  host: "new" | "old";
}

export const DEFAULT_SCENARIO: Scenario = {
  directory: "ok",
  people: THREE_PEOPLE,
  invitations: [],
  sendMs: 150,
  failWith: null,
  delivery: "email",
  host: "new",
};

declare global {
  interface Window {
    eiScenario?: Scenario;
  }
}

export function scenarioMock(scenario: Scenario) {
  window.eiScenario = scenario;
  const live = (): Scenario => window.eiScenario ?? scenario;
  let sequence = 0;
  const entries = new Map<string, ChannelInvitation[]>();
  const seeded = (channelId: string) => {
    const held = entries.get(channelId);
    if (held) return held;
    const now = Date.now();
    const made = live().invitations.map((seed): ChannelInvitation => {
      sequence += 1;
      const inviteId = `seed-${sequence}`;
      return {
        inviteId,
        email: seed.email,
        expiresAt: new Date(now + 20 * DAY).toISOString(),
        expired: seed.state === "expired",
        showEarlier: false,
        state: seed.state,
        stateAt: now - seed.ageMs,
        delivery: seed.delivery,
        ...(seed.userId ? { userId: seed.userId } : {}),
        ...(seed.name ? { name: seed.name } : {}),
        ...(seed.state === "sent" || seed.state === "delivered" || seed.state === "seen"
          ? { inviteUrl: `https://account.example.test/join#invite=${inviteId}` }
          : {}),
      };
    });
    entries.set(channelId, made);
    return made;
  };
  return (options?: MockCodeBotOptions) => {
    const mock = createMockCodeBot(options);
    const base = mock.api;
    const answer = (channelId: string): ChannelInvitations => ({
      invites: structuredClone(seeded(channelId)),
      guests: [],
      mayAskAgents: false,
      canManage: true,
      canSetAgents: true,
    });
    const channelInvitations = async (input: ChannelInvitationsInput): Promise<ChannelInvitations> => {
      const current = live();
      if (current.host === "old") throw new Error("This server does not support group chats. Update CodeBot.");
      const list = seeded(input.channelId);
      if (input.action === "cancel") {
        entries.set(
          input.channelId,
          list.filter((entry) => entry.inviteId !== input.inviteId),
        );
        return answer(input.channelId);
      }
      if (input.action === "invite") {
        await new Promise((resolve) => setTimeout(resolve, current.sendMs));
        if (current.failWith) throw new Error(current.failWith);
        sequence += 1;
        const inviteId = `sent-${sequence}`;
        const email =
          "email" in input
            ? input.email
            : (current.people.find((p) => p.userId === input.userId)?.email ?? "x@example.com");
        const person = "userId" in input ? current.people.find((p) => p.userId === input.userId) : undefined;
        const delivery: ChatInvitationDelivery = "userId" in input ? "app" : current.delivery;
        entries.set(input.channelId, [
          ...list.filter((entry) => entry.email !== email),
          {
            inviteId,
            email,
            expiresAt: new Date(Date.now() + 30 * DAY).toISOString(),
            expired: false,
            showEarlier: input.showEarlier,
            state: "sent",
            stateAt: Date.now(),
            delivery,
            ...("userId" in input ? { userId: input.userId } : {}),
            ...(person?.name ? { name: person.name } : {}),
            ...(delivery === "link" ? { inviteUrl: `https://account.example.test/join#invite=${inviteId}` } : {}),
          },
        ]);
        return { ...answer(input.channelId), sentInviteId: inviteId };
      }
      return answer(input.channelId);
    };
    const directory = async (): Promise<PeopleDirectory> => {
      const current = live();
      if (current.directory === "offline") throw new Error("offline");
      if (current.directory === "old") return { scope: "none", truncated: false, people: [] };
      return { scope: "known", truncated: false, people: structuredClone(current.people) };
    };
    const api: CodeBotDesktopApi = {
      ...base,
      agent: { ...base.agent, channelInvitations },
      host: { ...base.host, listInvites: async () => [] },
      servers: { ...base.servers, listInvites: async () => [] },
      chatInvitations: { ...base.chatInvitations, directory },
    };
    return { ...mock, api };
  };
}
