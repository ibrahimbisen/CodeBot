import type { DirectoryPerson } from "@codebot/contracts/chat-invitations";
import { normalizeEmailAddress } from "@codebot/contracts/validation";
import { type KnownPerson, personMatchRank } from "./known-people";

export type InvitableGroup = "known" | "codebot";

export interface InvitablePerson {
  key: string;
  email: string;
  name: string | null;
  avatarUrl: string | null;
  userId: string | null;
  group: InvitableGroup;
  unconfirmed: boolean;
  /** Only the owner of the service sees this: the account waits for the owner's decision. */
  notAllowed?: true;
}

export interface InviteSources {
  directory: readonly DirectoryPerson[];
  known: readonly KnownPerson[];
  earlier: readonly KnownPerson[];
  ownEmail: string | null;
  taken: ReadonlySet<string>;
}

function emailOf(address: string): string {
  return normalizeEmailAddress(address) ?? address.trim().toLowerCase();
}

function label(person: Pick<InvitablePerson, "name" | "email">): string {
  return (person.name ?? person.email).toLowerCase();
}

export function compareInvitable(left: InvitablePerson, right: InvitablePerson): number {
  if (left.group !== right.group) return left.group === "known" ? -1 : 1;
  return label(left).localeCompare(label(right)) || left.email.localeCompare(right.email);
}

export function mergeInvitablePeople(sources: InviteSources): InvitablePerson[] {
  const own = sources.ownEmail ? emailOf(sources.ownEmail) : null;
  const byEmail = new Map<string, InvitablePerson>();
  const byUser = new Map<string, InvitablePerson>();
  const put = (person: InvitablePerson) => {
    const held = byEmail.get(person.email) ?? (person.userId ? byUser.get(person.userId) : undefined);
    if (!held) {
      byEmail.set(person.email, person);
      if (person.userId) byUser.set(person.userId, person);
      return;
    }
    held.name = held.name ?? person.name;
    held.avatarUrl = held.avatarUrl ?? person.avatarUrl;
    held.userId = held.userId ?? person.userId;
    held.unconfirmed = held.unconfirmed || person.unconfirmed;
    if (person.notAllowed) held.notAllowed = true;
    if (person.group === "known") held.group = "known";
    if (held.userId) byUser.set(held.userId, held);
  };
  for (const person of sources.directory) {
    put({
      key: `person:${person.userId}`,
      email: emailOf(person.email),
      name: person.name?.trim() || null,
      avatarUrl: person.avatarUrl,
      userId: person.userId,
      group: person.known ? "known" : "codebot",
      unconfirmed: person.unconfirmed,
      ...(person.access === "waiting" || person.access === "refused" ? { notAllowed: true as const } : {}),
    });
  }
  for (const person of [...sources.known, ...sources.earlier]) {
    put({
      key: `email:${emailOf(person.email)}`,
      email: emailOf(person.email),
      name: person.name,
      avatarUrl: person.avatarUrl,
      userId: null,
      group: "known",
      unconfirmed: false,
    });
  }
  return [...byEmail.values()]
    .filter((person) => person.email !== own && !sources.taken.has(person.email))
    .sort(compareInvitable);
}

export type InviteRowKind = "member" | "person" | "typed";

export interface InviteRow {
  key: string;
  kind: InviteRowKind;
  memberId: string | null;
  userId: string | null;
  email: string | null;
  name: string;
  avatarUrl: string | null;
  group: InvitableGroup | "typed";
  unconfirmed: boolean;
  notAllowed?: true;
}

export interface TeamMemberCandidate {
  memberId: string;
  name: string;
  email?: string | null | undefined;
  avatarUrl?: string | null | undefined;
}

export interface InviteRows {
  rows: InviteRow[];
  typedEmail: string | null;
  alreadyIn: boolean;
}

export function buildInviteRows(input: {
  members: readonly TeamMemberCandidate[];
  people: readonly InvitablePerson[];
  search: string;
  taken: ReadonlySet<string>;
}): InviteRows {
  const memberEmails = new Set(input.members.flatMap((member) => (member.email ? [emailOf(member.email)] : [])));
  const memberRows: InviteRow[] = input.members.map((member) => ({
    key: `member:${member.memberId}`,
    kind: "member",
    memberId: member.memberId,
    userId: null,
    email: member.email ? emailOf(member.email) : null,
    name: member.name,
    avatarUrl: member.avatarUrl ?? null,
    group: "known",
    unconfirmed: false,
  }));
  const personRows: InviteRow[] = input.people
    .filter((person) => !memberEmails.has(person.email))
    .map((person) => ({
      key: person.key,
      kind: "person",
      memberId: null,
      userId: person.userId,
      email: person.email,
      name: person.name ?? person.email,
      avatarUrl: person.avatarUrl,
      group: person.group,
      unconfirmed: person.unconfirmed,
      ...(person.notAllowed ? { notAllowed: true as const } : {}),
    }));
  const typed = input.search.trim();
  if (!typed) return { rows: orderRows([...memberRows, ...personRows]), typedEmail: null, alreadyIn: false };
  const ranked = [...memberRows, ...personRows].flatMap((row) => {
    const rank = personMatchRank(typed, row.name === row.email ? null : row.name, row.email);
    return rank === null ? [] : [{ row, rank }];
  });
  const complete = normalizeEmailAddress(typed);
  const exact = ranked.findIndex(({ row }) => row.email === complete);
  const alreadyIn = complete !== null && input.taken.has(complete);
  const rows = orderRows(
    ranked.sort((left, right) => left.rank - right.rank).map(({ row }) => row),
    true,
  );
  const isNew = complete !== null && exact < 0 && !alreadyIn;
  return {
    rows: isNew
      ? [
          ...rows,
          {
            key: `typed:${complete}`,
            kind: "typed",
            memberId: null,
            userId: null,
            email: complete,
            name: complete,
            avatarUrl: null,
            group: "typed",
            unconfirmed: false,
          },
        ]
      : rows,
    typedEmail: complete,
    alreadyIn,
  };
}

const GROUP_ORDER: Record<InviteRow["group"], number> = { known: 0, codebot: 1, typed: 2 };

function orderRows(rows: InviteRow[], keepRank = false): InviteRow[] {
  if (keepRank) return rows;
  return rows.sort(
    (left, right) =>
      GROUP_ORDER[left.group] - GROUP_ORDER[right.group] ||
      left.name.toLowerCase().localeCompare(right.name.toLowerCase()) ||
      (left.email ?? "").localeCompare(right.email ?? ""),
  );
}

export function sortRowsByOrder(rows: readonly InviteRow[], order: readonly string[]): InviteRow[] {
  const index = new Map(order.map((key, position) => [key, position]));
  return [...rows].sort(
    (left, right) =>
      (index.get(left.key) ?? Number.MAX_SAFE_INTEGER) - (index.get(right.key) ?? Number.MAX_SAFE_INTEGER),
  );
}

export function enterTarget(result: InviteRows, search: string): InviteRow | null {
  const first = result.rows[0];
  if (!search.trim() || !first) return null;
  const typedInFull = result.typedEmail !== null && first.email === result.typedEmail;
  if (typedInFull && first.unconfirmed) return { ...first, userId: null };
  return typedInFull || result.rows.length === 1 ? first : null;
}
