import { Alert, AlertDescription, Button, CopyButton, Dialog, IconButton, X } from "@codebot/ui";
import { GroupPersonRow } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import { createSignal, createStore, For, onSettled, Show } from "solid-js";
import { inviteStateView } from "../people/invite-time";
import { createShareLink, ShareLinkChoices, ShareLinkToggle } from "../people/ShareLinkButtons";
import type { InviteEntry } from "./channel-invites";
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
  const [now, setNow] = createSignal(Date.now());
  onSettled(() => {
    void invites.load(props.channelId);
    const timer = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(timer);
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
  const renew = (entry: InviteEntry) =>
    run(entry.inviteId, async () => {
      const result = await invites.invite(
        props.channelId,
        entry.userId ? { userId: entry.userId, email: entry.email } : { userId: null, email: entry.email },
        entry.showEarlier,
      );
      return result.ok ? null : result.message;
    });
  const cancel = (inviteId: string) =>
    run(inviteId, async () => {
      const result = await invites.cancel(props.channelId, inviteId);
      return result.ok ? null : result.message;
    });
  const entries = () => invites.list(props.channelId).filter((entry) => entry.state !== "joined");
  return (
    <Show when={entries().length > 0 || state.error}>
      <section class="channel-picker group-invites" aria-label={t("chat-invitations.people.invited")}>
        <h3 class="group-section-title">{t("chat-invitations.people.invited")}</h3>
        <Show when={state.error}>
          {(message) => (
            <Alert tone="danger" role="alert" class="group-people-alert">
              <AlertDescription>{message()}</AlertDescription>
            </Alert>
          )}
        </Show>
        <div class="group-people-list">
          <For each={entries()} keyed={(entry) => entry.inviteId}>
            {(entry) => {
              const view = () => inviteStateView(entry(), now(), invites.mode(props.channelId) === "old", t, format);
              const label = () => entry().name ?? entry().email;
              const link = () => (view().link ? invites.link(entry().inviteId) : null);
              const share = createShareLink({
                link: () => link() ?? "",
                chatName,
                email: () => entry().email,
              });
              return (
                <div class="group-person-entry">
                  <GroupPersonRow
                    person={{ memberId: entry().userId ?? entry().email, name: label() }}
                    description={view().text}
                    actions={
                      <span class="group-person-confirm">
                        <Show when={link()}>
                          {(address) => (
                            <>
                              <CopyButton
                                size="sm"
                                variant="secondary"
                                value={address()}
                                label={t("chat-invitations.people.copyLink")}
                                aria-label={t("chat-invitations.add.copyLinkName", { name: label() })}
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
                        <Show when={view().link && !link()}>
                          <Button
                            type="button"
                            size="sm"
                            variant="secondary"
                            loading={state.pending === entry().inviteId}
                            disabled={state.pending !== null}
                            onClick={() => void renew(entry())}
                          >
                            {t("channel.group.invite.newLink")}
                          </Button>
                        </Show>
                        <Show when={view().again}>
                          <Button
                            type="button"
                            size="sm"
                            variant="secondary"
                            loading={state.pending === entry().inviteId}
                            disabled={state.pending !== null}
                            onClick={() => void renew(entry())}
                          >
                            {t("chat-invitations.people.inviteAgain")}
                          </Button>
                        </Show>
                        <IconButton
                          label={t("chat-invitations.people.cancel", { name: label() })}
                          variant="ghost"
                          class="group-person-remove"
                          disabled={state.pending !== null}
                          onClick={() => void cancel(entry().inviteId)}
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
