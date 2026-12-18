import type { CentralAuthUser } from "@codebot/contracts/ipc";
import { AGENT_TASKS_CAPABILITY } from "@codebot/contracts/team-protocol/agent-tasks-v1";
import { CRM_CAPABILITY } from "@codebot/contracts/team-protocol/crm-v1";
import {
  ConversationLoadNotice,
  ServerConnectionNotice,
  ServerPanelLoadNotice,
  serverWorkspacePhase,
} from "@codebot/ui/features/servers/ServerConnectionNotice";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, onCleanup, Show } from "solid-js";
import { useAccountUsagePolling } from "./features/account/account-usage-polling";
import { AgentDockHost, useAgentDockPlacement } from "./features/agent-dock/AgentDockHost";
import { useAgentThreads } from "./features/agent-threads/agent-threads-context";
import { useAgents } from "./features/agents/agents-context";
import { WorkspaceAgentSetup } from "./features/agents/WorkspaceAgentSetup";
import { useChannels } from "./features/channels/channels-context";
import { GuestChatWorkspace } from "./features/channels/GuestChatWorkspace";
import { WorkspaceChannelConversation } from "./features/channels/WorkspaceChannelConversation";
import { ConnectorsProvider } from "./features/connectors/connectors-context";
import { useConversation } from "./features/conversation/conversation-context";
import { useDirectMessages } from "./features/conversation/direct-messages-context";
import { WorkspaceConversation } from "./features/conversation/WorkspaceConversation";
import { WorkspaceDirectConversation } from "./features/conversation/WorkspaceDirectConversation";
import { useCustomAgentUsagePolling } from "./features/custom-agents/custom-agent-usage-polling";
import { serverHasStorage } from "./features/files/storage-usage";
import { WorkspaceServerOnboarding } from "./features/onboarding/WorkspaceServerOnboarding";
import { ProjectsLeftBar } from "./features/projects/ProjectsLeftBar";
import { ProjectDialogsHost, ProjectsWorkspace } from "./features/projects/ProjectsWorkspace";
import { useProjects } from "./features/projects/projects-context";
import { useRemoteDesktop } from "./features/remote-desktop/remote-desktop-context";
import { createRoutineTimezonePrompt, desktopRoutineZoneTargets } from "./features/schedule/routine-timezone-prompt";
import { createRemoteSyncMarks } from "./features/servers/remote-sync-marks";
import { useServerActions } from "./features/servers/server-actions";
import { isGuestChatServer, serverCanAdminister } from "./features/servers/server-capabilities";
import { createServerConnectionToast } from "./features/servers/server-connection-toast";
import { useServerScope } from "./features/servers/server-scope";
import { followsServerUpdate, ServerUpdateDialogHost } from "./features/servers/server-update-flow";
import { useServers } from "./features/servers/servers-context";
import { WorkspaceServerRail } from "./features/servers/WorkspaceServerRail";
import { useSettings } from "./features/settings/settings-context";
import { WorkspaceSidebar } from "./features/sidebar/WorkspaceSidebar";
import { TasksPanel } from "./features/tasks/TasksPanel";
import { toggleCurrentTerminal } from "./features/terminal/terminal-scope";
import { createHostRestartToasts, type HostRestartView, noteServerAgents } from "./features/updates/host-restart-toast";
import { useUsage } from "./features/usage/usage-context";
import { VelmStage } from "./features/velm/VelmStage";
import { holdHiddenReload, showWorkspaceForHiddenReload } from "./features/window/hidden-reload";
import { finishRestartedStart, startsAfterRestart } from "./features/window/restarted-start";
import { WindowBackdrop } from "./features/window/WindowBackdrop";
import { WindowPageView } from "./features/window/WindowPageView";
import { WorkspacePageRail } from "./features/window/WorkspacePageRail";
import { useWindowPage } from "./features/window/window-page-context";
import { useWorkspaceShortcuts } from "./features/window/workspace-shortcuts";
import { useLayout } from "./layout";
import { useNavigation } from "./navigation";
import { usePlatform } from "./platform";
import { startupLoadingScene } from "./startup-animation-preference";
import { WorkspaceFrame } from "./WorkspaceFrame";
import { WorkspaceOverlays } from "./WorkspaceOverlays";

