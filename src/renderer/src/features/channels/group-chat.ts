import { INPUT_LIMITS } from "@codebot/contracts/input-limits";
import type { ChannelDraft, ChannelPerson } from "@codebot/contracts/ipc";
import type { GroupPerson } from "@codebot/ui/features/channels/GroupChatParts";

const NAME_JOINER = ", ";

export function groupChatName(typed: string, picked: readonly string[]): string {
  const own = typed.trim();
  const joined =
    own ||
    picked
      .map((name) => name.trim())
      .filter(Boolean)
      .join(NAME_JOINER);
  const characters = Array.from(joined);
  if (characters.length <= INPUT_LIMITS.agentName) return joined;
  return `${characters
    .slice(0, INPUT_LIMITS.agentName - 1)
    .join("")
    .trimEnd()}…`;
}

export interface GroupChatDraftInput {
  name: string;
  selfMemberId: string | null;
  people: readonly GroupPerson[];
  agentIds: readonly string[];
  agentNames: readonly string[];
  invitedNames?: readonly string[];
}

export function groupChatDraft(input: GroupChatDraftInput): ChannelDraft {
  const invited = input.invitedNames ?? [];
  const picked: ChannelPerson[] = input.people
    .filter((person) => person.memberId !== input.selfMemberId)
    .map((person) => ({ memberId: person.memberId, since: "start" as const }));
  const people =
    picked.length === 0 && invited.length > 0 && input.selfMemberId
      ? [{ memberId: input.selfMemberId, since: "start" as const }]
      : picked;
  const names = [...input.people.map((person) => person.name), ...invited, ...input.agentNames];
  const agents = [...new Set(input.agentIds)];
  return {
    name: groupChatName(input.name, names),
    title: "",
    instructions: "",
    members: agents.map((agentId) => ({ agentId })),
    leadAgentId: agents[0] ?? null,
    ...(people.length > 0 ? { people, talk: "people" as const } : {}),
  };
}

export function canCreateGroupChat(input: { people: number; agents: number; invited?: number }): boolean {
  return input.people + input.agents + (input.invited ?? 0) > 0;
}

export function mentionedMemberIds(text: string, people: readonly GroupPerson[]): string[] {
  const found = new Set<string>();
  let rest = text;
  // The longest name first, so that "@Ann Lee" does not also call "Ann".
  const names = [...new Set(people.map((person) => person.name.trim().toLocaleLowerCase()))]
    .filter(Boolean)
    .sort((left, right) => right.length - left.length);
  for (const name of names) {
    const escaped = name.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&").replace(/\s+/gu, "\\s+");
    const pattern = new RegExp(`(^|[\\s(\\[{,;:'"])@${escaped}(?![\\p{L}\\p{N}_])`, "giu");
    let hit = false;
    rest = rest.replace(pattern, (_match, before: string) => {
      hit = true;
      return `${before} `;
    });
    if (!hit) continue;
    for (const person of people) if (person.name.trim().toLocaleLowerCase() === name) found.add(person.memberId);
  }
  return people.map((person) => person.memberId).filter((id) => found.has(id));
}

export function typingNames(
  typing: Readonly<Record<string, number>> | undefined,
  now: number,
  selfMemberId: string | null,
  nameOf: (memberId: string) => string | undefined,
): string[] {
  return Object.entries(typing ?? {}).flatMap(([memberId, until]) => {
    const name = until > now && memberId !== selfMemberId ? nameOf(memberId) : undefined;
    return name ? [name] : [];
  });
}

export function peopleAfterAdd(
  current: readonly ChannelPerson[],
  added: readonly string[],
  showEarlier: boolean,
): ChannelPerson[] {
  const known = new Set(current.map((person) => person.memberId));
  return [
    ...current.map((person) => ({ ...person })),
    ...added
      .filter((id) => !known.has(id))
      .map((memberId) => ({ memberId, ...(showEarlier ? { since: "start" as const } : {}) })),
  ];
}

export function peopleAfterRemove(current: readonly ChannelPerson[], memberId: string): ChannelPerson[] {
  return current.filter((person) => person.memberId !== memberId).map((person) => ({ ...person }));
}

export function sinceMessageTime(
  since: ChannelPerson["since"],
  messages: readonly { sequence: number; message: { createdAt: string } }[],
): string | null {
  if (since === undefined || since === "start") return null;
  return messages.find((entry) => entry.sequence >= since)?.message.createdAt ?? null;
}
