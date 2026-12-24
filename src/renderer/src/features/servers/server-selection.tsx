import type {
  AddedAgent,
  AgentProviderId,
  NotificationOpenedEvent,
  ServerAttentionChat,
  ServerSummary,
  WorkflowNotificationOpenedEvent,
} from "@codebot/contracts/ipc";
import { currentText } from "@codebot/ui/text";
import { onSettled } from "solid-js";
import { actionToast } from "../../action-toast";
import { desktopAnalytics } from "../../analytics";
import { useNavigation } from "../../navigation";
import { usePlatform } from "../../platform";
import { createSimpleContext } from "../../simple-context";
import { useAgents } from "../agents/agents-context";
import { useGuestChats } from "../channels/guest-chats-context";
import { useConversationController } from "../conversation/conversation-controller-context";
import { useDirectMessages } from "../conversation/direct-messages-context";
import { useSetup } from "../onboarding/onboarding-context";
import { useRemoteDesktop } from "../remote-desktop/remote-desktop-context";
import { useSettings } from "../settings/settings-context";
import { useWindowPage } from "../window/window-page-context";
import { watchAgentWorkflows } from "../workflows/agent-workflow-toast";
import { isGuestChatServer } from "./server-capabilities";
import { useServerSwitch } from "./server-switch";
import { useServers } from "./servers-context";
import { activeServerId, serversPort } from "./servers-port";

