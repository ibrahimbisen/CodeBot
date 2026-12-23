import type { ChannelAgentState, ChannelPage, ChannelPerson, ChatGuestView, TeamPerson } from "@codebot/contracts/ipc";
import { channelRoutingConversationEvent } from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { Button, CloudOff, UsersRound } from "@codebot/ui";
import type { AgentProfile } from "@codebot/ui/data";
import { ChannelAvatar } from "@codebot/ui/features/channels/ChannelAvatar";
import { GroupTypingLine } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import { For, Show } from "solid-js";
import type { ConversationChannelSource } from "../conversation/conversation-types";
import { ChannelEmptyState } from "./ChannelConversationParts";
import { useChannels } from "./channels-context";
import { GuestChatSettingsPane, type GuestPanelChat } from "./GuestChatPanel";
import type { GroupChatView } from "./group-chat-view";
import { guestHeaderNames } from "./guest-chat-state";
import { VisitingAgentDialog, VisitingAgentLines } from "./VisitingAgents";

const ROUTING_TEXT = /^(?:Assigned to|Continuing existing work with) (.+)\.$/s;

export function guestAgents(
  view: ChatGuestView,
  page: ChannelPage | null,
  profile: (id: string, name: string) => AgentProfile,
): AgentProfile[] {
  const names = new Map(view.agents.map((agent) => [agent.id, agent.name]));
  for (const entry of page?.messages ?? []) {
    const routing = channelRoutingConversationEvent(entry.message);
    const named = routing ? ROUTING_TEXT.exec(entry.message.text)?.[1] : undefined;
    if (routing && named && !names.has(routing.agentId)) names.set(routing.agentId, named);
    else if (!routing && entry.author.kind === "agent" && !names.has(entry.author.id))
      names.set(entry.author.id, entry.author.name);
  }
  for (const state of page?.agentStates ?? []) if (!names.has(state.agentId)) names.set(state.agentId, state.name);
  return [...names].map(([id, name]) => profile(id, name));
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
  agents: readonly AgentProfile[];
  group: GroupChatView;
  onOpenSettings: () => void;
}) {
  const channels = useChannels();
  const { t, format } = useText();
  const subtitle = () => {
    const names = guestHeaderNames(props.group.others(), props.host.memberId);
    if (names.length === 0) return t("guest-chat.header.host", { host: props.hostName });
    const first = names.slice(0, GUEST_HEADER_NAMES);
    const rest = names.length - first.length;
    const people =
      rest > 0 ? t("guest-chat.header.more", { names: first.join(", "), count: rest }) : format.list(first);
    return t("guest-chat.header.people", { host: props.hostName, people });
  };
  const page = () => {
    const current = channels.state.page;
    return current?.channel.id === props.channelId ? current : null;
  };
  return (
    <Show when={page()}>
      {(current) => (
        <>
          <Button
            variant="ghost"
            size="sm"
            class={["conversation-title channel-title no-drag", { "guest-chat-title-offline": props.hostOffline }]}
            aria-label={t("channel.settings.title")}
            onClick={props.onOpenSettings}
          >
            <ChannelAvatar
              members={current().channel.members}
              people={props.faces}
              host={props.host}
              profiles={channels.people()}
              agents={props.agents}
              icon={current().channel.icon}
              imageUrl={current().channel.imageUrl}
              channelId={current().channel.id}
              name={current().channel.name}
            />
            <span class="channel-header-copy">
              <h1>{current().channel.name}</h1>
              <span class="channel-header-title">{subtitle()}</span>
            </span>
          </Button>
          <Button
            variant="ghost"
            size="sm"
            class="group-people-button no-drag"
            aria-label={t("guest-chat.people.open")}
            onClick={props.onOpenSettings}
          >
            <UsersRound aria-hidden="true" />
            <span>{current().channel.people?.length ?? 0}</span>
          </Button>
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
  group: GroupChatView;
}) {
  const channels = useChannels();
  const states = () => {
    const page = channels.state.page;
    return page?.channel.id === props.channelId && !props.hostOffline ? (page.agentStates ?? []) : [];
  };
  return (
    <>
      <VisitingAgentLines channelId={props.channelId} />
      <GroupTypingLine names={props.group.typingNames()} />
      <GuestAgentStates channelId={props.channelId} hostName={props.hostName} states={states()} />
    </>
  );
}

export function guestChannelSource(
  base: ConversationChannelSource,
  guest: GuestPanelChat & {
    faces: () => readonly ChannelPerson[];
    hostOffline: () => boolean;
    bringOpen: () => boolean;
    closeBring: () => void;
  },
): ConversationChannelSource {
  const mayAsk = () => guest.view().mayAskAgents && guest.view().agents.length > 0;
  const group = { ...guest.group, hasAgents: mayAsk };
  return {
    ...base,
    guest: true,
    bringAgent: guest.bringAgent,
    stopAwaitingReply: undefined,
    workers: () =>
      guest.hostOffline()
        ? []
        : (guest.page()?.agentStates ?? [])
            .filter((state) => state.state === "working")
            .map((state) => ({ id: state.agentId, name: state.name })),
    group: base.group && {
      ...base.group,
      callsAgents: (text) => mayAsk() && base.group?.callsAgents(text) === true,
    },
    HeaderTitle: (props) => (
      <GuestChatHeader
        channelId={base.id}
        hostName={guest.hostName()}
        host={guest.host()}
        hostOffline={guest.hostOffline()}
        faces={guest.faces()}
        agents={guest.agents()}
        group={guest.group}
        onOpenSettings={props.onOpenSettings}
      />
    ),
    SettingsPane: (props) => (
      <GuestChatSettingsPane
        channelId={base.id}
        chat={guest}
        maxWidth={props.maxWidth}
        onWidthChange={props.onWidthChange}
        onClose={props.onClose}
        onSearch={props.onSearch}
      />
    ),
    AboveComposer: () => (
      <>
        <GuestAboveComposer
          channelId={base.id}
          hostName={guest.hostName()}
          hostOffline={guest.hostOffline()}
          group={guest.group}
        />
        <Show when={guest.bringOpen()}>
          <VisitingAgentDialog channelId={base.id} onClose={guest.closeBring} />
        </Show>
      </>
    ),
    EmptyState: () => <ChannelEmptyState channelId={base.id} group={group} />,
  };
}

export function guestUpdateText(): string {
  return sourceText("error.chat.guestAppUpdate");
}
