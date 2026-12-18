import type { ChannelDraft } from "@codebot/contracts/ipc";
import {
  Alert,
  AlertDescription,
  Button,
  Checkbox,
  Dialog,
  ErrorReference,
  Field,
  IconButton,
  Input,
  Search,
  UserPlus,
  UsersRound,
  X,
} from "@codebot/ui";
import { ChannelMemberRow } from "@codebot/ui/features/channels/ChannelMemberRow";
import type { GroupPerson } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import { createStore, For, Show, snapshot } from "solid-js";
import { useServerSettings } from "../servers/server-settings";
import { useServers } from "../servers/servers-context";
import { usePresence } from "../team/team-context";
import { useChannels } from "./channels-context";
import { matchesAgentSearch } from "./channels-draft";
import { GroupPeoplePicker } from "./GroupPeoplePicker";
import { canCreateGroupChat, groupChatDraft } from "./group-chat";

export function useServerPeople(): () => GroupPerson[] {
  const channels = useChannels();
  const { teamPresence } = usePresence();
  return () => {
    const self = channels.selfMemberId();
    const online = new Set(
      teamPresence()
        .members.filter((member) => member.online)
        .map((member) => member.id),
    );
    return channels
      .people()
      .filter((person) => person.memberId !== self)
      .map((person) => ({ ...person, online: online.has(person.memberId) }));
  };
}

