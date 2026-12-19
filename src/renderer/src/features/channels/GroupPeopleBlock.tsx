import { Alert, AlertDescription, Badge, Button, ConfirmDialog, IconButton, SwitchField, X } from "@codebot/ui";
import { type GroupPerson, GroupPersonRow } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import { createEffect, createStore, For, Show } from "solid-js";
import { ChannelInviteRows } from "./ChannelInviteRows";
import { useChannels } from "./channels-context";
import { peopleAfterRemove, sinceMessageTime } from "./group-chat";
import type { GroupChatView } from "./group-chat-view";
import { VisitingAgentsBlock, VisitingTrustSwitch } from "./VisitingAgents";

/**
 * The people of one group chat: rows, remove, invitations, and "Guests may ask the agents".
 * It does the work that the list view of the old people window did, so the page needs no second window.
 * The Add people window stays the one way in: `onAdd` opens it.
 */
export function GroupPeopleBlock(props: {
  channelId: string;
  view: GroupChatView;
  /** People who match the member filter. */
  matches: (name: string) => boolean;
  agentCount: number;
}) {
  const channels = useChannels();
  const { t, format } = useText();
  const [state, setState] = createStore<{
    confirming: string | null;
    pending: boolean;
    error: string | null;
    askingAgents: boolean;
  }>({ confirming: null, pending: false, error: null, askingAgents: false });
  const page = () => (channels.state.page?.channel.id === props.channelId ? channels.state.page : null);
  const members = () => page()?.channel.people ?? [];
  const access = () => channels.invites.access(props.channelId);
  const archived = () => page()?.channel.archived === true;
  const canManage = () => channels.canManagePeople() && !archived() && access().canManage;
  const canInvite = () => canManage() && channels.invites.supported();
  const isGuest = (memberId: string) =>
    channels.invites.guests(props.channelId).some((guest) => guest.memberId === memberId);
  const isAnyGuest = () => channels.invites.guests(props.channelId).length > 0;
  const self = () => channels.selfMemberId() ?? "";

  createEffect(
    () => (channels.groupChatSupported() && channels.invites.supported() ? props.channelId : null),
    (id) => {
      if (id) void channels.invites.load(id);
    },
  );

  const rows = (): GroupPerson[] => {
    const listed = props.view.people();
    if (listed.length > 0) return listed;
    const known = channels.people().find((person) => person.memberId === self());
    return [
      {
        memberId: self(),
        name: t("channel.group.you"),
        ...(known ? { avatarName: known.name, avatarUrl: known.avatarUrl } : {}),
      },
    ];
  };
  const shown = () => rows().filter((person) => props.matches(person.name));

  function readsFrom(memberId: string): string | undefined {
    const since = members().find((person) => person.memberId === memberId)?.since;
    if (since === undefined || since === "start") return undefined;
    const at = sinceMessageTime(since, page()?.messages ?? []);
    if (!at) return t("channel.group.readsLater");
    return t("channel.group.joinedAt", {
      time: format.date(new Date(at), { dateStyle: "medium", timeStyle: "short" }),
    });
  }

  async function remove(memberId: string): Promise<void> {
    setState((draft) => {
      draft.pending = true;
      draft.error = null;
    });
    const guest = isGuest(memberId);
    const result = guest
      ? await channels.invites.removeGuest(props.channelId, memberId)
      : await channels.setPeople(props.channelId, peopleAfterRemove(members(), memberId));
    setState((draft) => {
      draft.pending = false;
      if (result.ok) draft.confirming = null;
      else draft.error = result.message;
    });
    if (result.ok && guest) void channels.refresh(undefined, true);
  }

  async function setAgents(mayAskAgents: boolean): Promise<void> {
    setState((draft) => {
      draft.askingAgents = false;
      draft.error = null;
    });
    const result = await channels.invites.setAgents(props.channelId, mayAskAgents);
    if (!result.ok)
      setState((draft) => {
        draft.error = result.message;
      });
  }

  return (
    <>
      <Show when={state.error}>
        {(message) => (
          <Alert tone="danger" role="alert" class="gs-alert">
            <AlertDescription>{message()}</AlertDescription>
          </Alert>
        )}
      </Show>
      <ul class="gs-card gs-list" aria-labelledby="gs-people-title">
        <For each={shown()}>
          {(person) => {
            const mine = () => person.memberId === self();
            const removable = () => canManage() && !mine() && members().length > 1;
            return (
              <li class="gs-person">
                <GroupPersonRow
                  person={person}
                  description={readsFrom(person.memberId)}
                  badge={
                    <>
                      <Show when={mine() && channels.canManagePeople()}>
                        <Badge variant="secondary">{t("channel.page.owner")}</Badge>
                      </Show>
                      <Show when={isGuest(person.memberId)}>
                        <Badge variant="secondary">{t("chat-invitations.people.badge")}</Badge>
                      </Show>
                    </>
                  }
                  actions={
                    <Show when={removable()}>
                      <Show
                        when={state.confirming === person.memberId}
                        fallback={
                          <IconButton
                            label={t("channel.group.peopleRemove", { name: person.name })}
                            variant="ghost"
                            class="group-person-remove"
                            onClick={() =>
                              setState((draft) => {
                                draft.confirming = person.memberId;
                              })
                            }
                          >
                            <X />
                          </IconButton>
                        }
                      >
                        <span class="group-person-confirm">
                          <Button
                            type="button"
                            size="sm"
                            variant="destructive"
                            disabled={state.pending}
                            aria-label={
                              isGuest(person.memberId)
                                ? t("chat-invitations.people.remove", { name: person.name })
                                : t("channel.group.remove.ask", { name: person.name })
                            }
                            onClick={() => void remove(person.memberId)}
                          >
                            {t("channel.group.remove.confirm")}
                          </Button>
                          <Button
                            type="button"
                            size="sm"
                            variant="ghost"
                            onClick={() =>
                              setState((draft) => {
                                draft.confirming = null;
                              })
                            }
                          >
                            {t("channel.group.remove.cancel")}
                          </Button>
                        </span>
                      </Show>
                    </Show>
                  }
                />
                <Show when={!mine() && !archived()}>
                  <VisitingTrustSwitch channelId={props.channelId} memberId={person.memberId} />
                </Show>
              </li>
            );
          }}
        </For>
        <Show when={shown().length === 0}>
          <li class="gs-empty">{t("channel.page.filterNone")}</li>
        </Show>
      </ul>
      <VisitingAgentsBlock channelId={props.channelId} matches={props.matches} />
      <Show when={canInvite()}>
        <ChannelInviteRows channelId={props.channelId} />
      </Show>
      <Show
        when={
          props.agentCount > 0 &&
          canManage() &&
          access().canSetAgents &&
          (isAnyGuest() || channels.invites.list(props.channelId).length > 0 || access().mayAskAgents)
        }
      >
        <SwitchField
          class="gs-card gs-switch"
          size="default"
          checked={access().mayAskAgents}
          disabled={state.pending}
          onChange={(value) => {
            if (value) {
              setState((draft) => {
                draft.askingAgents = true;
              });
              return;
            }
            void setAgents(false);
          }}
          label={t("chat-invitations.people.askAgents")}
        />
      </Show>
      <Show when={props.agentCount > 0 && access().mayAskAgents && !access().canSetAgents}>
        <p class="gs-note">{t("channel.group.guest.agents.readOnly")}</p>
      </Show>
      <ConfirmDialog
        open={state.askingAgents}
        tone="default"
        title={t("channel.group.guest.agents.confirmTitle")}
        description={t("channel.group.guest.agents.confirmBody")}
        confirmLabel={t("channel.group.guest.agents.confirm")}
        onCancel={() =>
          setState((draft) => {
            draft.askingAgents = false;
          })
        }
        onConfirm={() => setAgents(true)}
      />
    </>
  );
}
