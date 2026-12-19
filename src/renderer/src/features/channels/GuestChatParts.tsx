import type { ChannelAgentState, ChannelPage, ChannelPerson, ChatGuestView, TeamPerson } from "@codebot/contracts/ipc";
import { channelRoutingConversationEvent } from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { Button, CloudOff, Dialog, IconButton, UsersRound, X } from "@codebot/ui";
import type { AgentProfile } from "@codebot/ui/data";
import { ChannelAvatar } from "@codebot/ui/features/channels/ChannelAvatar";
import { GroupPersonRow, GroupTypingLine } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import { createSignal, For, Show } from "solid-js";
import type { ConversationChannelSource } from "../conversation/conversation-types";
import { ChannelEmptyState } from "./ChannelConversationParts";
import { useChannels } from "./channels-context";
import type { GroupChatView } from "./group-chat-view";
import { VisitingAgentLines, VisitingAgentsBlock } from "./VisitingAgents";

export function guestAgentProfile(agent: ChatGuestView["agents"][number]): AgentProfile {
  return {
    id: agent.id,
    name: agent.name,
    title: "",
    description: "",
    notifications: true,
    provider: "claude",
    model: "",
    reasoningEffort: "medium",
    threadId: null,
    avatarSeed: agent.id,
    avatarHue: null,
    avatarUrl: null,
    time: "",
    preview: "",
  };
}

const ROUTING_TEXT = /^(?:Assigned to|Continuing existing work with) (.+)\.$/s;

export function guestAgents(view: ChatGuestView, page: ChannelPage | null): AgentProfile[] {
  const names = new Map(view.agents.map((agent) => [agent.id, agent.name]));
  for (const entry of page?.messages ?? []) {
    const routing = channelRoutingConversationEvent(entry.message);
    const named = routing ? ROUTING_TEXT.exec(entry.message.text)?.[1] : undefined;
    if (routing && named && !names.has(routing.agentId)) names.set(routing.agentId, named);
    else if (!routing && entry.author.kind === "agent" && !names.has(entry.author.id))
      names.set(entry.author.id, entry.author.name);
  }
  return [...names].map(([id, name]) => guestAgentProfile({ id, name }));
}

