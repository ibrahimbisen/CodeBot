import { Alert, AlertDescription, Button, CopyButton, Dialog, IconButton, X } from "@codebot/ui";
import { GroupPersonRow } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import { createStore, For, onSettled, Show } from "solid-js";
import { createShareLink, ShareLinkChoices, ShareLinkToggle } from "../people/ShareLinkButtons";
import { useChannels } from "./channels-context";

export function ChannelInviteRows(props: { channelId: string }) {
  const { invites, state: channelState } = useChannels();
  const { t, format } = useText();
  const chatName = () =>
    channelState.page?.channel.id === props.channelId
      ? channelState.page.channel.name
      : t("channel.group.invite.thisChat");
  const [state, setState] = createStore<{ pending: string | null; error: string | null }>({
    pending: null,
    error: null,
  });
  onSettled(() => {
    void invites.load(props.channelId);
  });
  async function run(inviteId: string, work: () => Promise<string | null>): Promise<void> {
    setState((draft) => {
      Object.assign(draft, { pending: inviteId, error: null });
    });
    const error = await work();
    setState((draft) => {
      Object.assign(draft, { pending: null, error });
    });
  }
  const renew = (inviteId: string, email: string, showEarlier: boolean) =>
    run(inviteId, async () => (await invites.add(props.channelId, [email], showEarlier))[0]?.message ?? null);
  const cancel = (inviteId: string) =>
    run(inviteId, async () => {
      const result = await invites.cancel(props.channelId, inviteId);
      return result.ok ? null : result.message;
    });
  return (
    <Show when={invites.list(props.channelId).length > 0 || state.error}>
      <section class="channel-picker group-invites" aria-label={t("channel.group.invite.title")}>
        <h3 class="group-section-title">{t("channel.group.invite.title")}</h3>
        <Show when={state.error}>
          {(message) => (
            <Alert tone="danger" role="alert" class="group-people-alert">
              <AlertDescription>{message()}</AlertDescription>
            </Alert>
          )}
        </Show>
        <div class="group-people-list">
          <For each={invites.list(props.channelId)} keyed={(invite) => invite.inviteId}>
            {(invite) => {
              const share = createShareLink({
                link: () => invites.link(invite().inviteId) ?? "",
                chatName,
                email: () => invite().email,
              });
              return (
                <div class="group-person-entry">
                  <GroupPersonRow
                    person={{ memberId: invite().email, name: invite().email }}
                    description={
                      invite().expired
                        ? t("channel.group.invite.expired")
                        : t("channel.group.invite.until", {
                            time: format.date(new Date(invite().expiresAt), {
                              month: "short",
                              day: "numeric",
                              hour: "2-digit",
                              minute: "2-digit",
                            }),
                          })
                    }
                    actions={
                      <span class="group-person-confirm">
                        <Show
                          when={invite().expired ? null : invites.link(invite().inviteId)}
                          fallback={
                            <Button
                              type="button"
                              size="sm"
                              variant="secondary"
                              loading={state.pending === invite().inviteId}
                              disabled={state.pending !== null}
                              onClick={() => void renew(invite().inviteId, invite().email, invite().showEarlier)}
                            >
                              {t("channel.group.invite.newLink")}
                            </Button>
                          }
                        >
                          {(link) => (
                            <>
                              <CopyButton
                                size="sm"
                                variant="secondary"
                                value={link()}
                                label={t("server.invite.copyLink")}
                                aria-label={t("channel.group.invite.copyFor", { email: invite().email })}
                                onCopyError={() =>
                                  setState((draft) => {
                                    draft.error = t("server.settings.copyFailed");
                                  })
                                }
                              />
                              <ShareLinkToggle share={share} />
                            </>
                          )}
                        </Show>
                        <IconButton
                          label={t("channel.group.invite.cancel", { email: invite().email })}
                          variant="ghost"
                          class="group-person-remove"
                          disabled={state.pending !== null}
                          onClick={() => void cancel(invite().inviteId)}
                        >
                          <X />
                        </IconButton>
                      </span>
                    }
                  />
                  <ShareLinkChoices share={share} />
                </div>
              );
            }}
          </For>
        </div>
        <Show when={invites.list(props.channelId).length > 0}>
          <p class="group-chat-hint">{t("channel.group.invite.note")}</p>
        </Show>
      </section>
    </Show>
  );
}

export function ChannelInvitesDialog() {
  const { invites } = useChannels();
  const { t } = useText();
  return (
    <Show when={invites.shared()}>
      {(shared) => (
        <Dialog.Root
          open
          onOpenChange={(open) => {
            if (!open) invites.closeShared();
          }}
        >
          <Dialog.Portal>
            <Dialog.Overlay class="channel-dialog-backdrop">
              <Dialog.Content class="channel-create-dialog group-chat-dialog group-people-dialog">
                <header class="channel-dialog-header">
                  <Dialog.Title>{t("channel.group.invite.sendTitle")}</Dialog.Title>
                  <IconButton label={t("channel.group.invite.close")} variant="ghost" onClick={invites.closeShared}>
                    <X />
                  </IconButton>
                </header>
                <div class="group-chat-body group-people-body">
                  <For each={shared().failed}>
                    {(failed) => (
                      <Alert tone="danger" role="alert" class="group-people-alert">
                        <AlertDescription>
                          {t("channel.group.invite.notMade", { email: failed.email, reason: failed.message })}
                        </AlertDescription>
                      </Alert>
                    )}
                  </For>
                  <ChannelInviteRows channelId={shared().channelId} />
                </div>
                <footer class="channel-editor-footer">
                  <span />
                  <Button type="button" onClick={invites.closeShared}>
                    {t("channel.group.invite.done")}
                  </Button>
                </footer>
              </Dialog.Content>
            </Dialog.Overlay>
          </Dialog.Portal>
        </Dialog.Root>
      )}
    </Show>
  );
}
