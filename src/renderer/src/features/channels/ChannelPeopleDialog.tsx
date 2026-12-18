import { Alert, AlertDescription, Button, Checkbox, Dialog, IconButton, UserPlus, UsersRound, X } from "@codebot/ui";
import { ChannelMemberRow } from "@codebot/ui/features/channels/ChannelMemberRow";
import { type GroupPerson, GroupPersonRow } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import { createMemo, createStore, For, Show } from "solid-js";
import { useServerSettings } from "../servers/server-settings";
import { useServers } from "../servers/servers-context";
import { useServerPeople } from "./ChannelCreateDialog";
import { useChannels } from "./channels-context";
import { GroupPeoplePicker } from "./GroupPeoplePicker";
import { peopleAfterAdd, peopleAfterRemove, sinceMessageTime } from "./group-chat";
import type { GroupChatView } from "./group-chat-view";

interface PeopleDialogState {
  mode: "list" | "add";
  picked: string[];
  earlier: boolean;
  confirming: string | null;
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
  const { activeServerId } = useServers();
  const { openServerSettings } = useServerSettings();
  const serverPeople = useServerPeople();
  const [state, setState] = createStore<PeopleDialogState>({
    mode: props.startInAdd ? "add" : "list",
    picked: [],
    earlier: false,
    confirming: null,
    pending: false,
    error: null,
  });
  const page = () => (channels.state.page?.channel.id === props.channelId ? channels.state.page : null);
  const members = () => page()?.channel.people ?? [];
  const canManage = () => channels.canManagePeople() && page()?.channel.archived !== true;
  const candidates = createMemo((): GroupPerson[] => {
    const inChat = new Set(members().map((person) => person.memberId));
    return serverPeople().filter((person) => !inChat.has(person.memberId));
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
  const add = () =>
    save(peopleAfterAdd(members(), state.picked, state.earlier), () =>
      setState((draft) => {
        Object.assign(draft, { mode: "list", picked: [], earlier: false });
      }),
    );
  const remove = (memberId: string) =>
    save(peopleAfterRemove(members(), memberId), () =>
      setState((draft) => {
        draft.confirming = null;
      }),
    );
  const invite = () => {
    props.onClose();
    openServerSettings(activeServerId(), null, "members");
  };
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
                      onToggle={(id, checked) =>
                        setState((draft) => {
                          draft.picked = checked
                            ? [...draft.picked.filter((item) => item !== id), id]
                            : draft.picked.filter((item) => item !== id);
                        })
                      }
                      empty={
                        <div class="channel-picker-empty group-no-people">
                          <UsersRound aria-hidden="true" />
                          <p>
                            {serverPeople().length === 0
                              ? t("channel.group.noPeople.title")
                              : t("channel.group.add.none")}
                          </p>
                          <Show when={serverPeople().length === 0}>
                            <span>{t("channel.group.noPeople.hint")}</span>
                            <Button type="button" variant="secondary" onClick={invite}>
                              <UserPlus aria-hidden="true" />
                              {t("channel.group.noPeople.invite")}
                            </Button>
                          </Show>
                        </div>
                      }
                    />
                    <Show when={members().length === 0 && candidates().length > 0}>
                      <p class="group-chat-hint group-section-note">{t("channel.group.add.convertNote")}</p>
                    </Show>
                    <Show when={candidates().length > 0}>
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
                              description={reads(person.since)}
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
                                        aria-label={t("channel.group.remove.ask", { name: profile().name })}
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
                </section>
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
                      Object.assign(draft, { mode: "list", picked: [], earlier: false, error: null });
                    });
                  }}
                >
                  {t("channel.group.add.back")}
                </Button>
                <Button type="button" disabled={state.pending || state.picked.length === 0} onClick={() => void add()}>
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
