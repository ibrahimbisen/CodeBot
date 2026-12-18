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
  UserPlus,
  UsersRound,
  X,
} from "@codebot/ui";
import { ChannelMemberRow } from "@codebot/ui/features/channels/ChannelMemberRow";
import { type GroupPerson, GroupPersonRow } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import { createMemo, createStore, For, Show } from "solid-js";
import { useKnownPeople } from "../people/use-known-people";
import { usePresence } from "../team/team-context";
import { useServerPeople } from "./ChannelCreateDialog";
import { ChannelInviteRows } from "./ChannelInviteRows";
import { useChannels } from "./channels-context";
import { GroupPeoplePicker } from "./GroupPeoplePicker";
import { peopleAfterAdd, peopleAfterRemove, sinceMessageTime } from "./group-chat";
import type { GroupChatView } from "./group-chat-view";

interface PeopleDialogState {
  mode: "list" | "add";
  picked: string[];
  emails: string[];
  earlier: boolean;
  confirming: string | null;
  askingAgents: boolean;
  pending: boolean;
  error: string | null;
}

export function ChannelPeopleDialog(props: {
  channelId: string;
  view: GroupChatView;
  onClose: () => void;
  startInAdd?: boolean;
}) {
  const channels = useChannels();
  const { t, format } = useText();
  const serverPeople = useServerPeople();
  const { teamPresence } = usePresence();
  const access = () => channels.invites.access(props.channelId);
  const canInvite = () => canManage() && channels.invites.supported();
  const isGuest = (memberId: string) =>
    channels.invites.guests(props.channelId).some((guest) => guest.memberId === memberId);
  const [state, setState] = createStore<PeopleDialogState>({
    mode: props.startInAdd ? "add" : "list",
    picked: [],
    emails: [],
    earlier: false,
    confirming: null,
    askingAgents: false,
    pending: false,
    error: null,
  });
  const page = () => (channels.state.page?.channel.id === props.channelId ? channels.state.page : null);
  const members = () => page()?.channel.people ?? [];
  const canManage = () => channels.canManagePeople() && page()?.channel.archived !== true && access().canManage;
  const candidates = createMemo((): GroupPerson[] => {
    const inChat = new Set(members().map((person) => person.memberId));
    return serverPeople().filter((person) => !inChat.has(person.memberId));
  });
  const known = useKnownPeople(() => state.mode === "add" && canInvite());
  const emailsInChat = createMemo(() => {
    const inChat = new Set(members().map((person) => person.memberId));
    return new Set(
      teamPresence().members.flatMap((member) =>
        inChat.has(member.id) && member.email ? [member.email.toLowerCase()] : [],
      ),
    );
  });
  const toggle = (key: "picked" | "emails", id: string, checked: boolean) =>
    setState((draft) => {
      const others = draft[key].filter((item) => item !== id);
      draft[key] = checked ? [...others, id] : others;
    });
  const agentRows = () => {
    const agents = channels.agents();
    return (page()?.channel.members ?? []).map((member) => ({
      id: member.agentId,
      agent: agents.find((candidate) => candidate.id === member.agentId),
    }));
  };
  const reads = (since: "start" | number | undefined): string => {
    const at = sinceMessageTime(since, page()?.messages ?? []);
    if (since === undefined || since === "start") return t("channel.group.readsAll");
    if (!at) return t("channel.group.readsLater");
    return t("channel.group.joinedAt", {
      time: format.date(new Date(at), { dateStyle: "medium", timeStyle: "short" }),
    });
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
  async function add(): Promise<void> {
    const emails = [...state.emails];
    if (state.picked.length > 0) {
      let saved = false;
      await save(peopleAfterAdd(members(), state.picked, state.earlier), () => {
        saved = true;
      });
      if (!saved) return;
    }
    setState((draft) => {
      draft.pending = true;
      draft.picked = [];
    });
    const failed = await channels.invites.add(props.channelId, emails, state.earlier);
    setState((draft) => {
      Object.assign(draft, {
        mode: failed.length > 0 && failed.length === emails.length ? "add" : "list",
        pending: false,
        emails: failed.map((entry) => entry.email),
        error: failed.length > 0 ? failed.map((entry) => `${entry.email}: ${entry.message}`).join(" ") : null,
      });
      if (failed.length === 0) draft.earlier = false;
    });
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
          <Dialog.Content class="channel-create-dialog group-chat-dialog group-people-dialog">
            <header class="channel-dialog-header">
              <Dialog.Title>
                {state.mode === "add" ? t("channel.group.add.title") : t("channel.group.membersLabel")}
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
                      people={candidates()}
                      selected={state.picked}
                      idPrefix="group-add"
                      focusSearch
                      onToggle={(id, checked) => toggle("picked", id, checked)}
                      emails={
                        canInvite()
                          ? {
                              known: known(),
                              picked: state.emails,
                              taken: emailsInChat(),
                              onToggle: (email, checked) => toggle("emails", email, checked),
                            }
                          : undefined
                      }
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
                    <Show when={canInvite()}>
                      <p class="group-chat-hint group-section-note">{t("channel.group.guest.onlyThisChat")}</p>
                    </Show>
                    <Show when={members().length === 0 && (candidates().length > 0 || canInvite())}>
                      <p class="group-chat-hint group-section-note">{t("channel.group.add.convertNote")}</p>
                    </Show>
                    <Show when={candidates().length > 0 || canInvite()}>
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
                        <span>
                          <strong>{t("channel.group.showEarlier")}</strong>
                          <span class="group-chat-hint">{t("channel.group.showEarlierHint")}</span>
                        </span>
                      </label>
                    </Show>
                  </div>
                }
              >
                <section class="channel-picker" aria-label={t("channel.group.people")}>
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
                              description={
                                isGuest(person.memberId) ? t("channel.group.guest.sees") : reads(person.since)
                              }
                              badge={
                                <Show when={isGuest(person.memberId)}>
                                  <Badge variant="secondary">{t("channel.group.guest.badge")}</Badge>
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
                                            ? t("channel.group.guest.removeAsk", { name: profile().name })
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
                    fallback={<p class="group-chat-hint group-section-note">{t("channel.group.noAgents")}</p>}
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
                  <Show when={agentRows().length > 0 && canManage() && access().canSetAgents}>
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
                      label={t("channel.group.guest.agents.label")}
                      description={t("channel.group.guest.agents.hint")}
                    />
                  </Show>
                  <Show when={agentRows().length > 0 && access().mayAskAgents && !access().canSetAgents}>
                    <p class="group-chat-hint group-section-note">{t("channel.group.guest.agents.readOnly")}</p>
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
                <p class="group-chat-hint group-section-note">{t("channel.group.computerNote")}</p>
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
                        variant="secondary"
                        onClick={() =>
                          setState((draft) => {
                            draft.mode = "add";
                            draft.error = null;
                          })
                        }
                      >
                        <UserPlus aria-hidden="true" />
                        {t("channel.group.peopleAdd")}
                      </Button>
                    </Show>
                  </>
                }
              >
                <Button
                  type="button"
                  variant="ghost"
                  onClick={() => {
                    if (members().length === 0) {
                      props.onClose();
                      return;
                    }
                    setState((draft) => {
                      Object.assign(draft, { mode: "list", picked: [], emails: [], earlier: false, error: null });
                    });
                  }}
                >
                  {t("channel.group.add.back")}
                </Button>
                <span class="group-chat-hint" role="status">
                  {state.picked.length + state.emails.length === 0 ? t("channel.group.add.pickOne") : ""}
                </span>
                <Button
                  type="button"
                  loading={state.pending}
                  disabled={state.pending || state.picked.length + state.emails.length === 0}
                  onClick={() => void add()}
                >
                  {t("channel.group.add.submit")}
                </Button>
              </Show>
            </footer>
          </Dialog.Content>
        </Dialog.Overlay>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
