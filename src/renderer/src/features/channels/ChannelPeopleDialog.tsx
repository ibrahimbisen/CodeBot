import {
  Alert,
  AlertDescription,
  Badge,
  Button,
  Checkbox,
  ConfirmDialog,
  Dialog,
  IconButton,
  SwitchField,
  UsersRound,
  X,
} from "@codebot/ui";
import { ChannelMemberRow } from "@codebot/ui/features/channels/ChannelMemberRow";
import { type GroupPerson, GroupPersonRow } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import { createMemo, createStore, For, Show } from "solid-js";
import { useAuth } from "../account/account-context";
import { type InviteRow, mergeInvitablePeople } from "../people/invitable-people";
import { useKnownPeople } from "../people/use-known-people";
import { usePeopleDirectory } from "../people/use-people-directory";
import { usePresence } from "../team/team-context";
import { useServerPeople } from "./ChannelCreateDialog";
import { ChannelInviteRows } from "./ChannelInviteRows";
import { isOpenInvite } from "./channel-invites";
import { useChannels } from "./channels-context";
import { GroupPeoplePicker, type RowState } from "./GroupPeoplePicker";
import { peopleAfterAdd, peopleAfterRemove } from "./group-chat";
import type { GroupChatView } from "./group-chat-view";
import { VisitingAgentsBlock, VisitingTrustSwitch } from "./VisitingAgents";

interface PeopleDialogState {
  mode: "list" | "add";
  earlier: boolean;
  confirming: string | null;
  askingAgents: boolean;
  pending: boolean;
  error: string | null;
  rows: Record<string, { phase: "sending" | "added" | null; error: string | null }>;
  announcement: string;
}

