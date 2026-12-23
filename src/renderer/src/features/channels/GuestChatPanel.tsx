import type { ChannelPage, ChatGuestView, ServerSummary, TeamPerson } from "@codebot/contracts/ipc";
import { isVisitingAgentId } from "@codebot/contracts/visiting-agents";
import { Badge, Bot, Button, LogOut, Search } from "@codebot/ui";
import { SettingsPanel, SettingsPanelContent, SettingsPanelHeader } from "@codebot/ui/components/SettingsPanel";
import type { AgentProfile } from "@codebot/ui/data";
import { ChannelAvatar } from "@codebot/ui/features/channels/ChannelAvatar";
import { ChannelMemberRow } from "@codebot/ui/features/channels/ChannelMemberRow";
import { GroupPersonRow } from "@codebot/ui/features/channels/GroupChatParts";
import { ChatMuteQuickAction } from "@codebot/ui/features/sidebar/ChatMuteItems";
import { useText } from "@codebot/ui/text";
import { createEffect, For, Show } from "solid-js";
import { createSidePanelWidth, readSidePanelWidth, saveSidePanelWidth } from "../../components/side-panel-width";
import type { ConversationChannelSettingsPaneProps } from "../conversation/conversation-types";
import { useServerSettings } from "../servers/server-settings";
import { useServers } from "../servers/servers-context";
import { useChannels } from "./channels-context";
import { GroupHeading, QuickAction } from "./GroupSettingsParts";
import type { GroupChatView } from "./group-chat-view";
import { VisitingAgentsBlock } from "./VisitingAgents";

export interface GuestPanelChat {
  view: () => ChatGuestView;
  page: () => ChannelPage | null;
  group: GroupChatView;
  hostName: () => string;
  host: () => TeamPerson;
  server: () => ServerSummary;
  agents: () => AgentProfile[];
  bringAgent: () => (() => void) | undefined;
}

export function GuestChatSettingsPane(
  props: ConversationChannelSettingsPaneProps & { channelId: string; chat: GuestPanelChat },
) {
  const channels = useChannels();
  const servers = useServers();
  const { requestLeaveServer } = useServerSettings();
  const { t } = useText();
  const [panelWidth, setPanelWidth] = createSidePanelWidth();
  createEffect(panelWidth, (width) => {
    props.onWidthChange(width);
  });
  const channel = () => {
    const page = props.chat.page();
    return page?.channel.id === props.channelId ? page.channel : undefined;
  };
  const members = () =>
    (channel()?.members ?? []).map((member) => ({
      agentId: member.agentId,
      agent: props.chat.agents().find((agent) => agent.id === member.agentId),
    }));
  const visiting = () => channels.visiting.of(props.channelId);
  const peopleTotal = () => Math.max(channel()?.people?.length ?? 0, 1);
  const agentTotal = () =>
    members().length + visiting().agents.filter((agent) => isVisitingAgentId(agent.agentId)).length;
  const counts = () =>
    agentTotal() > 0
      ? t("channel.page.counts", {
          people: t("channel.page.peopleCount", { count: peopleTotal() }),
          agents: t("channel.page.agentCount", { count: agentTotal() }),
        })
      : t("channel.page.peopleCount", { count: peopleTotal() });
  const askOff = () => !props.chat.view().mayAskAgents;
  const bringOff = () =>
    channels.visiting.supported() && channels.visiting.loaded(props.channelId) && !visiting().mayBring;

  return (
    <SettingsPanel
      onResizeEnd={saveSidePanelWidth}
      preferredWidth={readSidePanelWidth}
      id="channel-side-panel"
      label={t("channel.panel.label")}
      width={panelWidth()}
      maxWidth={props.maxWidth}
      onResize={setPanelWidth}
    >
      <SettingsPanelHeader
        title={t("channel.settings.title")}
        onClose={props.onClose}
        closeLabel={t("channel.panel.close")}
      />
      <SettingsPanelContent>
        <Show when={channel()}>
          {(current) => (
            <div class="channel-editor group-settings guest-chat-settings">
              <header class="gs-hero">
                <ChannelAvatar
                  members={current().members}
                  people={current().people}
                  profiles={channels.people()}
                  agents={props.chat.agents()}
                  layout="cluster"
                  icon={current().icon}
                  imageUrl={current().imageUrl}
                  channelId={current().id}
                  name={current().name}
                />
                <h2 class="gs-name guest-chat-settings-name" dir="auto">
                  {current().name}
                </h2>
                <p class="gs-counts">{counts()}</p>
              </header>

              <nav class="gs-quick" aria-label={t("channel.page.quick")}>
                <Show when={props.chat.bringAgent()}>
                  {(bring) => (
                    <QuickAction icon={<Bot aria-hidden="true" />} label={t("guest-chat.bring")} onClick={bring()} />
                  )}
                </Show>
                <Show when={props.onSearch}>
                  {(search) => (
                    <QuickAction
                      icon={<Search aria-hidden="true" />}
                      label={t("channel.page.search")}
                      onClick={search()}
                    />
                  )}
                </Show>
                <ChatMuteQuickAction
                  muted={props.chat.server().notificationsMuted}
                  onSetMuted={(muted, until) =>
                    void servers.setServerMuted(
                      props.chat.server().id,
                      muted,
                      until === undefined ? undefined : until - Date.now(),
                    )
                  }
                />
              </nav>

              <section class="gs-section" aria-labelledby="gs-people-title">
                <GroupHeading id="gs-people-title" title={t("channel.page.peopleTitle")} count={peopleTotal()} />
                <ul class="gs-card gs-list" aria-labelledby="gs-people-title">
                  <For each={props.chat.group.people()}>
                    {(person) => (
                      <li class="gs-person">
                        <GroupPersonRow
                          person={person}
                          badge={
                            <Show when={person.memberId === props.chat.host().memberId}>
                              <Badge variant="secondary">{t("channel.page.owner")}</Badge>
                            </Show>
                          }
                        />
                      </li>
                    )}
                  </For>
                </ul>
              </section>

              <section class="gs-section" aria-labelledby="gs-agents-title">
                <GroupHeading id="gs-agents-title" title={t("channel.page.agentsTitle")} count={agentTotal()} />
                <Show when={members().length > 0}>
                  <ul class="gs-card gs-list" aria-labelledby="gs-agents-title">
                    <For each={members()}>
                      {(entry) => (
                        <li class="gs-person">
                          <ChannelMemberRow
                            agent={entry.agent}
                            fallbackName={t("channel.members.unavailable", { id: entry.agentId })}
                          />
                        </li>
                      )}
                    </For>
                  </ul>
                </Show>
                <VisitingAgentsBlock channelId={props.channelId} hideBring />
                <Show when={askOff()}>
                  <p class="gs-note">{t("guest-chat.panel.askOff", { host: props.chat.hostName() })}</p>
                </Show>
                <Show when={bringOff()}>
                  <p class="gs-note">{t("guest-chat.panel.bringOff", { host: props.chat.hostName() })}</p>
                </Show>
              </section>

              <Button
                type="button"
                variant="ghost"
                class="guest-chat-leave"
                onClick={(event: MouseEvent & { currentTarget: HTMLButtonElement }) =>
                  requestLeaveServer(props.chat.server().id, event.currentTarget)
                }
              >
                <LogOut aria-hidden="true" />
                {t("guest-chat.rail.leave")}
              </Button>
            </div>
          )}
        </Show>
      </SettingsPanelContent>
    </SettingsPanel>
  );
}
