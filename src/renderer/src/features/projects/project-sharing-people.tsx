import type { TeamMemberSummary } from "@codebot/contracts/ipc";
import { UserAvatar } from "@codebot/ui";

export function memberLabel(members: readonly TeamMemberSummary[], memberId: string): string {
  const found = members.find((member) => member.id === memberId);
  return found?.name?.trim() || found?.username || memberId;
}

export function ShareAvatar(props: { member: TeamMemberSummary | undefined; name: string }) {
  return (
    <UserAvatar
      class="project-share-avatar"
      decorative
      user={{
        name: props.member?.name ?? props.name,
        email: props.member?.email ?? props.member?.username ?? props.name,
        avatarUrl: props.member?.avatarUrl ?? null,
      }}
    />
  );
}
