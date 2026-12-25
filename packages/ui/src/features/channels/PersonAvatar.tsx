import { avatarHeadColor } from "@codebot/ui/bloub-avatar";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";
import { UserRound } from "../../icons";
import { UserAvatar } from "../../user-avatar";

export interface PersonProfile {
  memberId: string;
  name?: string | undefined;
  avatarUrl?: string | null | undefined;
}

export function PersonAvatar(props: { person: PersonProfile; large?: boolean | undefined }): JSX.Element {
  const name = () => props.person.name?.trim() ?? "";
  const avatarUrl = () => props.person.avatarUrl ?? null;
  return (
    <span
      class={["person-avatar", { large: Boolean(props.large) }]}
      style={{ "--person-avatar-hue": avatarHeadColor(props.person.memberId, null) }}
      aria-hidden="true"
    >
      <Show when={name() || avatarUrl()} fallback={<UserRound />}>
        <UserAvatar class="person-avatar-face" user={{ name: name(), email: "", avatarUrl: avatarUrl() }} decorative />
      </Show>
    </span>
  );
}