export function ChannelCreateDialog() {
  const channels = useChannels();
  const { t, sourceText } = useText();
  const { activeServerId } = useServers();
  const { openServerSettings } = useServerSettings();
  const channelId = crypto.randomUUID();
  const people = useServerPeople();
  const peopleShown = () => channels.groupChatSupported();
  const agentList = channels.agents;
  const [picked, setPicked] = createStore<{ people: string[]; agents: string[]; name: string; search: string }>({
    people: [],
    agents: [],
    name: "",
    search: "",
  });
  const filteredAgents = () => agentList().filter((agent) => matchesAgentSearch(agent, picked.search));
  const toggle = (key: "people" | "agents", id: string, checked: boolean) =>
    setPicked((state) => {
      state[key] = checked
        ? [...state[key].filter((item) => item !== id), id]
        : state[key].filter((item) => item !== id);
    });
  const draft = (): ChannelDraft =>
    groupChatDraft({
      name: picked.name,
      selfMemberId: channels.selfMemberId(),
      people: people().filter((person) => picked.people.includes(person.memberId)),
      agentIds: picked.agents,
      agentNames: agentList()
        .filter((agent) => picked.agents.includes(agent.id))
        .map((agent) => agent.name),
    });
  const ready = () => canCreateGroupChat({ people: picked.people.length, agents: picked.agents.length });
  const invite = () => {
    channels.closeEditor();
    openServerSettings(activeServerId(), null, "members");
  };
  return (
    <Dialog.Root
      open
      onOpenChange={(open) => {
        if (!open) channels.closeEditor();
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="channel-dialog-backdrop">
          <Dialog.Content class="channel-create-dialog group-chat-dialog">
            <header class="channel-dialog-header">
              <Dialog.Title>{t("channel.group.createTitle")}</Dialog.Title>
              <IconButton label={t("channel.create.close")} variant="ghost" onClick={channels.closeEditor}>
                <X />
              </IconButton>
            </header>
            <form
              class="channel-create-form"
              onSubmit={(event) => {
                event.preventDefault();
                if (!ready()) return;
                void channels.command({
                  type: "save",
                  operationId: crypto.randomUUID(),
                  channelId,
                  draft: snapshot(draft()),
                });
              }}
            >
              <Show when={channels.state.error}>
                {(message) => (
                  <Alert tone="danger" role="alert">
                    <AlertDescription>
                      {sourceText(message())}
                      <ErrorReference reference={channels.state.errorReference} />
                    </AlertDescription>
                  </Alert>
                )}
              </Show>
              <Field label={t("channel.group.create.name")}>
                <Input
                  size="lg"
                  placeholder={t("channel.group.create.namePlaceholder")}
                  value={picked.name}
                  onValueChange={(name) =>
                    setPicked((state) => {
                      state.name = name;
                    })
                  }
                />
              </Field>
              <div class="group-chat-body">
                <Show when={peopleShown()}>
                  <fieldset class="channel-picker">
                    <legend>
                      {t("channel.group.people")}
                      <span class="group-chat-optional">{t("channel.group.optional")}</span>
                    </legend>
                    <p class="group-chat-hint">{t("channel.group.peopleHint")}</p>
                    <GroupPeoplePicker
                      people={people()}
                      selected={picked.people}
                      idPrefix="group-person"
                      onToggle={(id, checked) => toggle("people", id, checked)}
                      empty={
                        <Show
                          when={channels.state.peopleState !== "loading" && channels.state.peopleState !== "idle"}
                          fallback={<p class="channel-picker-empty">{t("common.loading")}</p>}
                        >
                          <div class="channel-picker-empty group-no-people">
                            <UsersRound aria-hidden="true" />
                            <p>{t("channel.group.noPeople.title")}</p>
                            <Show
                              when={channels.canManagePeople()}
                              fallback={<span>{t("channel.group.noPeople.forMember")}</span>}
                            >
                              <span>{t("channel.group.noPeople.hint")}</span>
                              <Button type="button" variant="secondary" onClick={invite}>
                                <UserPlus aria-hidden="true" />
                                {t("channel.group.noPeople.invite")}
                              </Button>
                            </Show>
                          </div>
                        </Show>
                      }
                    />
                  </fieldset>
                </Show>
                <fieldset class="channel-picker">
                  <legend>
                    {t("channel.group.agents")}
                    <span class="group-chat-optional">{t("channel.group.optional")}</span>
                  </legend>
                  <p class="group-chat-hint">{t("channel.group.agentsHint")}</p>
                  <Show when={agentList().length > 6}>
                    <label class="search-field channel-member-search">
                      <span class="sr-only">{t("channel.group.create.searchAgents")}</span>
                      <Search class="channel-search-icon" aria-hidden="true" />
                      <Input
                        type="search"
                        aria-label={t("channel.group.create.searchAgents")}
                        placeholder={t("channel.group.create.searchAgents")}
                        value={picked.search}
                        onValueChange={(search) =>
                          setPicked((state) => {
                            state.search = search;
                          })
                        }
                      />
                    </label>
                  </Show>
                  <div class="group-people-list">
                    <For each={filteredAgents()}>
                      {(agent) => (
                        <label class="channel-picker-entry" for={`channel-member-${agent.id}`}>
                          <ChannelMemberRow
                            agent={agent}
                            fallbackName={agent.name}
                            description={agent.description}
                            leading={
                              <Checkbox
                                id={`channel-member-${agent.id}`}
                                checked={picked.agents.includes(agent.id)}
                                onChange={(event) => toggle("agents", agent.id, event.currentTarget.checked)}
                              />
                            }
                          />
                        </label>
                      )}
                    </For>
                    <Show when={!filteredAgents().length}>
                      <div class="channel-picker-empty">
                        <p>{agentList().length ? t("channel.create.noMatches") : t("sidebar.empty.noAgents")}</p>
                      </div>
                    </Show>
                  </div>
                  <Show when={picked.agents.length > 0}>
                    <p class="group-chat-hint group-chat-warning">{t("channel.group.memoriesWarning")}</p>
                  </Show>
                </fieldset>
              </div>
              <footer class="channel-editor-footer">
                <span class="group-chat-hint" role="status">
                  {ready()
                    ? t("channel.group.create.selected", { count: picked.people.length + picked.agents.length })
                    : t("channel.group.create.needOne")}
                </span>
                <Button type="submit" disabled={channels.state.pending || !ready()}>
                  {t("channel.group.createAction")}
                </Button>
              </footer>
            </form>
          </Dialog.Content>
        </Dialog.Overlay>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
