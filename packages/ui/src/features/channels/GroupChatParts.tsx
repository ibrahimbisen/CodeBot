import { Item, ItemContent, ItemDescription, ItemMedia, ItemTitle } from "@codebot/ui";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";
import { TypingDots } from "../../components/TypingDots";
import { useText } from "../../text";
import { PersonAvatar } from "./PersonAvatar";

export interface GroupPerson {
  memberId: string;
  name: string;
  email?: string | null | undefined;
  avatarName?: string | undefined;
  avatarUrl?: string | null | undefined;
  online?: boolean | undefined;
}

export function GroupPersonAvatar(props: {
  person: Pick<GroupPerson, "memberId" | "name" | "avatarName" | "avatarUrl">;
}): JSX.Element {
  return (
    <span class="group-person-avatar" aria-hidden="true">
      <PersonAvatar
        person={{
          memberId: props.person.memberId,
          name: props.person.avatarName ?? props.person.name,
          avatarUrl: props.person.avatarUrl,
        }}
      />
    </span>
  );
}

interface GroupPersonRowProps {
  person: GroupPerson;
  description?: string | undefined;
  badge?: JSX.Element;
  leading?: JSX.Element;
  actions?: JSX.Element;
}

export function GroupPersonRow(props: GroupPersonRowProps): JSX.Element {
  return (
    <Item size="compact" class="channel-member group-person-row">
      <Show when={props.leading}>{props.leading}</Show>
      <ItemMedia>
        <GroupPersonAvatar person={props.person} />
      </ItemMedia>
      <ItemContent>
        <ItemTitle>
          <span dir="auto">{props.person.name}</span>
          <Show when={props.person.online}>
            <span class="group-person-online" role="img" aria-label={useText().t("channel.group.online")} />
          </Show>
          <Show when={props.badge}>{props.badge}</Show>
        </ItemTitle>
        <Show when={props.description}>
          <ItemDescription>{props.description}</ItemDescription>
        </Show>
      </ItemContent>
      <Show when={props.actions}>{props.actions}</Show>
    </Item>
  );
}

export function GroupTypingLine(props: { names: readonly string[] }): JSX.Element {
  const { t, format } = useText();
  return (
    <div class="group-typing-line" role="status" aria-live="polite">
      <Show when={props.names.length > 0}>
        <TypingDots class="team-typing-dots" />
        <span>
          {props.names.length === 1
            ? t("channel.group.typing.one", { name: props.names[0] ?? "" })
            : t("channel.group.typing.many", { names: format.list(props.names) })}
        </span>
      </Show>
    </div>
  );
}
