import { Button } from "@codebot/ui";
import { Show } from "solid-js";
import { useText } from "../../text";
import { ChannelAvatar } from "../channels/ChannelAvatar";

export interface SidebarInvitation {
  inviteId: string;
  chatName: string;
  hostName: string;
  hostAvatarUrl: string | null;
  pending: "accept" | "decline" | null;
  error: string | null;
}

export function SidebarInvitationCard(props: {
  invitation: SidebarInvitation;
  onAccept: () => void;
  onDecline: () => void;
}) {
  const { t } = useText();
  const busy = () => props.invitation.pending !== null;
  return (
    <section
      class="sidebar-invitation-card"
      aria-label={t("guest-chat.invite.label", { name: props.invitation.chatName })}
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
      <span class="sidebar-invitation-copy">
        <strong dir="auto">{props.invitation.chatName}</strong>
        <span dir="auto">{t("guest-chat.invite.from", { host: props.invitation.hostName })}</span>
      </span>
      <Show when={props.invitation.error}>
        {(error) => (
          <span class="sidebar-invitation-error" role="alert">
            {error()}
          </span>
        )}
      </Show>
      <span class="sidebar-invitation-actions">
        <Button
          type="button"
          size="sm"
          loading={props.invitation.pending === "accept"}
          disabled={busy()}
          onClick={props.onAccept}
        >
          {t("guest-chat.invite.accept")}
        </Button>
        <Button
          type="button"
          size="sm"
          variant="secondary"
          loading={props.invitation.pending === "decline"}
          disabled={busy()}
          onClick={props.onDecline}
        >
          {t("guest-chat.invite.decline")}
        </Button>
      </span>
    </section>
  );
}
