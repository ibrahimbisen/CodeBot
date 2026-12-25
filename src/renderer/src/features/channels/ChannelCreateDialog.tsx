import { EMPTY_PEOPLE_DIRECTORY, type PeopleDirectory } from "@codebot/contracts/chat-invitations";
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
import { createStore, For, onSettled, Show, snapshot, untrack } from "solid-js";
import { useAuth } from "../account/account-context";
import { mergeInvitablePeople } from "../people/invitable-people";
import type { KnownPerson } from "../people/known-people";
import { useKnownPeople } from "../people/use-known-people";
import { usePeopleDirectory } from "../people/use-people-directory";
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
  onSettled(() => void channels.loadPeople());
  return () => {
    const self = channels.selfMemberId();
    const members = new Map(teamPresence().members.map((member) => [member.id, member]));
    return channels
      .people()
      .filter((person) => person.memberId !== self)
      .map((person) => {
        const member = members.get(person.memberId);
        return { ...person, online: member?.online === true, email: member?.email ?? null };
      });
  };
}

export interface ChannelCreatePeople {
  members: () => GroupPerson[];
  known: () => KnownPerson[];
  directory: () => PeopleDirectory;
  ownEmail: () => string | null;
  openMembers: () => void;
}

const AGENTS_ONLY: ChannelCreatePeople = {
  members: () => [],
  known: () => [],
  directory: () => EMPTY_PEOPLE_DIRECTORY,
  ownEmail: () => null,
  openMembers: () => undefined,
};

export function useDesktopChannelPeople(): ChannelCreatePeople {
  const channels = useChannels();
  const { activeServerId } = useServers();
  const { openServerSettings } = useServerSettings();
  const { centralAuth } = useAuth();
  const members = useServerPeople();
  const known = useKnownPeople();
  const { directory } = usePeopleDirectory(() => channels.invites.supported());
  return {
    members,
    known,
    directory,
    ownEmail: () => {
      const auth = centralAuth();
      return auth.status === "signed_in" ? auth.user.email : null;
    },
    openMembers: () => openServerSettings(activeServerId(), null, "members"),
  };
}

export function ChannelCreateDialog(props: { usePeople?: (() => ChannelCreatePeople) | undefined }) {
  const channels = useChannels();
  const { t, sourceText } = useText();
  const source = untrack(() => props.usePeople)?.() ?? AGENTS_ONLY;
  const channelId = crypto.randomUUID();
  const people = source.members;
  const peopleShown = () => channels.groupChatSupported();
  const agentList = channels.agents;
  const invitable = () =>
    mergeInvitablePeople({
      directory: source.directory().people,
      known: source.known(),
      earlier: picked.emails.map((email) => ({ email, name: null, avatarUrl: null })),
      ownEmail: source.ownEmail(),
      taken: new Set(),
    });
  const [picked, setPicked] = createStore<{
    people: string[];
    emails: string[];
    linkOnly: string[];
    agents: string[];
    name: string;
    search: string;
  }>({
    people: [],
    emails: [],
    linkOnly: [],
    agents: [],
    name: "",
    search: "",
  });
  const filteredAgents = () => agentList().filter((agent) => matchesAgentSearch(agent, picked.search));
  const toggle = (key: "people" | "emails" | "linkOnly" | "agents", id: string, checked: boolean) =>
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
      invitedNames: picked.emails.map(
        (email) => invitable().find((person) => person.email === email)?.name ?? email.split("@")[0] ?? email,
      ),
    });
  const ready = () =>
    canCreateGroupChat({
      people: picked.people.length,
      agents: picked.agents.length,
      invited: picked.emails.length,
    });
  async function create(): Promise<void> {
    const emails = [...picked.emails];
    const linkOnly = new Set(picked.linkOnly);
    const saved = await channels.command({
      type: "save",
      operationId: crypto.randomUUID(),
      channelId,
      draft: snapshot(draft()),
    });
    if (saved && emails.length > 0) {
      const people = invitable();
      await channels.invites.addToNewChat(
        channelId,
        emails.map((email) => {
          const listed = linkOnly.has(email) ? undefined : people.find((person) => person.email === email);
          const userId = listed?.userId ?? null;
          return userId ? { userId, email } : { userId: null, email };
        }),
      );
    }
  }
  const invite = () => {
    channels.closeEditor();
    source.openMembers();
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
                if (ready() && !channels.state.pending) void create();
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
                    <GroupPeoplePicker
                      members={people()}
                      selected={picked.people}
                      idPrefix="group-person"
                      onToggle={(id, checked) => toggle("people", id, checked)}
                      people={channels.invites.supported() ? invitable() : undefined}
                      pickedEmails={picked.emails}
                      onToggleEmail={(email, checked, linkOnly) => {
                        toggle("emails", email, checked);
                        toggle("linkOnly", email, checked && linkOnly);
                      }}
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
                    ? t("channel.group.create.selected", {
                        count: picked.people.length + picked.emails.length + picked.agents.length,
                      })
                    : picked.emails.length > 0
                      ? t("people.publish.needed")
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