/**
 * The first workspace of this page is shown. A server switch rebuilds the whole workspace (`ServerScopeBoundary`);
 * after the start, its loading screen is the quiet scene, not the animated avatar pile of the start.
 */
let workspaceShownOnce = false;

export function WorkspaceShell(props: {
  account: () => CentralAuthUser;
  behindSplash?: () => boolean;
  onStartupReady?: () => void;
}) {
  const platform = usePlatform();
  const chatWindow = platform.chatWindow !== null;
  const projectShell = false;
  const { sourceText, t } = useText();
  const scope = useServerScope();
  const settings = useSettings();
  const channels = useChannels();
  const channelOpen = () => channels.state.selectedId !== null;
  const windowPage = useWindowPage();
  const usage = useUsage();
  useAccountUsagePolling();
  useCustomAgentUsagePolling();
  const layout = useLayout();
  const {
    activeServer,
    activeServerSupportsCapability,
    retryServerConnection,
    servers,
    serversLoaded,
    serversLoadFailed,
    refreshServers,
  } = useServers();
  const { remoteDesktopWorkspaceVisible } = useRemoteDesktop();
  const agentDockPlacement = useAgentDockPlacement();
  const guestChat = () => isGuestChatServer(activeServer());
  const windowAgentDock = () => agentDockPlacement() === "window" && activeServer() !== undefined && !guestChat();
  const { agentSetupOpen, serverOnboardingOpen, activeAgent, agentList, agentListSettled } = useAgents();
  const projects = chatWindow ? undefined : useProjects();
  const agentThreadsForShortcuts = useAgentThreads();
  const startChatForActiveAgent = () => {
    const agent = activeAgent();
    if (!agent) return false;
    agentThreadsForShortcuts.startNew(agent.id);
    return true;
  };
  const { globalSearchOpen, setGlobalSearchVisibility } = useNavigation();
  const { conversations, retryConversation } = useConversation();
  const activeConversation = () => conversations[activeAgent()?.id ?? ""];
  const { activeDirectMember } = useDirectMessages();
  const middlePane = createMemo(() => {
    if (chatWindow) return "agent";
    if (windowPage.page() === "tasks") return "tasks";
    if (agentSetupOpen()) return "agent-setup";
    if (channelOpen()) return "channel";
    if (activeDirectMember()) return "direct";
    return "agent";
  });
  const agentChatOpen = () => middlePane() === "agent";
  if (chatWindow) {
    createEffect(
      () => activeAgent()?.name,
      (name) => {
        if (name) document.title = name;
      },
    );
    createEffect(
      () => agentListSettled() && !agentList().some((agent) => agent.id === platform.chatWindow?.agentId),
      (gone) => {
        if (gone) window.close();
      },
    );
  }
  const tasksSupported = () => activeServerSupportsCapability(AGENT_TASKS_CAPABILITY);
  createEffect(
    () => {
      const server = activeServer();
      return middlePane() === "tasks" && !tasksSupported() && !!server?.compatibility?.hostAppVersion;
    },
    (unsupported) => {
      if (unsupported) usage.closeUsage();
    },
  );
  createEffect(
    () => {
      const server = activeServer();
      if (usage.state.serverId === null || usage.state.view !== "library") return false;
      return !!server?.compatibility?.hostAppVersion && !serverHasStorage(server);
    },
    (unsupported) => {
      if (unsupported) usage.closeUsage();
    },
  );
  createEffect(
    () => {
      const server = activeServer();
      if (usage.state.serverId === null || usage.state.view !== "crm") return false;
      if (usage.crmEnabled() === false) return true;
      return !!server?.compatibility?.hostAppVersion && !serverCanAdminister(server, CRM_CAPABILITY);
    },
    (unsupported) => {
      if (unsupported) usage.closeUsage();
    },
  );
  const blockedRemoteServer = createMemo(() => {
    const server = activeServer();
    if (server?.kind !== "remote") return null;
    return server.state === "incompatible" || (server.issue && server.issue.code !== "network_unavailable")
      ? server
      : null;
  });
  const retryBlockedServer = (serverId: string) => retryServerConnection(serverId);
  const activePeopleEnabled = createMemo(
    () => platform.peopleEnabled && activeServerSupportsCapability("direct-messages"),
  );

  const remote = () => activeServer()?.kind === "remote";
  createRemoteSyncMarks({
    "workspace-shell": () => remote() && serversLoaded(),
    "workspace-ready": () => remote() && scope.loaded(),
    "conversation-ready": () => remote() && activeConversation()?.loaded === true,
  });
  const hostUnavailable = () => remote() && activeServer()?.issue?.reference === "signal/host_unavailable";
  const serverActions = chatWindow ? undefined : useServerActions();
  const localServerId = () => servers().find((server) => server.kind === "local")?.id;
  const backToThisComputer = () => {
    const id = localServerId();
    if (id && remote()) serverActions?.select(id);
  };
  const connectionTitle = () => {
    const name = activeServer()?.name ?? "";
    if (scope.connection.unreachable) return t("server.connection.cannotOpen", { name });
    if (scope.connection.failed && scope.connection.failureTitle) return scope.connection.failureTitle;
    if (hostUnavailable()) return t("server.connection.offlineTitle", { name });
    return null;
  };
  const connectionFailure = () => {
    if (activeServer()?.hostRestart?.state === "restarting") return null;
    const issue = activeServer()?.issue;
    if (issue && hostUnavailable())
      return {
        message: t("server.connection.computerOffline", { name: activeServer()?.name ?? "" }),
        reference: issue.reference ?? null,
      };
    if (issue) return { message: sourceText(issue.message), reference: issue.reference ?? null };
    return scope.connection.failed ? scope.connection.failure : null;
  };
  const checkRemoteConnection = () => {
    const server = activeServer();
    if (server?.kind === "remote" && server.state === "online") void retryServerConnection(server.id);
  };
  const retryConversationLoad = () => {
    checkRemoteConnection();
    retryConversation();
  };
  const retry = () => {
    const server = activeServer();
    if (!serversLoaded()) {
      void refreshServers();
      return;
    }
    if (!server) return;
    if (server.state === "online") {
      checkRemoteConnection();
      scope.retry();
    } else void retryServerConnection(server.id);
  };
  if (!chatWindow)
    createServerConnectionToast(() => {
      const server = activeServer();
      return server?.kind === "remote" && !isGuestChatServer(server)
        ? {
            id: server.id,
            name: server.name,
            ready: scope.loaded(),
            quiet: Boolean(server.hostRestart?.state === "restarting" || blockedRemoteServer()),
          }
        : null;
    });

  const connectionShown = () =>
    (!serversLoaded() || !scope.connection.synced || (remote() && !scope.loaded())) && !blockedRemoteServer();
  const connectionPhase = () =>
    serverWorkspacePhase({
      updating: activeServer()?.hostRestart?.state === "restarting",
      blocked: serversLoadFailed() || scope.connection.unreachable,
      waiting: scope.connection.failed,
      loading: activeServer()?.state === "online",
      hasContent: scope.connection.synced,
    });
  const fullWindowLoading = () =>
    !guestChat() &&
    connectionShown() &&
    !scope.connection.synced &&
    (connectionPhase() === "loading" || connectionPhase() === "connecting") &&
    (!serversLoaded() ||
      activeServer()?.state === "online" ||
      activeServer()?.state === "connecting" ||
      (activeServer()?.state === "offline" && !activeServer()?.issue));
  const [loadingCover, setLoadingCover] = createSignal(false);
  const [coverOpen, setCoverOpen] = createSignal(false);
  const chatHeld = () => !!props.behindSplash?.() || (loadingCover() && !coverOpen());
  createEffect(
    () =>
      !platform.landingPreview &&
      !startsAfterRestart() &&
      fullWindowLoading() &&
      !loadingCover() &&
      !props.behindSplash?.(),
    (show) => {
      if (!show) return;
      setCoverOpen(false);
      setLoadingCover(true);
    },
  );
  createEffect(fullWindowLoading, (loading) => {
    if (loading) return;
    finishRestartedStart();
    if (serversLoaded() && scope.connection.synced) workspaceShownOnce = true;
  });
  if (!chatWindow) {
    onCleanup(showWorkspaceForHiddenReload());
    onCleanup(holdHiddenReload("workspace", () => connectionShown() || loadingCover()));
  }
  createEffect(
    () => (fullWindowLoading() ? undefined : props.onStartupReady),
    (onStartupReady) => {
      onStartupReady?.();
    },
  );
  const connectionNotice = (cover = false, screen = true) => (
    <ServerConnectionNotice
      screen={screen}
      loadingScene={workspaceShownOnce ? "quiet" : startupLoadingScene()}
      name={activeServer()?.name ?? ""}
      title={connectionTitle()}
      failureCard={!cover}
      onLeave={remote() && localServerId() && serverActions ? backToThisComputer : undefined}
      initial={cover || !scope.connection.synced}
      ready={cover ? !fullWindowLoading() : undefined}
      onExited={cover ? () => setLoadingCover(false) : undefined}
      onMountViews={cover ? () => setCoverOpen(true) : undefined}
      detail={connectionFailure()?.message ?? null}
      reference={connectionFailure()?.reference ?? null}
      updateVersion={activeServer()?.hostRestart?.version ?? null}
      phase={connectionPhase()}
      fullWindow={fullWindowLoading()}
      remainingSeconds={
        scope.connection.recovery.phase === "waiting" || scope.connection.recovery.phase === "cooldown"
          ? scope.connection.recovery.remainingSeconds
          : 0
      }
      busy={
        activeServer()?.state === "connecting" ||
        (activeServer()?.state === "online" && scope.connection.recovery.phase === "connecting")
      }
      onRetry={retry}
    />
  );

  createEffect(
    () => {
      const server = activeServer();
      return server?.kind === "remote" && !isGuestChatServer(server) && agentListSettled()
        ? { id: server.id, empty: agentList().length === 0 }
        : null;
    },
    (seen) => {
      if (seen) noteServerAgents(seen.id, seen.empty);
    },
  );

  const remoteHosts = (): HostRestartView[] =>
    servers().flatMap((server) =>
      server.kind === "remote" && !isGuestChatServer(server)
        ? [
            {
              id: server.id,
              name: server.name,
              online: server.id === activeServer()?.id ? scope.loaded() : server.state === "online",
              restart: server.hostRestart?.state ?? null,
              version: server.hostRestart?.version ?? null,
              ...(server.id === activeServer()?.id
                ? { firstRun: !agentListSettled() || agentList().length === 0 }
                : {}),
            },
          ]
        : [],
    );
  if (!chatWindow) {
    useWorkspaceShortcuts({
      newAgent: () => {
        if (!activeServer() || platform.landingPreview || guestChat()) return false;
        return startChatForActiveAgent();
      },
      toggleSidebar: () => {
        if (layout.sidebarClosed()) layout.expandSidebar();
        else layout.setSidebarClosed(true);
        return true;
      },
      newChat: () => {
        if (!activeServer() || platform.landingPreview || guestChat()) return false;
        return startChatForActiveAgent();
      },
      switchProject: () => {
        const list = projects?.visibleProjects() ?? [];
        if (!projects || list.length < 2) return false;
        const index = list.findIndex((entry) => entry.id === projects.state.activeProjectId);
        const next = list[(index + 1) % list.length];
        if (!next) return false;
        projects.setActiveProject(next.id);
        return true;
      },
      splitPanel: () => {
        const dock = projects?.dock();
        if (!dock || dock.panelCount() === 0) return false;
        dock.split("right");
        return true;
      },
      closePanel: () => {
        const dock = projects?.dock();
        if (!dock || dock.panelCount() === 0) return false;
        dock.closeActive();
        return true;
      },
      toggleTerminal: toggleCurrentTerminal,
      openCommandMenu: () => {
        if (!activeServer() || platform.landingPreview || guestChat()) return false;
        setGlobalSearchVisibility(!globalSearchOpen());
        return true;
      },
      showShortcuts: () => {
        settings.openAppSettings(undefined, "keyboard");
        return true;
      },
    });
    createHostRestartToasts(() => remoteHosts().filter((host) => !followsServerUpdate(host.id)));
    createRoutineTimezonePrompt(() => desktopRoutineZoneTargets(servers()));
  }

  return (
    <ConnectorsProvider>
      <WindowBackdrop />
      <div class="app-window">
        <WorkspacePageRail
          hidden={chatWindow || remoteDesktopWorkspaceVisible() || guestChat()}
          projects={projectShell}
        />
        <WorkspaceFrame
          class={
            chatWindow
              ? "app-frame-chat-window"
              : projectShell
                ? "app-frame-projects"
                : windowAgentDock()
                  ? "app-frame-agent-dock"
                  : undefined
          }
          compact={layout.leftPanelCompact()}
          guestChat={guestChat()}
          initialLoading={!guestChat() && (!serversLoaded() || !scope.connection.synced)}
          connection={
            guestChat() ? undefined : (
              <>
                <Show when={connectionShown() && !fullWindowLoading()}>{connectionNotice()}</Show>
                <Show when={!projectShell && scope.loaded() && agentChatOpen() && !serverOnboardingOpen()}>
                  <ConversationLoadNotice
                    name={activeAgent()?.name ?? ""}
                    loading={!activeConversation()?.loaded && activeConversation()?.loading === true}
                    error={activeConversation()?.loadError ?? null}
                    onRetry={retryConversationLoad}
                  />
                </Show>
                <Show when={scope.loaded() && scope.connection.panelsFailed}>
                  <ServerPanelLoadNotice
                    busy={scope.connection.panelsLoading}
                    onRetry={() => {
                      checkRemoteConnection();
                      void scope.retryPanels();
                    }}
                  />
                </Show>
              </>
            )
          }
          hidden={remoteDesktopWorkspaceVisible()}
          blockedServer={guestChat() ? null : blockedRemoteServer()}
          onRetryServer={retryBlockedServer}
          windowPage={windowPage.page()}
          left={
            <Show when={!chatWindow}>
              <WorkspaceServerRail guestChat={guestChat()} />
              <Show when={!guestChat()}>
                <Show when={projectShell} fallback={<WorkspaceSidebar peopleEnabled={activePeopleEnabled()} />}>
                  <ProjectsLeftBar />
                </Show>
              </Show>
            </Show>
          }
          page={<WindowPageView />}
          after={
            <>
              <VelmStage />
              <WorkspaceOverlays account={props.account} />
              <Show when={!chatWindow}>
                <ServerUpdateDialogHost hosts={remoteHosts()} />
                <Show when={!guestChat()}>
                  <ProjectDialogsHost />
                  <AgentDockHost />
                </Show>
              </Show>
            </>
          }
        >
          <Show
            when={guestChat()}
            fallback={
              <>
                <Show when={projectShell && !serverOnboardingOpen() && middlePane() !== "tasks"}>
                  <ProjectsWorkspace />
                </Show>
                <Show when={middlePane() === "tasks" && tasksSupported() ? usage.state.serverId : null}>
                  {(serverId) => (
                    <TasksPanel
                      serverId={serverId()}
                      hostName={
                        servers().find((server) => server.id === serverId())?.name ?? t("app.page.serverFallback")
                      }
                      onBack={usage.closeUsage}
                    />
                  )}
                </Show>
                <Show when={serverOnboardingOpen() && (projectShell || middlePane() !== "tasks")}>
                  <WorkspaceServerOnboarding />
                </Show>
                <Show when={!projectShell && middlePane() === "agent-setup" && !serverOnboardingOpen()}>
                  <WorkspaceAgentSetup />
                </Show>
                <Show
                  when={!projectShell && activePeopleEnabled() && middlePane() === "direct" && activeDirectMember()?.id}
                  keyed
                >
                  <Show when={activeDirectMember()}>
                    {(member) => <WorkspaceDirectConversation member={member()} />}
                  </Show>
                </Show>
                <Show when={!projectShell && agentChatOpen() && !chatHeld()}>
                  <WorkspaceConversation account={props.account} />
                </Show>
                <Show when={!projectShell && middlePane() === "channel"}>
                  <WorkspaceChannelConversation account={props.account} />
                </Show>
              </>
            }
          >
            <GuestChatWorkspace account={props.account} />
          </Show>
        </WorkspaceFrame>
        <Show when={loadingCover()}>{connectionNotice(true)}</Show>
        <Show when={fullWindowLoading() && !loadingCover() && props.behindSplash?.()}>
          {connectionNotice(true, false)}
        </Show>
      </div>
    </ConnectorsProvider>
  );
}
