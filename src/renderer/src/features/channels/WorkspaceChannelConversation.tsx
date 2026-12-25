import type { AgentStatus, BrowserTakeoverRequest, CentralAuthUser, ChatGuestView } from "@codebot/contracts/ipc";
import { isVisitingAgentId } from "@codebot/contracts/visiting-agents";
import type { AgentProfile } from "@codebot/ui/data";
import { useText } from "@codebot/ui/text";
import { createMemo, createSignal, Show } from "solid-js";
import { useNavigation } from "../../navigation";
import { usePlatform } from "../../platform";
import { quitShortcutHintShown } from "../../quit-shortcut-hint";
import { useTurns } from "../../turns";
import { useAuth } from "../account/account-context";
import { useAdvancedFeatures } from "../advanced/advanced-features-context";
import { useAgents } from "../agents/agents-context";
import { useBrowserTabs } from "../browser/browser-context";
import { useConnectors } from "../connectors/connectors-context";
import { Conversation } from "../conversation/Conversation";
import { createComposerReturnFocus } from "../conversation/composer-return-focus";
import { trackUsageLimitShown, useUsageLimitAsk } from "../conversation/usage-limit-ask";
import { useRemoteDesktop } from "../remote-desktop/remote-desktop-context";
import {
  remoteMcpSignIn,
  remoteRoutineRecovery,
  serverCanAdminister,
  serverSendsWebhookTests,
  serverSetsWebhookSenderSecret,
  serverSupportsCapability,
} from "../servers/server-capabilities";
import { createServerResponseStyle } from "../servers/server-personality";
import { useServerScope } from "../servers/server-scope";
import { useServerSettings } from "../servers/server-settings";
import { useServers } from "../servers/servers-context";
import { appSettingRowOpener } from "../settings/setting-link-targets";
import { useSettings } from "../settings/settings-context";
import { isReaderAuthor } from "../team/reader-identity";
import { usePresence } from "../team/team-context";
import { useWindowPage } from "../window/window-page-context";
import { lookProfile } from "./agent-look-profile";
import { ChannelErrorNotice, ChannelRemovedNotice } from "./ChannelConversationParts";
import { createChannelConversation } from "./channel-conversation";
import { useChannels } from "./channels-context";
import { GuestAskNotice } from "./GuestAskNotice";
import { GuestOfflineNotice, guestAgents, guestChannelSource } from "./GuestChatParts";
import type { GuestChatScope } from "./guest-chats-context";

export function WorkspaceChannelConversation(props: { account: () => CentralAuthUser }) {
  const channels = useChannels();
  return (
    <Show when={channels.state.selectedId} keyed>
      {(channelId) => (
        <Show when={channels.state.removed?.id !== channelId} fallback={<ChannelRemovedNotice />}>
          <DesktopChannelConversation channelId={channelId} account={props.account} />
        </Show>
      )}
    </Show>
  );
}

