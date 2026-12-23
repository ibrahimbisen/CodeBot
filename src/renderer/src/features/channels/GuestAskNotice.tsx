import { Button, ConfirmDialog, Lock } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createEffect, createStore, Show } from "solid-js";
import { isOpenInvite } from "./channel-invites";
import { useChannels } from "./channels-context";

/**
 * Tells the owner of a group chat that the invited people of this chat cannot see or ask its agents, and lets the
 * owner allow it. The permission stays off until the owner allows it.
 */
export function GuestAskNotice(props: { channelId: string }) {
  const channels = useChannels();
  const { t } = useText();
  const [state, setState] = createStore<{ asking: boolean; error: string | null }>({ asking: false, error: null });
  const channel = () => {
    const page = channels.state.page;
    return page?.channel.id === props.channelId ? page.channel : null;
  };
  const shared = () => {
    const found = channel();
    return Boolean(
      channels.groupChatSupported() &&
        channels.invites.supported() &&
        found &&
        !found.archived &&
        found.members.length > 0 &&
        (found.people?.length ?? 0) > 0,
    );
  };
  // A change of the people or the agents reads the invitations and the permission again.
  createEffect(
    () => {
      if (!shared()) return null;
      const found = channel();
      return [props.channelId, found?.people?.length, found?.members.length].join(":");
    },
    (key) => {
      if (key) void channels.invites.load(props.channelId);
    },
  );
  const closed = () => {
    if (!shared()) return false;
    const access = channels.invites.access(props.channelId);
    return (
      access.canSetAgents &&
      !access.mayAskAgents &&
      (channels.invites.guests(props.channelId).length > 0 || channels.invites.list(props.channelId).some(isOpenInvite))
    );
  };
  async function allow(): Promise<void> {
    setState((draft) => {
      draft.asking = false;
      draft.error = null;
    });
    const result = await channels.invites.setAgents(props.channelId, true);
    if (!result.ok)
      setState((draft) => {
        draft.error = result.message;
      });
  }
  return (
    <Show when={closed()}>
      <div class="group-offline guest-chat-offline guest-ask-notice" role="status">
        <Lock aria-hidden="true" />
        <span>{state.error ?? t("channel.group.guest.agents.closed")}</span>
        <Button
          type="button"
          size="sm"
          variant="secondary"
          onClick={() =>
            setState((draft) => {
              draft.asking = true;
            })
          }
        >
          {t("channel.group.guest.agents.confirm")}
        </Button>
      </div>
      <ConfirmDialog
        open={state.asking}
        tone="default"
        title={t("channel.group.guest.agents.confirmTitle")}
        description={t("channel.group.guest.agents.confirmBody")}
        confirmLabel={t("channel.group.guest.agents.confirm")}
        onCancel={() =>
          setState((draft) => {
            draft.asking = false;
          })
        }
        onConfirm={() => allow()}
      />
    </Show>
  );
}
