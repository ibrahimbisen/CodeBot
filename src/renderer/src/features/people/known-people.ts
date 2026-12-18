import type { TeamInviteSummary, TeamPresenceMember } from "@codebot/contracts/ipc";
import { normalizeEmailAddress } from "@codebot/contracts/validation";

export interface KnownPerson {
  email: string;
  name: string | null;
  avatarUrl: string | null;
}

export interface KnownPeopleSource {
  members: readonly Pick<TeamPresenceMember, "email" | "name" | "avatarUrl" | "disabled">[];
  invites: readonly Pick<TeamInviteSummary, "email">[];
}

export interface PersonSuggestions {
  known: KnownPerson[];
  invite: string | null;
}

export const PERSON_SUGGESTION_LIMIT = 6;

export function collectKnownPeople(sources: readonly KnownPeopleSource[], ownEmail: string | null): KnownPerson[] {
  const own = ownEmail ? normalizeEmailAddress(ownEmail) : null;
  const people = new Map<string, KnownPerson>();
  const add = (address: string | null, name: string | null, avatarUrl: string | null) => {
    const email = address ? normalizeEmailAddress(address) : null;
    if (!email || email === own) return;
    const held = people.get(email);
    people.set(email, {
      email,
      name: held?.name ?? (name?.trim() || null),
      avatarUrl: held?.avatarUrl ?? avatarUrl,
    });
  };
  for (const source of sources) {
    for (const member of source.members) if (!member.disabled) add(member.email, member.name, member.avatarUrl ?? null);
  }
  for (const source of sources) for (const invite of source.invites) add(invite.email, null, null);
  return [...people.values()];
}

export function personMatchRank(query: string, name: string | null, email: string | null): number | null {
  const typed = query.trim().toLowerCase();
  if (!typed) return null;
  const words = (name ?? "").toLowerCase().split(/\s+/u);
  const address = (email ?? "").toLowerCase();
  if (address.startsWith(typed) || words.some((word) => word.startsWith(typed))) return 0;
  return (name ?? "").toLowerCase().includes(typed) || address.includes(typed) ? 1 : null;
}

export function suggestPeople(input: {
  query: string;
  known: readonly KnownPerson[];
  taken: ReadonlySet<string>;
}): PersonSuggestions {
  const typed = normalizeEmailAddress(input.query);
  const matches = input.known
    .flatMap((person) => {
      const rank = input.taken.has(person.email) ? null : personMatchRank(input.query, person.name, person.email);
      return rank === null ? [] : [{ person, rank: person.email === typed ? -1 : rank }];
    })
    .sort((left, right) => left.rank - right.rank || left.person.email.localeCompare(right.person.email))
    .slice(0, PERSON_SUGGESTION_LIMIT)
    .map(({ person }) => person);
  const isNew = typed !== null && !input.taken.has(typed) && !matches.some((person) => person.email === typed);
  return { known: matches, invite: isNew ? typed : null };
}

export function mergeContacts(known: readonly KnownPerson[], contacts: readonly KnownPerson[]): KnownPerson[] {
  if (contacts.length === 0) return [...known];
  const byEmail = new Map(known.map((person) => [person.email, person]));
  for (const contact of contacts) {
    const held = byEmail.get(contact.email);
    byEmail.set(contact.email, {
      email: contact.email,
      name: held?.name ?? contact.name,
      avatarUrl: held?.avatarUrl ?? contact.avatarUrl,
    });
  }
  return [...byEmail.values()];
}