export function DesktopChannelConversation(props: {
  channelId: string;
  account: () => CentralAuthUser;
  guest?: { view: () => ChatGuestView; scope: GuestChatScope } | undefined;
}) {
  const channels = useChannels();
  const { t } = useText();
  const platform = usePlatform();
  const scope = useServerScope();
  const connectors = useConnectors();
  const { selectAgent, messageFocusRequest, globalSearchOpen } = useNavigation();
  const auth = useAuth();
  const guest = props.guest;
  const ownPresence = usePresence();
  const ownServers = useServers();
  const { activeServerSupportsCapability, joinServerOpen } = ownServers;
  const activeServer = guest ? guest.scope.server : ownServers.activeServer;
  const teamPresence = guest ? guest.scope.presence : ownPresence.teamPresence;
  const readerMemberId = guest ? () => guest.view().memberId : ownPresence.readerMemberId;
  const connectionReady = guest ? guest.scope.ready : scope.loaded;
  const advanced = useAdvancedFeatures();
  const { serverSettingsOpen, openServerSettings } = useServerSettings();
  const openServerUpdates = () => {
    const server = activeServer();
    if (server) openServerSettings(server.id, null, "updates");
  };
  const {
    appSettingsOpen,
    skillsMarketplaceOpen,
    setSkillsMarketplaceOpen,
    setPendingMcpSignIn,
    mcpSignIns,
    refreshMcpSignIns,
    generalSettings,
    openAppSettingRow,
  } = useSettings();
  const { agentStatus, agentList, updateAgent, setAgentAvatar, userPausedAgentIds } = useAgents();
  const { approvals, pendingPrompts, usageLimits } = useTurns();
  const {
    browserTabs,
    activeBrowserTabId,
    browserVisibilitySuspended,
    browserControlState,
    activateBrowserTab,
    closeBrowserTab,
  } = useBrowserTabs();
  const { activeRemoteDesktopSession, remoteDesktopWorkspaceVisible, openRemoteDesktopWorkspace } = useRemoteDesktop();
  const windowPage = useWindowPage();
  createComposerReturnFocus(windowPage.conversationCovered);
  const isOwnSender = (senderId: string) => {
    const state = auth.centralAuth();
    return isReaderAuthor(senderId, {
      memberId: readerMemberId(),
      accountUserId: state.status === "signed_in" ? state.user.id : null,
      onOwnComputer: activeServer()?.kind === "local",
    });
  };
  const takeovers = createMemo(() => {
    const requests: BrowserTakeoverRequest[] = [];
    for (const event of Object.values(pendingPrompts()))
      if (event?.type === "browser-takeover-requested") requests.push(event.request);
    return requests;
  });
  const prompts = createMemo(() =>
    Object.values(pendingPrompts()).flatMap((event) => (event?.type === "prompt" ? [event] : [])),
  );
  const guestProfile = (id: string, name: string) =>
    isVisitingAgentId(id)
      ? channels.visiting.profile(props.channelId, id, name)
      : lookProfile(id, name, guest?.scope.looks().get(id));
  const view = createChannelConversation({
    channelId: props.channelId,
    guestAgent: guest ? (id) => shownGuestAgents().find((agent) => agent.id === id) : undefined,
    isOwnSender,
    connectionReady,
    hostOffline: () => hostOffline(),
    routines: {
      localHost: () => activeServer()?.kind === "local",
      onceSchedule: () => serverSupportsCapability(activeServer(), "routines-once-v1"),
      eventsServerId: () => (serverCanAdminister(activeServer(), "events-v1") ? activeServer()?.id : undefined),
      routineRecovery: () => remoteRoutineRecovery(activeServer()),
      webhookTests: () => serverSendsWebhookTests(activeServer()),
      webhookSenderSecret: () => serverSetsWebhookSenderSecret(activeServer()),
    },
    approvals: guest ? () => [] : approvals,
    takeovers: guest ? () => [] : takeovers,
    prompts: guest ? () => [] : prompts,
    pausedAgentIds: userPausedAgentIds,
  });
  const guestPage = () => {
    const page = channels.state.page;
    return page?.channel.id === props.channelId ? page : null;
  };
  const shownGuestAgents = createMemo((): AgentProfile[] =>
    guest ? guestAgents(guest.view(), guestPage(), guestProfile) : [],
  );
  const [bringOpen, setBringOpen] = createSignal(false);
  const bringAgent = () =>
    channels.visiting.supported() && channels.visiting.of(props.channelId).mayBring && !hostOffline()
      ? () => setBringOpen(true)
      : undefined;
  const guestMentionAgents = () => [
    ...(guest?.view().mayAskAgents ? guest.view().agents.map((agent) => guestProfile(agent.id, agent.name)) : []),
    ...view.mentionAgents(),
  ];
  const hostOffline = () =>
    guest?.scope.hostOffline() ?? (activeServer()?.state === "offline" || activeServer()?.state === "error");
  const channelSource = createMemo(() => {
    if (!guest) return view.source;
    return guestChannelSource(view.source, {
      view: guest.view,
      page: guestPage,
      group: view.group,
      hostName: () => guest.scope.hostName() ?? t("guest-chat.hostFallback"),
      host: guest.scope.host,
      faces: guest.scope.otherPeople,
      hostOffline,
      server: guest.scope.server,
      agents: shownGuestAgents,
      bringAgent,
      bringOpen,
      closeBring: () => setBringOpen(false),
    });
  });
  const usageLimitAskFor = useUsageLimitAsk();
  const usageLimitAsk = createMemo(() => {
    const page = channels.state.page;
    if (guest || page?.channel.id !== props.channelId || page.channel.archived) return undefined;
    const limits = usageLimits();
    for (const task of page.tasks) {
      const agentId = task.ownerAgentId ?? page.channel.leadAgentId;
      if (task.state !== "queued" || !agentId || !(agentId in limits)) continue;
      const ask = usageLimitAskFor(
        agentList().find((agent) => agent.id === agentId),
        true,
      );
      if (ask) return { agentId, ask };
    }
    return undefined;
  });
  trackUsageLimitShown(usageLimitAsk);
  const shownAgentStatus = (): AgentStatus => {
    if (guest) return { ...agentStatus(), phase: "ready" };
    return connectionReady() ? agentStatus() : { ...agentStatus(), phase: "starting" };
  };
  const responseStyle = createServerResponseStyle(() => (guest ? undefined : activeServer()), window.codebot.hostAdmin);
  return (
    <Conversation
      channel={channelSource()}
      hostCalls={guest?.scope.calls.conversation}
      notice={
        <Show
          when={guest && hostOffline()}
          fallback={
            <>
              <Show when={!guest}>
                <GuestAskNotice channelId={props.channelId} />
              </Show>
              <ChannelErrorNotice />
            </>
          }
        >
          <GuestOfflineNotice hostName={guest?.scope.hostName() ?? t("guest-chat.hostFallback")} />
        </Show>
      }
      platform={platform.appInfo()?.platform}
      connectors={connectors.active}
      appSettingOpener={appSettingRowOpener(
        () => ({
          platform: platform.appInfo()?.platform,
          chatWindow: platform.chatWindow !== null,
          advanced: advanced.settings(),
        }),
        openAppSettingRow,
      )}
      agentStatus={shownAgentStatus()}
      agent={undefined}
      agents={guest ? shownGuestAgents() : agentList()}
      mentionAgents={guest ? guestMentionAgents() : view.mentionAgents()}
      modelOptions={[]}
      messages={view.messages()}
      unreadCount={view.unreadCount()}
      firstUnreadMessageId={view.firstUnreadMessageId()}
      loaded={view.loaded()}
      hasOlder={view.hasOlder()}
      unloadedHistory={view.unloadedHistory()}
      queue={undefined}
      browserTabs={guest ? [] : browserTabs()}
      activeBrowserTabId={guest ? null : activeBrowserTabId()}
      browserVisibilitySuspended={browserVisibilitySuspended()}
      workspaceCovered={windowPage.conversationCovered()}
      browserControlState={browserControlState()}
      onOpenServerUpdates={guest ? undefined : openServerUpdates}
      server={activeServer()}
      responseStyle={responseStyle()}
      presence={teamPresence()}
      currentUserEmail={props.account().email}
      currentUserChatColor={props.account().chatColor}
      isOwnSender={isOwnSender}
      browserEnabled={
        !guest &&
        advanced.browserEnabled() &&
        !platform.landingPreview &&
        activeServerSupportsCapability("browser-control")
      }
      openLinksInBrowser={generalSettings().externalLinkTarget.kind === "codebot"}
      remoteDesktopSessionActive={Boolean(activeRemoteDesktopSession())}
      remoteDesktopVisible={remoteDesktopWorkspaceVisible()}
      remoteDesktopEnabled={
        !guest &&
        advanced.enabled("remoteDesktop") &&
        !platform.landingPreview &&
        activeServerSupportsCapability("remote-desktop")
      }
      prompt={guest ? undefined : view.prompt()}
      promptUiBlock={guest ? undefined : view.promptUiBlock()}
      approval={guest ? undefined : view.approval()}
      usageLimitAsk={usageLimitAsk()?.ask}
      browserTakeover={guest ? undefined : view.browserTakeover()}
      activeTurnId={view.activeTurnId()}
      skillsMarketplaceOpen={skillsMarketplaceOpen()}
      mcpSettingsOpen={skillsMarketplaceOpen()}
      globalOverlayOpen={
        globalSearchOpen() ||
        joinServerOpen() ||
        serverSettingsOpen() ||
        appSettingsOpen() ||
        skillsMarketplaceOpen() ||
        quitShortcutHintShown()
      }
      settingsRequest={view.settingsRequest()}
      messageFocusRequest={messageFocusRequest()}
      onSelectAgent={selectAgent}
      onUpdateAgent={updateAgent}
      onSetAgentAvatar={setAgentAvatar}
      onSendMessage={view.onSendMessage}
      onMarkRead={view.onMarkRead}
      onLoadOlder={view.onLoadOlder}
      onSearchMessages={view.onSearchMessages}
      onOpenSearchMessage={view.onOpenSearchMessage}
      onTypingChange={(typingId, typing) => channels.setTyping(typingId, typing)}
      onAnswerPrompt={view.onAnswerPrompt}
      onRespondToApproval={view.onRespondToApproval}
      onRespondToBrowserTakeover={view.onRespondToBrowserTakeover}
      onCancelQueuedMessage={() => {}}
      onSteerQueuedMessage={() => undefined}
      onUpdateQueuedMessage={() => Promise.resolve(false)}
      onReorderQueue={() => {}}
      onActivateBrowserTab={activateBrowserTab}
      onCloseBrowserTab={closeBrowserTab}
      onOpenRemoteDesktop={openRemoteDesktopWorkspace}
      onStop={view.onStop}
      onDeleteMessage={view.deleteMessageAction()}
      canDeleteMessage={view.canDeleteMessage}
      onOpenMcpSignIn={(() => {
        const server = activeServer();
        if (guest || !server || (server.kind === "remote" && !remoteMcpSignIn(server))) return undefined;
        return (mcpServerId: string) => {
          setPendingMcpSignIn(mcpServerId);
          setSkillsMarketplaceOpen(true);
        };
      })()}
      mcpSignedIn={(mcpServerId) => {
        const known = mcpSignIns();
        return known?.serverId === activeServer()?.id && known?.states[mcpServerId]?.signedIn === true;
      }}
      refreshMcpSignIns={() => refreshMcpSignIns(activeServer()?.id)}
    />
  );
}
