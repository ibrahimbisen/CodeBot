import type { SentChatInvitation } from "@codebot/contracts/chat-invitations";
import { Button, CopyButton, IconButton, X } from "@codebot/ui";
import { GroupPersonRow } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import { createMemo, createSignal, For, onSettled, Show } from "solid-js";
import type { InviteRow } from "../people/invitable-people";
import { createShareLink, ShareLinkChoices, ShareLinkToggle } from "../people/ShareLinkButtons";
import { type ServerAppInvites, serverInviteStateView } from "./server-app-invites";
import { shownAppInvitations } from "./server-members-view";

function rowOf(entry: SentChatInvitation): InviteRow {
  return {
    key: `sent:${entry.inviteId}`,
    kind: entry.userId ? "person" : "typed",
    memberId: null,
    userId: entry.userId,
    email: entry.email,
    name: entry.name ?? entry.email,
    avatarUrl: null,
    group: entry.userId ? "known" : "typed",
    unconfirmed: false,
  };
}

/** The invitations of this server to a person's app, with the state of each, for the owner and the admins. */
export function ServerAppInviteList(props: {
  store: ServerAppInvites;
  memberEmails: ReadonlySet<string>;
  serverName: string;
  role: "member" | "admin";
  onCopyError: () => void;
}) {
  const { t, format } = useText();
  const [now, setNow] = createSignal(Date.now());
  const [pending, setPending] = createSignal<string | null>(null);
  onSettled(() => {
    const timer = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(timer);
  });
  const shown = createMemo(() => shownAppInvitations(props.store.list(), props.memberEmails));
  async function run(inviteId: string, work: () => Promise<unknown>): Promise<void> {
    setPending(inviteId);
    await work();
    setPending(null);
  }
  return (
    <Show when={shown().length > 0 || props.store.error()}>
      <section class="channel-picker group-invites" aria-label={t("chat-invitations.server.sentTitle")}>
        <h3 class="group-section-title">{t("chat-invitations.server.sentTitle")}</h3>
        <Show when={props.store.error()}>
          {(message) => (
            <p class="channel-picker-empty" role="alert">
              {message()}
            </p>
          )}
        </Show>
        <div class="group-people-list">
          <For each={shown()} keyed={(entry) => entry.inviteId}>
            {(entry) => {
              const view = () => serverInviteStateView(entry(), now(), t, format);
              const name = () => entry().name ?? entry().email;
              const link = () => props.store.link(entry().inviteId);
              const share = createShareLink({
                link: () => link() ?? "",
                chatName: () => props.serverName,
                email: () => entry().email,
              });
              const roleText = () =>
                t("chat-invitations.server.role", {
                  role: t(entry().role === "admin" ? "server.role.admin" : "server.role.member"),
                });
              return (
                <div class="group-person-entry" data-state={entry().state}>
                  <GroupPersonRow
                    person={{ memberId: entry().userId ?? entry().email, name: name() }}
                    description={`${view().text} · ${roleText()}`}
                    actions={
                      <span class="group-person-confirm">
                        <Show when={view().open ? link() : null}>
                          {(address) => (
                            <>
                              <CopyButton
                                size="sm"
                                variant="secondary"
                                value={address()}
                                label={t("chat-invitations.people.copyLink")}
                                aria-label={t("chat-invitations.add.copyLinkName", { name: name() })}
                                onCopyError={props.onCopyError}
                              />
                              <ShareLinkToggle share={share} />
                            </>
                          )}
                        </Show>
                        <Show when={view().again}>
                          <Button
                            type="button"
                            size="sm"
                            variant="secondary"
                            loading={pending() === entry().inviteId}
                            disabled={pending() !== null}
                            onClick={() =>
                              void run(entry().inviteId, () =>
                                props.store.invite(rowOf(entry()), entry().role ?? props.role),
                              )
                            }
                          >
                            {t("chat-invitations.server.again")}
                          </Button>
                        </Show>
                        <Show when={view().open}>
                          <IconButton
                            label={t("chat-invitations.server.cancel", { name: name() })}
                            variant="ghost"
                            class="group-person-remove"
                            disabled={pending() !== null}
                            onClick={() => void run(entry().inviteId, () => props.store.cancel(entry().inviteId))}
                          >
                            <X />
                          </IconButton>
                        </Show>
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