export function ChannelPeopleDialog(props: {
  channelId: string;
  view: GroupChatView;
  onClose: () => void;
  startInAdd?: boolean;
}) {
  let content: HTMLElement | undefined;
  const channels = useChannels();
  const { t } = useText();
  const serverPeople = useServerPeople();
  const { teamPresence } = usePresence();
  const access = () => channels.invites.access(props.channelId);
  const canInvite = () => canManage() && channels.invites.supported();
  const isGuest = (memberId: string) =>
    channels.invites.guests(props.channelId).some((guest) => guest.memberId === memberId);
  const [state, setState] = createStore<PeopleDialogState>({
    mode: props.startInAdd ? "add" : "list",
    earlier: false,
    confirming: null,
    askingAgents: false,
    pending: false,
    error: null,
    rows: {},
    announcement: "",
  });
  const page = () => (channels.state.page?.channel.id === props.channelId ? channels.state.page : null);
  const members = () => page()?.channel.people ?? [];
  const canManage = () => channels.canManagePeople() && page()?.channel.archived !== true && access().canManage;
  const candidates = createMemo((): GroupPerson[] => {
    const inChat = new Set(members().map((person) => person.memberId));
    return serverPeople().filter((person) => !inChat.has(person.memberId));
  });
  const known = useKnownPeople(() => canInvite());
  const { directory } = usePeopleDirectory(() => canInvite());
  const { centralAuth } = useAuth();
  const takenEmails = createMemo(() => {
    const inChat = new Set(members().map((person) => person.memberId));
    return new Set([
      ...teamPresence().members.flatMap((member) =>
        inChat.has(member.id) && member.email ? [member.email.toLowerCase()] : [],
      ),
      ...channels.invites.guests(props.channelId).flatMap((guest) => (guest.email ? [guest.email.toLowerCase()] : [])),
    ]);
  });
  const invitable = createMemo(() => {
    const auth = centralAuth();
    return mergeInvitablePeople({
      directory: directory().people,
      known: known(),
      earlier: channels.invites
        .list(props.channelId)
        .filter(isOpenInvite)
        .map((entry) => ({ email: entry.email, name: entry.name, avatarUrl: null })),
      ownEmail: auth.status === "signed_in" ? auth.user.email : null,
      taken: takenEmails(),
    });
  });
  const entryOf = (row: InviteRow) =>
    channels.invites
      .list(props.channelId)
      .find(
        (entry) =>
          isOpenInvite(entry) &&
          ((row.userId !== null && entry.userId === row.userId) || (row.email !== null && entry.email === row.email)),
      );
  const rowState = (row: InviteRow): RowState => {
    const local = state.rows[row.key];
    if (local?.phase === "sending") return { phase: "sending", link: null, error: null, note: null };
    if (local?.phase === "added") return { phase: "added", link: null, error: null, note: null };
    const entry = entryOf(row);
    if (!entry) return { phase: "idle", link: null, error: local?.error ?? null, note: null };
    const wantsLink = entry.delivery === "link" || channels.invites.mode(props.channelId) === "old";
    return {
      phase: "invited",
      link: wantsLink ? channels.invites.link(entry.inviteId) : null,
      error: null,
      note:
        row.userId !== null
          ? null
          : wantsLink
            ? t("chat-invitations.people.sendLink")
            : entry.delivery === "email"
              ? t("chat-invitations.add.newEmail.email")
              : null,
    };
  };
  const setRow = (key: string, row: PeopleDialogState["rows"][string] | null) =>
    setState((draft) => {
      if (row) draft.rows[key] = row;
      else delete draft.rows[key];
    });
  const announce = (text: string) =>
    setState((draft) => {
      draft.announcement = text;
    });
  let addQueue: Promise<unknown> = Promise.resolve();
  async function addMember(row: InviteRow): Promise<void> {
    const memberId = row.memberId;
    if (!memberId) return;
    const result = await channels.setPeople(props.channelId, peopleAfterAdd(members(), [memberId], state.earlier));
    if (result.ok) {
      setRow(row.key, { phase: "added", error: null });
      announce(t("chat-invitations.add.addedName", { name: row.name }));
    } else setRow(row.key, { phase: null, error: result.message });
  }
  async function inviteRow(row: InviteRow): Promise<void> {
    const current = state.rows[row.key];
    if (current?.phase === "sending" || current?.phase === "added" || entryOf(row)) return;
    setRow(row.key, { phase: "sending", error: null });
    if (row.kind === "member") {
      addQueue = addQueue.then(() => addMember(row));
      await addQueue;
      return;
    }
    const email = row.email;
    if (!email) return;
    const result = await channels.invites.invite(
      props.channelId,
      { userId: row.userId, email, name: row.name },
      state.earlier,
    );
    if (!result.ok) {
      setRow(row.key, { phase: null, error: result.message });
      return;
    }
    if (result.addedMemberId) {
      setRow(row.key, { phase: "added", error: null });
      announce(t("chat-invitations.add.addedName", { name: row.name }));
      void channels.refresh(undefined, true);
      return;
    }
    setRow(row.key, null);
    announce(t("chat-invitations.add.invitedName", { name: row.name }));
  }
  async function undoRow(row: InviteRow): Promise<void> {
    const entry = entryOf(row);
    if (!entry) return;
    setRow(row.key, { phase: "sending", error: null });
    const result = await channels.invites.cancel(props.channelId, entry.inviteId);
    if (result.ok) {
      setRow(row.key, null);
      announce(t("chat-invitations.add.undoneName", { name: row.name }));
    } else setRow(row.key, { phase: null, error: result.message });
  }
  const agentRows = () => {
    const agents = channels.agents();
    return (page()?.channel.members ?? []).map((member) => ({
      id: member.agentId,
      agent: agents.find((candidate) => candidate.id === member.agentId),
    }));
  };
  async function save(next: ReturnType<typeof peopleAfterAdd>, done: () => void) {
    setState((draft) => {
      draft.pending = true;
      draft.error = null;
    });
    const result = await channels.setPeople(props.channelId, next);
    setState((draft) => {
      draft.pending = false;
      if (!result.ok) draft.error = result.message;
    });
    if (result.ok) done();
  }
  async function removeGuest(memberId: string): Promise<void> {
    setState((draft) => {
      draft.pending = true;
      draft.error = null;
    });
    const result = await channels.invites.removeGuest(props.channelId, memberId);
    setState((draft) => {
      draft.pending = false;
      if (result.ok) draft.confirming = null;
      else draft.error = result.message;
    });
    if (result.ok) void channels.refresh(undefined, true);
  }
  const remove = (memberId: string) =>
    isGuest(memberId)
      ? removeGuest(memberId)
      : save(peopleAfterRemove(members(), memberId), () =>
          setState((draft) => {
            draft.confirming = null;
          }),
        );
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
    <Dialog.Root
      open
      onOpenChange={(open) => {
        if (!open) props.onClose();
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="channel-dialog-backdrop">
          <Dialog.Content
            ref={(element: HTMLElement) => {
              content = element;
            }}
            class="channel-create-dialog group-chat-dialog group-people-dialog"
            onOpenAutoFocus={(event: Event) => {
              const field = content?.querySelector<HTMLElement>("input[type=search]");
              if (!field) return;
              event.preventDefault();
              field.focus({ preventScroll: true });
            }}
          >
            <header class="channel-dialog-header">
              <Dialog.Title>
                {state.mode === "add" ? t("chat-invitations.add.title") : t("chat-invitations.people.title")}
              </Dialog.Title>
              <IconButton label={t("channel.group.close")} variant="ghost" onClick={props.onClose}>
                <X />
              </IconButton>
            </header>
            <div class="group-chat-body group-people-body">
              <Show when={state.error}>
                {(message) => (
                  <Alert tone="danger" role="alert" class="group-people-alert">
                    <AlertDescription>{message()}</AlertDescription>
                  </Alert>
                )}
              </Show>
              <Show
                when={state.mode === "list"}
                fallback={
                  <div class="channel-picker">
                    <GroupPeoplePicker
                      members={candidates()}
                      selected={[]}
                      idPrefix="group-add"
                      focusSearch
                      onToggle={() => undefined}
                      people={canInvite() ? invitable() : undefined}
                      taken={takenEmails()}
                      invite={{
                        chatName: () => page()?.channel.name ?? t("channel.group.invite.thisChat"),
                        stateOf: rowState,
                        onInvite: (row) => void inviteRow(row),
                        onUndo: (row) => void undoRow(row),
                        onCopyError: () =>
                          setState((draft) => {
                            draft.error = t("server.settings.copyFailed");
                          }),
                      }}
                      empty={
                        <div class="channel-picker-empty group-no-people">
                          <UsersRound aria-hidden="true" />
                          <p>
                            {serverPeople().length === 0
                              ? t("channel.group.noPeople.forMember")
                              : t("channel.group.add.none")}
                          </p>
                        </div>
                      }
                    />
                    <p class="sr-only" role="status" aria-live="polite">
                      {state.announcement}
                    </p>
                  </div>
                }
              >
                <section class="channel-picker" aria-label={t("chat-invitations.people.inChat")}>
                  <h3 class="group-section-title">{t("chat-invitations.people.inChat")}</h3>
                  <div class="group-people-list">
                    <For each={members()}>
                      {(person) => {
                        const profile = () =>
                          props.view.people().find((candidate) => candidate.memberId === person.memberId) ?? {
                            memberId: person.memberId,
                            name: props.view.nameOf(person.memberId),
                          };
                        const self = () => person.memberId === channels.selfMemberId();
                        return (
                          <div class="group-person-entry">
                            <GroupPersonRow
                              person={profile()}
                              badge={
                                <Show when={isGuest(person.memberId)}>
                                  <Badge variant="secondary">{t("chat-invitations.people.badge")}</Badge>
                                </Show>
                              }
                              actions={
                                <Show when={canManage() && !self() && members().length > 1}>
                                  <Show
                                    when={state.confirming === person.memberId}
                                    fallback={
                                      <IconButton
                                        label={t("channel.group.peopleRemove", { name: profile().name })}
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
                                            ? t("chat-invitations.people.remove", { name: profile().name })
                                            : t("channel.group.remove.ask", { name: profile().name })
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
                            <Show when={!self()}>
                              <VisitingTrustSwitch channelId={props.channelId} memberId={person.memberId} />
                            </Show>
                          </div>
                        );
                      }}
                    </For>
                  </div>
                </section>
                <Show when={canInvite()}>
                  <ChannelInviteRows channelId={props.channelId} />
                </Show>
                <section class="channel-picker" aria-label={t("channel.group.agentsInChat")}>
                  <h3 class="group-section-title">{t("channel.group.agentsInChat")}</h3>
                  <Show
                    when={agentRows().length > 0}
                    fallback={
                      <Show when={channels.visiting.of(props.channelId).agents.length === 0}>
                        <p class="group-chat-hint group-section-note">{t("channel.group.noAgents")}</p>
                      </Show>
                    }
                  >
                    <div class="group-people-list">
                      <For each={agentRows()}>
                        {(row) => (
                          <div class="group-person-entry">
                            <ChannelMemberRow agent={row.agent} fallbackName={t("chat.message.agentFallback")} />
                          </div>
                        )}
                      </For>
                    </div>
                  </Show>
                  <VisitingAgentsBlock channelId={props.channelId} />
                  <Show
                    when={
                      agentRows().length > 0 &&
                      canManage() &&
                      access().canSetAgents &&
                      (channels.invites.guests(props.channelId).length > 0 ||
                        channels.invites.list(props.channelId).length > 0 ||
                        access().mayAskAgents)
                    }
                  >
                    <SwitchField
                      class="group-guest-agents"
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
                </section>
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
              </Show>
            </div>
            <footer class="channel-editor-footer">
              <Show
                when={state.mode === "add"}
                fallback={
                  <>
                    <span />
                    <Show when={canManage()}>
                      <Button
                        type="button"
                        onClick={() =>
                          setState((draft) => {
                            draft.mode = "add";
                            draft.error = null;
                          })
                        }
                      >
                        {t("chat-invitations.add.title")}
                      </Button>
                    </Show>
                  </>
                }
              >
                <label class="group-earlier" for="group-earlier-tick">
                  <Checkbox
                    id="group-earlier-tick"
                    checked={state.earlier}
                    onChange={(event) =>
                      setState((draft) => {
                        draft.earlier = event.currentTarget.checked;
                      })
                    }
                  />
                  <span>{t("chat-invitations.add.earlier")}</span>
                </label>
                <Button type="button" onClick={props.onClose}>
                  {t("chat-invitations.add.done")}
                </Button>
              </Show>
            </footer>
          </Dialog.Content>
        </Dialog.Overlay>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