function GuestPeopleDialog(props: { channelId: string; group: GroupChatView; onClose: () => void }) {
  const { t } = useText();
  return (
    <Dialog.Root open onOpenChange={(open) => !open && props.onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay class="channel-dialog-backdrop">
          <Dialog.Content class="channel-create-dialog group-chat-dialog group-people-dialog">
            <header class="channel-dialog-header">
              <Dialog.Title>{t("guest-chat.people.title")}</Dialog.Title>
              <IconButton label={t("channel.group.close")} variant="ghost" onClick={props.onClose}>
                <X />
              </IconButton>
            </header>
            <div class="group-chat-body group-people-body">
              <section class="channel-picker" aria-label={t("guest-chat.people.title")}>
                <div class="group-people-list">
                  <For each={props.group.people()}>
                    {(person) => (
                      <div class="group-person-entry">
                        <GroupPersonRow person={person} />
                      </div>
                    )}
                  </For>
                </div>
                <VisitingAgentsBlock channelId={props.channelId} />
              </section>
            </div>
          </Dialog.Content>
        </Dialog.Overlay>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

const GUEST_HEADER_NAMES = 2;

export function GuestOfflineNotice(props: { hostName: string }) {
  const { t } = useText();
  return (
    <div class="group-offline guest-chat-offline" role="status">
      <CloudOff aria-hidden="true" />
      <span>
        {t("guest-chat.offline.title", { host: props.hostName })} {t("guest-chat.offline.bar")}
      </span>
    </div>
  );
}

function GuestChatHeader(props: {
  channelId: string;
  hostName: string;
  host: TeamPerson;
  hostOffline: boolean;
  faces: readonly ChannelPerson[];
  group: GroupChatView;
}) {
  const channels = useChannels();
  const { t, format } = useText();
  const subtitle = () => {
    const names = props.group
      .others()
      .filter((person) => person.memberId !== props.host.memberId)
      .map((person) => person.name);
    if (names.length === 0) return t("guest-chat.header.host", { host: props.hostName });
    const first = names.slice(0, GUEST_HEADER_NAMES);
    const rest = names.length - first.length;
    const people =
      rest > 0 ? t("guest-chat.header.more", { names: first.join(", "), count: rest }) : format.list(first);
    return t("guest-chat.header.people", { host: props.hostName, people });
  };
  const [peopleOpen, setPeopleOpen] = createSignal(false);
  const page = () => {
    const current = channels.state.page;
    return current?.channel.id === props.channelId ? current : null;
  };
  return (
    <Show when={page()}>
      {(current) => (
        <>
          <div class={["conversation-title channel-title no-drag", { "guest-chat-title-offline": props.hostOffline }]}>
            <ChannelAvatar
              members={[]}
              people={props.faces}
              host={props.host}
              profiles={channels.people()}
              agents={[]}
              icon={current().channel.icon}
              imageUrl={current().channel.imageUrl}
              channelId={current().channel.id}
              name={current().channel.name}
            />
            <span class="channel-header-copy">
              <h1>{current().channel.name}</h1>
              <span class="channel-header-title">{subtitle()}</span>
            </span>
          </div>
          <Button
            variant="ghost"
            size="sm"
            class="group-people-button no-drag"
            aria-label={t("guest-chat.people.open")}
            onClick={() => setPeopleOpen(true)}
          >
            <UsersRound aria-hidden="true" />
            <span>{current().channel.people?.length ?? 0}</span>
          </Button>
          <Show when={peopleOpen()}>
            <GuestPeopleDialog channelId={props.channelId} group={props.group} onClose={() => setPeopleOpen(false)} />
          </Show>
        </>
      )}
    </Show>
  );
}

function GuestAgentStates(props: { channelId: string; hostName: string; states: readonly ChannelAgentState[] }) {
  const channels = useChannels();
  const { t, sourceText: localized } = useText();
  const approvals = () => props.states.filter((state) => state.state === "approval");
  const failures = () => props.states.filter((state) => state.state === "failed");
  return (
    <>
      <For each={approvals()}>
        {(state) => (
          <p class="channel-wait-note" role="status">
            {t("guest-chat.agent.approval", { name: state.name, host: props.hostName })}
          </p>
        )}
      </For>
      <Show when={props.states.some((state) => state.earlier)}>
        <p class="channel-wait-note" role="status">
          {t("guest-chat.agent.earlier")}
        </p>
      </Show>
      <Show when={failures().length > 0}>
        <div class="channel-paused-tasks">
          <For each={failures()}>
            {(state) => (
              <section class="channel-paused-task" aria-label={t("guest-chat.agent.failed", { name: state.name })}>
                <div class="channel-paused-task-text">
                  <p class="channel-paused-task-subject">
                    <strong>{t("guest-chat.agent.failed", { name: state.name })}</strong>
                  </p>
                  <p class="channel-paused-task-reason">
                    {state.reason ? localized(state.reason) : t("guest-chat.agent.askAgain")}
                  </p>
                </div>
                <Show when={state.retry}>
                  <div class="channel-paused-task-actions">
                    <Button
                      size="xs"
                      onClick={() =>
                        void channels.command({
                          type: "resume",
                          operationId: crypto.randomUUID(),
                          channelId: props.channelId,
                          taskId: state.taskId,
                          recipientAgentId: null,
                        })
                      }
                    >
                      {t("common.tryAgain")}
                    </Button>
                  </div>
                </Show>
              </section>
            )}
          </For>
        </div>
      </Show>
    </>
  );
}

function GuestAboveComposer(props: {
  channelId: string;
  hostName: string;
  hostOffline: boolean;
  mayAskAgents: boolean;
  group: GroupChatView;
}) {
  const channels = useChannels();
  const { t } = useText();
  const states = () => {
    const page = channels.state.page;
    return page?.channel.id === props.channelId && !props.hostOffline ? (page.agentStates ?? []) : [];
  };
  return (
    <>
      <VisitingAgentLines channelId={props.channelId} />
      <GroupTypingLine names={props.group.typingNames()} />
      <Show when={props.mayAskAgents}>
        <div class="group-ask-agents">
          <span class="group-chat-hint">
            {props.group.askAgents() ? t("channel.group.askAgents.on") : t("channel.group.peopleTalk")}
          </span>
          <Button
            type="button"
            size="sm"
            variant={props.group.askAgents() ? "default" : "secondary"}
            aria-pressed={props.group.askAgents() ? "true" : "false"}
            onClick={() => props.group.setAskAgents(!props.group.askAgents())}
          >
            {t("channel.group.askAgents")}
          </Button>
        </div>
      </Show>
      <GuestAgentStates channelId={props.channelId} hostName={props.hostName} states={states()} />
    </>
  );
}

export function guestChannelSource(
  base: ConversationChannelSource,
  guest: {
    view: () => ChatGuestView;
    page: () => ChannelPage | null;
    group: GroupChatView;
    hostName: () => string;
    host: () => TeamPerson;
    faces: () => readonly ChannelPerson[];
    hostOffline: () => boolean;
  },
): ConversationChannelSource {
  const mayAsk = () => guest.view().mayAskAgents && guest.view().agents.length > 0;
  const group = { ...guest.group, hasAgents: mayAsk };
  return {
    ...base,
    guest: true,
    stopAwaitingReply: undefined,
    workers: () =>
      guest.hostOffline()
        ? []
        : (guest.page()?.agentStates ?? [])
            .filter((state) => state.state === "working" && !state.earlier)
            .map((state) => ({ id: state.agentId, name: state.name })),
    group: base.group && {
      ...base.group,
      callsAgents: (text) => mayAsk() && base.group?.callsAgents(text) === true,
    },
    HeaderTitle: () => (
      <GuestChatHeader
        channelId={base.id}
        hostName={guest.hostName()}
        host={guest.host()}
        hostOffline={guest.hostOffline()}
        faces={guest.faces()}
        group={guest.group}
      />
    ),
    SettingsPane: () => null,
    AboveComposer: () => (
      <GuestAboveComposer
        channelId={base.id}
        hostName={guest.hostName()}
        hostOffline={guest.hostOffline()}
        mayAskAgents={mayAsk()}
        group={guest.group}
      />
    ),
    EmptyState: () => <ChannelEmptyState channelId={base.id} group={group} />,
  };
}

export function guestUpdateText(): string {
  return sourceText("error.chat.guestAppUpdate");
}
