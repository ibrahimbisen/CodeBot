import type { TeamPresenceMember } from "@codebot/contracts/ipc";
import { PersonAvatar } from "../channels/PersonAvatar";

/** The round person avatar, the same as in group chats: the member's own photo, else initials in their color. */
export function TeamPersonAvatar(props: { member: TeamPresenceMember; large?: boolean }) {
  return (
    <PersonAvatar
      large={props.large}
      person={{
        memberId: props.member.id,
        name: props.member.name?.trim() || props.member.username,
        avatarUrl: props.member.avatarUrl,
      }}
    />
  );
}

/** The seed of the color of a person. It is the member id, as in group chats, so the color is the same everywhere. */
export function teamMemberSeed(member: TeamPresenceMember): string {
  return member.id;
}

export function teamMemberName(member: TeamPresenceMember): string {
  return member.name?.trim() || member.email || member.username;
}
