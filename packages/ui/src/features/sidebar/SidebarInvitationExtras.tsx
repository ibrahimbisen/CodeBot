import { Button, X } from "@codebot/ui";
import { onSettled, Show } from "solid-js";
import { useText } from "../../text";
import { ChannelAvatar } from "../channels/ChannelAvatar";
import type { SidebarInvitation } from "./SidebarInvitationCard";

export interface SidebarInvitationMore {
  count: number;
  expanded: boolean;
  onToggle: () => void;
}

export interface SidebarInvitationNotice {
  kind: "declined" | "blocked" | "takenBack" | "invalid";
  name: string;
  pending: boolean;
  error: string | null;
}

export function SidebarInvitationMoreButton(props: { more: SidebarInvitationMore }) {
  const { t } = useText();
  return (
    <Button
      type="button"
      variant="ghost"
      size="sm"
      class="sidebar-invitation-more"
      aria-expanded={props.more.expanded ? "true" : "false"}
      onClick={props.more.onToggle}
    >
      {props.more.expanded
        ? t("chat-invitations.card.fewer")
        : t("chat-invitations.card.more", { count: props.more.count })}
    </Button>
  );
}

export function SidebarInvitationNoticeRow(props: {
  notice: SidebarInvitationNotice;
  onBlock?: (() => void) | undefined;
  onDismiss?: (() => void) | undefined;
}) {
  const { t } = useText();
  const text = () => {
    if (props.notice.kind === "invalid") return t("chat-invitations.card.invalid");
    if (props.notice.kind === "takenBack") return t("chat-invitations.card.takenBack");
    if (props.notice.kind === "blocked") return t("chat-invitations.card.blocked", { name: props.notice.name });
    return t("chat-invitations.card.declined");
  };
  let row: HTMLDivElement | undefined;
  onSettled(() => {
    const active = document.activeElement;
    if (props.notice.kind !== "declined" || (active !== null && active !== document.body)) return;
    row?.querySelector<HTMLElement>("[data-invitation-block]")?.focus();
  });
  return (
    <div class="sidebar-invitation-notice" role="status" ref={(element) => (row = element)}>
      <span class="sidebar-invitation-notice-text" dir="auto">
        {text()}
      </span>
      <Show when={props.notice.kind === "declined" && props.onBlock}>
        <Button
          type="button"
          size="sm"
          variant="secondary"
          loading={props.notice.pending}
          disabled={props.notice.pending}
          data-invitation-block=""
          onClick={() => props.onBlock?.()}
        >
          {t("chat-invitations.card.block", { name: props.notice.name })}
        </Button>
      </Show>
      <Button
        type="button"
        variant="ghost"
        size="icon-sm"
        class="sidebar-invitation-notice-close"
        aria-label={t("common.close")}
        onClick={() => props.onDismiss?.()}
      >
        <X class="size-3.5" aria-hidden="true" />
      </Button>
      <Show when={props.notice.error}>
        {(error) => (
          <span class="sidebar-invitation-error" role="alert">
            {error()}
          </span>
        )}
      </Show>
    </div>
  );
}

export function SidebarInvitationCompact(props: { invitation: SidebarInvitation; count: number; onOpen: () => void }) {
  const { t } = useText();
  const label = () =>
    props.count > 1
      ? `${t("guest-chat.invite.label", { name: props.invitation.chatName })}. ${t("chat-invitations.card.more", { count: props.count - 1 })}`
      : t("guest-chat.invite.label", { name: props.invitation.chatName });
  return (
    <Button
      type="button"
      variant="ghost"
      class="sidebar-invitation-compact"
      aria-label={label()}
      onClick={props.onOpen}
    >
      <span class="sidebar-invitation-logo">
        <ChannelAvatar
          members={[]}
          agents={[]}
          layout="cluster"
          channelId={props.invitation.inviteId}
          name={props.invitation.chatName}
          host={{
            memberId: `host:${props.invitation.inviteId}`,
            name: props.invitation.hostName.trim().slice(0, 1),
            avatarUrl: props.invitation.hostAvatarUrl,
          }}
        />
      </span>
    </Button>
  );
}