const ServerSelection = createSimpleContext({
  name: "Server selection",
  init: () => {
    const { servers, setServers, beginServerSelection } = useServers();
    const { pendingInviteUrl, setPendingInviteUrl, saveSetup } = useSetup();
    const { setSkillsMarketplaceOpen } = useSettings();
    const { disconnectRemoteDesktopWorkspace } = useRemoteDesktop();
    const {
      setBrowserVisibilitySuspended,
      setPendingAgentSelection,
      setPendingChannelSelection,
      setPendingDirectSelection,
      setPendingThreadSelection,
      setPreviousServerId,
    } = useServerSwitch();
    const { agentList, agentSetupOpen, creatingAgent } = useAgents();
    const { stopComposerTyping } = useConversationController();
    const { setDirectTyping } = useDirectMessages();
    const { chatWindow } = usePlatform();
    const windowPage = useWindowPage();
    const guestChats = useGuestChats();
    const { chatHistory } = useNavigation();
    chatHistory.setServerOpener((serverId) => void selectServer(serverId).catch(() => undefined));

    async function selectServer(
      serverId: string,
      trackSelection = true,
      recoverAuthoritativeServer = true,
    ): Promise<boolean> {
      if (agentSetupOpen() && creatingAgent()) return false;
      if (chatWindow) return false;
      if (isGuestChatServer(servers().find((server) => server.id === serverId))) {
        guestChats.openInvitedChat(serverId);
        return true;
      }
      const selectionIsCurrent = beginServerSelection();
      const analytics = desktopAnalytics.scope();
      const previousServerId = servers().find((server) => server.active)?.id;
      const switchingServers = Boolean(previousServerId && previousServerId !== serverId);
      if (switchingServers) setBrowserVisibilitySuspended(true);
      try {
        if (switchingServers) {
          stopComposerTyping();
          setDirectTyping(false);
          await disconnectRemoteDesktopWorkspace(false);
          if (!selectionIsCurrent()) return false;
          await serversPort()
            .browser.setVisible({ visible: false })
            .catch(() => undefined);
          if (!selectionIsCurrent()) return false;
        }
        let nextServers: ServerSummary[];
        try {
          nextServers = await serversPort().servers.select(serverId);
          if (!selectionIsCurrent()) return false;
          const authoritativeServerId = nextServers.find((server) => server.active)?.id;
          if (authoritativeServerId !== serverId) {
            if (authoritativeServerId) await selectServer(authoritativeServerId, false, false);
            return false;
          }
          if (trackSelection) {
            analytics.track("team_action", {
              action: "server_selected",
              result: "succeeded",
              server_kind: nextServers.find((server) => server.active)?.kind ?? "unknown",
            });
          }
        } catch (error) {
          if (!selectionIsCurrent()) return false;
          if (trackSelection) {
            analytics.track("team_action", {
              action: "server_selected",
              result: "failed",
              failure_code: "server_select_failed",
            });
          }
          if (recoverAuthoritativeServer) {
            const authoritativeServers = await serversPort()
              .servers.list()
              .catch(() => null);
            if (!selectionIsCurrent()) return false;
            const authoritativeServerId = authoritativeServers?.find((server) => server.active)?.id;
            if (authoritativeServerId && authoritativeServerId !== previousServerId) {
              await selectServer(authoritativeServerId, false, false);
            }
          }
          throw error;
        }
        if (switchingServers && previousServerId) setPreviousServerId(previousServerId);
        setServers(nextServers);
        return true;
      } finally {
        if (selectionIsCurrent()) setBrowserVisibilitySuspended(false);
      }
    }

    async function openInstalledMarketplaceAgent(agent: AddedAgent, serverId = "local"): Promise<void> {
      try {
        if (!(await selectServer(serverId, false))) return;
      } catch {
        actionToast.error(currentText().t("server.select.openAgentFailed", { name: agent.name }), {
          report: { operation: "team", source: "action", cause_code: "unknown" },
        });
        return;
      }
      setPendingAgentSelection(agent.id);
      setSkillsMarketplaceOpen(false);
    }

    /** A failed switch (an offline computer) tells the user; a click must not do nothing. */
    function reportNotificationFailed(): void {
      actionToast.error(currentText().t("server.select.openNotificationFailed"), {
        report: { operation: "team", source: "action", cause_code: "unknown" },
      });
    }

    async function openNotifiedAgent(event: NotificationOpenedEvent): Promise<void> {
      if (isGuestChatServer(servers().find((server) => server.id === event.serverId))) {
        guestChats.openInvitedChat(event.serverId);
        return;
      }
      const onServer = servers().find((server) => server.active)?.id === event.serverId;
      if (!onServer && !(await selectServer(event.serverId, false))) throw new Error("notification_switch_refused");
      if (event.channelId) {
        setPendingChannelSelection(event.channelId);
        return;
      }
      if (event.directMemberId) {
        setPendingDirectSelection({ serverId: event.serverId, memberId: event.directMemberId });
        return;
      }
      if (event.threadId) setPendingThreadSelection({ agentId: event.agentId, threadId: event.threadId });
      setPendingAgentSelection(event.agentId);
    }

    function openServerChat(serverId: string, chat: ServerAttentionChat): void {
      const target =
        chat.kind === "channel"
          ? { serverId, agentId: chat.id, threadId: null, channelId: chat.id }
          : { serverId, agentId: chat.id, threadId: null };
      void openNotifiedAgent(target).catch(reportNotificationFailed);
    }

    onSettled(() =>
      serversPort().notifications.onOpened((event) => {
        void openNotifiedAgent(event).catch(reportNotificationFailed);
      }),
    );

    async function openNotifiedWorkflow(event: WorkflowNotificationOpenedEvent): Promise<void> {
      const onServer = servers().find((server) => server.active)?.id === event.serverId;
      if (!onServer && !(await selectServer(event.serverId, false))) throw new Error("notification_switch_refused");
      windowPage.openWorkflows(null, event);
    }

    onSettled(() =>
      serversPort().notifications.onWorkflowOpened((event) => {
        void openNotifiedWorkflow(event).catch(reportNotificationFailed);
      }),
    );

    if (!chatWindow)
      watchAgentWorkflows({
        activeServer: () => servers().find((server) => server.active),
        workflowsOnScreen: () => windowPage.page() === "workflows",
        agentName: (agentId) => agentList().find((agent) => agent.id === agentId)?.name,
        open: (workflow) => void openNotifiedWorkflow(workflow).catch(reportNotificationFailed),
      });

    async function openJoinedServer(ownServerId: string): Promise<void> {
      const listed = await serversPort().servers.list();
      const joined = listed.find((server) => server.active);
      if (!joined || !isGuestChatServer(joined)) {
        await selectServer(joined?.id ?? (await activeServerId()), false);
        return;
      }
      await selectServer(ownServerId, false);
      guestChats.openInvitedChat(joined.id);
    }

    async function joinServer(input: { inviteUrl: string }): Promise<void> {
      const analytics = desktopAnalytics.scope();
      const entryPoint = pendingInviteUrl() ? "invite_deep_link" : "in_app";
      const ownServerId = servers().find((server) => server.active)?.id ?? "local";
      try {
        await serversPort().servers.join(input);
        setPendingInviteUrl("");
        await openJoinedServer(ownServerId);
        analytics.track("team_action", { action: "server_joined", result: "succeeded", entry_point: entryPoint });
      } catch (error) {
        analytics.track("team_action", {
          action: "server_joined",
          result: "failed",
          entry_point: entryPoint,
          failure_code: "join_failed",
        });
        throw error;
      }
    }

    async function createLocalServer(name: string): Promise<void> {
      const server = await serversPort().localServers.create(name);
      await selectServer(server.id, false);
    }

    async function joinRemoteDuringSetup(input: { inviteUrl: string }, provider: AgentProviderId): Promise<void> {
      await joinServer(input);
      await saveSetup(provider);
    }

    async function openServerDuringSetup(serverId: string, provider: AgentProviderId): Promise<boolean> {
      const previousServerId = servers().find((server) => server.active)?.id ?? "local";
      if (!(await selectServer(serverId, false))) return false;
      try {
        await saveSetup(provider, null, { path: "existing" });
      } catch (error) {
        await selectServer(previousServerId, false).catch(() => false);
        throw error;
      }
      return true;
    }

    return {
      selectServer,
      openServerChat,
      joinServer,
      createLocalServer,
      joinRemoteDuringSetup,
      openServerDuringSetup,
      openInstalledMarketplaceAgent,
    };
  },
});

export const ServerSelectionProvider = ServerSelection.provider;
export const useServerSelection = ServerSelection.use;
