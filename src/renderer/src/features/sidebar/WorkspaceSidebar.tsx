import {
  type ChatWindowTarget,
  PROJECT_LIMITS,
  type SidebarLayoutAction,
  type SidebarLayoutSnapshot,
} from "@codebot/contracts/ipc";
import { AGENT_NOTIFICATION_LEVELS_CAPABILITY } from "@codebot/contracts/team-protocol/agent-notification-levels-v1";
import { CONVERSATION_UNREAD_FROM_CAPABILITY } from "@codebot/contracts/team-protocol/conversation-unread-from-v1";
import { AGENT_HIDDEN_CAPABILITY } from "@codebot/contracts/team-protocol/current";
import { PROJECT_SHARING_CAPABILITY } from "@codebot/contracts/team-protocol/project-sharing-v1";
import { PROJECT_AGENT_PLACEMENT_CAPABILITY } from "@codebot/contracts/team-protocol/projects-v1";
import { SIDEBAR_ARCHIVE_CAPABILITY } from "@codebot/contracts/team-protocol/sidebar-archive-v1";
import { SIDEBAR_PLACEMENTS_CAPABILITY } from "@codebot/contracts/team-protocol/sidebar-placements-v1";
import { BriefcaseBusiness, LogOut, MessageCirclePlus, Settings, Trash2 } from "@codebot/ui";
import { MAIN_THREAD_ID } from "@codebot/ui/features/conversation/threads/thread-types";
import { Sidebar } from "@codebot/ui/features/sidebar/Sidebar";
import { sidebarChannelWaits } from "@codebot/ui/features/sidebar/sidebar-agent-states";
import { teamMemberName } from "@codebot/ui/features/team/TeamPersonAvatar";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, onSettled } from "solid-js";
import { actionToast } from "../../action-toast";
import { appPort } from "../../app-port";
import { changeAgentRowSize, useAgentRowSize } from "../../appearance-choice";
import { type ChatHistoryEntry, chatHistoryKeys } from "../../chat-history";
import { useLayout } from "../../layout";
import { DirectConversation } from "../../lazy-views";
import { useNavigation } from "../../navigation";
import { usePlatform } from "../../platform";
import { useTurns } from "../../turns";
import { useAdvancedFeatures } from "../advanced/advanced-features-context";
import { useAgentTasks } from "../agent-tasks/agent-tasks-context";
import { useAgentThreads } from "../agent-threads/agent-threads-context";
import type { ThreadWaits } from "../agent-threads/conversation-threads";
import { sidebarAgentThreads } from "../agent-threads/sidebar-agent-threads";
import { AgentBackgroundActivity } from "../agents/AgentBackgroundActivity";
import { useAgentActions } from "../agents/agent-actions";
import { createAgentActivity } from "../agents/agent-activity";
import { useAgents } from "../agents/agents-context";
import { useChannels } from "../channels/channels-context";
import { useConversation } from "../conversation/conversation-context";
import { useDirectMessages } from "../conversation/direct-messages-context";
import { mainChatClosed } from "../conversation/project-scope";
import { useProjects } from "../projects/projects-context";
import { useServerActions } from "../servers/server-actions";
import { serverRoleCanAdminister } from "../servers/server-capabilities";
import { useServerScope } from "../servers/server-scope";
import { useServerSettings } from "../servers/server-settings";
import { serverUpdateBadge, showServerUpdate } from "../servers/server-update-flow";
import { useServers } from "../servers/servers-context";
import { useSettings } from "../settings/settings-context";
import { usePresence } from "../team/team-context";
import { SidebarUpdateIsland } from "../updates/SidebarUpdateIsland";
import { useWindowPage } from "../window/window-page-context";
import { onArchiveChanged } from "./archive-events";
import { type ArchiveServer, archiveAfterRemoteChange, loadArchive } from "./archive-sync";
import { archivedAgentIds, replaceArchivedAgents, setAgentArchived } from "./archived-agents";
import { archivedChannelIds, replaceArchivedChannels, setChannelArchived } from "./archived-channels";
import { DevWorktreeLabel } from "./DevWorktreeLabel";
import { onPlacementsChanged } from "./placement-events";
import {
  folderPlacementKey,
  mergeProjectFolders,
  type ProjectFolderPlacement,
  type ProjectFolderPlacements,
  planFolderNest,
  projectFolderPlacementsSchema,
} from "./project-folder-placement";
import { loadPlacements, type PlacementServer } from "./project-placement-sync";
import { createSidebarAlertCards, SidebarAlertCards } from "./SidebarAlertCards";
import { useSidebar } from "./sidebar-context";
import { sidebarPort } from "./sidebar-port";

export function WorkspaceSidebar(props: { peopleEnabled: boolean }) {
  const { t } = useText();
  const layout = useLayout();
  const agentRowSize = useAgentRowSize();
  const platform = usePlatform();
  const channels = useChannels();
  const advanced = useAdvancedFeatures();
  const windowPage = useWindowPage();
  const serverScope = useServerScope();
  const { activeServer, activeServerId, activeServerSupportsCapability } = useServers();
  const [chatWindows, setChatWindows] = createSignal<ChatWindowTarget[]>([]);
  onSettled(() => {
    const unsubscribe = appPort().onChatWindows(setChatWindows);
    void appPort()
      .getChatWindows()
      .then(setChatWindows)
      .catch(() => undefined);
    return unsubscribe;
  });
  const windowAgentIds = createMemo(
    () => new Set(chatWindows().flatMap((target) => (target.serverId === activeServerId() ? [target.agentId] : []))),
  );
  const { openServerSettings, serverSettingsOpen } = useServerSettings();
  const serverActions = useServerActions();
  const { setSkillsMarketplaceOpen } = useSettings();
  const {
    agentList,
    agentListConnecting,
    agentListSettled,
    activeAgent,
    agentSetupDraft,
    duplicatingAgentIds,
    openAgentSetup,
    userHiddenAgents,
    userPausedAgentIds,
    userHiddenAgentsWork,
    mutedAgentIds,
  } = useAgents();
  const {
    editAgent,
    duplicateAgent,
    duplicateSection,
    duplicatingSectionIds,
    deleteAgent,
    setAgentHiddenByUser,
    setAgentMuted,
  } = useAgentActions();
  const muteSupported = () => activeServerSupportsCapability(AGENT_NOTIFICATION_LEVELS_CAPABILITY);
  const hideAllowed = () =>
    activeServerSupportsCapability(AGENT_HIDDEN_CAPABILITY) && serverRoleCanAdminister(activeServer());
  const { pendingPrompts, approvals } = useTurns();
  const { agentUnreadReplies, markAgentChatRead, markAgentChatUnread, markAllAgentMessagesRead } = useConversation();
  const { directPeople, teamPresence } = usePresence();
  const { activeDirectMember, activeDirectMemberId, directThreads } = useDirectMessages();
  const { selectAgent, selectDirectMember, setGlobalSearchVisibility, chatHistory } = useNavigation();
  const agentTasks = useAgentTasks();
  const agentThreads = useAgentThreads();
  const unreadAgentIds = createMemo(
    () => new Set(agentList().flatMap((agent) => ((agentUnreadReplies()[agent.id] ?? 0) > 0 ? [agent.id] : []))),
  );
  const newAgentThread = () =>
    agentTasks.available() && !platform.chatWindow
      ? (agentId: string) => {
          if (selectAgent(agentId)) agentThreads.startNew(agentId);
        }
      : undefined;
  const backTarget = (): { name: string } | null => {
    const pageBack = chatHistory.pageBack();
    if (pageBack) return { name: pageBack.name };
    return chatName(chatHistory.chatUnderPage() ?? chatHistory.previous());
  };
  const chatName = (entry: ChatHistoryEntry | undefined): { name: string } | null => {
    if (!entry) return null;
    if (entry.kind === "agent") return { name: agentList().find((agent) => agent.id === entry.id)?.name ?? "" };
    if (entry.kind === "channel") {
      return { name: channels.state.channels.find((channel) => channel.id === entry.id)?.name ?? "" };
    }
    const member = directPeople().find((person) => person.id === entry.id);
    return { name: member ? teamMemberName(member) : "" };
  };
  const {
    sidebarLayout,
    collapsedSidebarSectionIds,
    mutateSidebarLayout,
    toggleSidebarSection,
    sidebarTabIds,
    setSidebarTabIds,
    pinnedSidebarItems,
    sidebarPeopleOrder,
    pinSidebarItem,
    unpinSidebarItem,
    reorderPinnedSidebarItems,
    reorderSidebarPeople,
  } = useSidebar();
  const projects = useProjects();
  const projectSectionId = (projectId: string) => `project:${projectId}`;
  const projectIdOfSection = (sectionId: string) =>
    sectionId.startsWith("project:") ? sectionId.slice("project:".length) : null;
  const projectSectionIds = createMemo(
    () => new Set(projects.visibleProjects().map((project) => projectSectionId(project.id))),
  );
  const placementKey = () => `codebot:project-folder-placement:${activeServerId()}`;
  const readPlacements = (): ProjectFolderPlacements => {
    try {
      const parsed = projectFolderPlacementsSchema.safeParse(
        JSON.parse(window.localStorage.getItem(placementKey()) ?? "{}"),
      );
      return parsed.success ? parsed.data : {};
    } catch {
      return {};
    }
  };
  const archivedIds = () => archivedAgentIds(activeServerId());
  /** The server keeps the archive per person (the phone shows it too). This computer keeps a copy as a fallback. */
  const archiveOnServer = () => activeServerSupportsCapability(SIDEBAR_ARCHIVE_CAPABILITY);
  const archiveServer = (serverId: string): ArchiveServer => ({
    read: () => sidebarPort().agent.getSidebarArchive(serverId),
    write: (input) => sidebarPort().agent.setSidebarArchive(input, serverId),
  });
  const saveArchiveChange = (kind: "agent" | "channel", id: string, archived: boolean) => {
    if (!archiveOnServer()) return;
    void archiveServer(activeServerId())
      .write({ changes: [{ kind, id, archived }] })
      .catch(() => undefined);
  };
  const setArchived = (agentId: string, archived: boolean) => {
    setAgentArchived(activeServerId(), agentId, archived);
    saveArchiveChange("agent", agentId, archived);
  };
  const migratedKey = (serverId: string) => `codebot:archive-on-server:${serverId}`;
  const archiveMigrated = (serverId: string) => {
    try {
      return window.localStorage.getItem(migratedKey(serverId)) === "1";
    } catch {
      return false;
    }
  };
  // A remote server shows its capabilities late: run again when the archive becomes available.
  createEffect(
    () => (archiveOnServer() ? activeServerId() : null),
    (serverId) => {
      if (serverId === null) return;
      const migrated = archiveMigrated(serverId);
      void loadArchive(
        archiveServer(serverId),
        { agents: archivedAgentIds(serverId), channels: archivedChannelIds(serverId) },
        migrated,
      )
        .then((saved) => {
          replaceArchivedAgents(serverId, saved.agents);
          replaceArchivedChannels(serverId, saved.channels);
          try {
            window.localStorage.setItem(migratedKey(serverId), "1");
          } catch {}
        })
        .catch(() => undefined);
    },
  );
  // Another device of this person archived or restored a chat: show it here at once.
  onSettled(() =>
    onArchiveChanged((serverId, saved) => {
      const target = serverId ?? activeServerId();
      if (!archiveOnServer() || target !== activeServerId()) return;
      const next = archiveAfterRemoteChange(
        saved,
        { agents: archivedAgentIds(target), channels: archivedChannelIds(target) },
        archiveMigrated(target),
      );
      replaceArchivedAgents(target, next.agents);
      replaceArchivedChannels(target, next.channels);
    }),
  );
  const archivedAgents = createMemo(() => agentList().filter((agent) => archivedIds().has(agent.id)));
  const writeLocalPlacements = (next: ProjectFolderPlacements) => {
    try {
      window.localStorage.setItem(placementKey(), JSON.stringify(next));
    } catch {}
  };
  /** The server keeps the places per person. This computer keeps a copy for a server that cannot (and as a fallback). */
  const placementsOnServer = () => activeServerSupportsCapability(SIDEBAR_PLACEMENTS_CAPABILITY);
  const placementServer = (serverId: string): PlacementServer => ({
    read: () => sidebarPort().agent.getSidebarPlacements(serverId),
    write: (next) => sidebarPort().agent.setSidebarPlacements({ placements: next }, serverId),
  });
  const [placements, setPlacements] = createSignal<ProjectFolderPlacements>(readPlacements());
  createEffect(activeServerId, (serverId) => {
    const local = readPlacements();
    setPlacements(local);
    if (!placementsOnServer()) return;
    void loadPlacements(placementServer(serverId), local)
      .then((saved) => {
        if (serverId !== activeServerId()) return;
        setPlacements(saved);
        writeLocalPlacements(saved);
      })
      .catch(() => undefined);
  });
  // Another device of this person saved the places: show them here at once.
  onSettled(() =>
    onPlacementsChanged((serverId, saved) => {
      if (!placementsOnServer() || (serverId !== undefined && serverId !== activeServerId())) return;
      setPlacements(saved.placements);
      writeLocalPlacements(saved.placements);
    }),
  );
  /** Saves the changed places (projects by project id, server folders in a project by `folder:<id>`). */
  const placeFolders = (changed: ReadonlyMap<string, ProjectFolderPlacement>, removedSectionIds: readonly string[]) => {
    if (changed.size === 0 && removedSectionIds.length === 0) return;
    const next = { ...placements() };
    for (const sectionId of removedSectionIds) delete next[folderPlacementKey(sectionId)];
    for (const [sectionId, placement] of changed) {
      next[projectIdOfSection(sectionId) ?? folderPlacementKey(sectionId)] = placement;
    }
    setPlacements(next);
    writeLocalPlacements(next);
    if (placementsOnServer()) {
      const serverId = activeServerId();
      void placementServer(serverId)
        .write(next)
        .catch(() => actionToast.warning(t("project.placement.notSaved")));
    }
  };
  const mergedLayout = createMemo((): SidebarLayoutSnapshot => {
    const base = sidebarLayout();
    const list = projects.visibleProjects();
    if (list.length === 0) return base;
    const known = new Set(agentList().map((agent) => agent.id));
    const assignments = { ...base.agentAssignments };
    for (const project of list) {
      for (const agentId of project.agentIds) {
        if (known.has(agentId)) assignments[agentId] = projectSectionId(project.id);
      }
    }
    const folders = list.map((project) => ({
      projectId: project.id,
      sectionId: projectSectionId(project.id),
      name: project.name,
    }));
    return { ...base, ...mergeProjectFolders(base, folders, placements()), agentAssignments: assignments };
  });
  const sharingOfSection = (sectionId: string) => {
    const projectId = projectIdOfSection(sectionId);
    return projectId && activeServerSupportsCapability(PROJECT_SHARING_CAPABILITY)
      ? (projects.project(projectId)?.sharing ?? null)
      : null;
  };
  const sectionMark = (sectionId: string): string | null => {
    const sharing = sharingOfSection(sectionId);
    if (!sharing) return null;
    if (sharing.myLevel === "owner") return sharing.shared ? t("project.sharing.mark.sharedByYou") : null;
    if (sharing.chats === "picked") return t("project.sharing.mark.picked");
    if (sharing.myLevel === "view") return t("project.sharing.mark.level.view");
    return sharing.ownerName
      ? t("project.sharing.mark.shared", { name: sharing.ownerName })
      : t("project.sharing.mark.sharedHost");
  };
  const projectAgentAddSupported = () =>
    serverRoleCanAdminister(activeServer()) &&
    (activeServer()?.kind === "local" || activeServerSupportsCapability(PROJECT_AGENT_PLACEMENT_CAPABILITY));
  const projectDrop = (action: SidebarLayoutAction): { projectId: string; agentId: string } | null => {
    if ((action.type !== "assign" && action.type !== "move-agent") || !action.sectionId) return null;
    const projectId = projectSectionIds().has(action.sectionId) ? projectIdOfSection(action.sectionId) : null;
    return projectId ? { projectId, agentId: action.agentId } : null;
  };
  const mutateLayout = (action: SidebarLayoutAction): Promise<void> => {
    const ids = projectSectionIds();
    const drop = projectDrop(action);
    if (drop) {
      const target = projects.visibleProjects().find((project) => project.id === drop.projectId);
      const known = agentList().some((agent) => agent.id === drop.agentId);
      if (target?.agentIds.includes(drop.agentId)) return Promise.resolve();
      if (!target || !known) {
        actionToast.warning(t("project.drop.gone"));
        return Promise.resolve();
      }
      if (!projectAgentAddSupported() || (target.sharing && target.sharing.myLevel !== "owner")) {
        actionToast.warning(t("project.drop.notAllowed", { project: target.name }));
        return Promise.resolve();
      }
      return projects.addAgent(drop.projectId, drop.agentId);
    }
    if (action.type === "rename" && ids.has(action.sectionId)) {
      const projectId = projectIdOfSection(action.sectionId);
      const name = action.name.trim().slice(0, PROJECT_LIMITS.name);
      if (!projectId || !name) return Promise.resolve();
      return projects.updateProject({ projectId, name }).then(() => undefined);
    }
    if (action.type === "nest") {
      if (ids.size === 0) return mutateSidebarLayout(action);
      const plan = planFolderNest(mergedLayout(), ids, action);
      if (!plan.server) {
        placeFolders(plan.placements, plan.removed);
        return Promise.resolve();
      }
      if (plan.removed.length === 0) {
        // The folder goes in a project: its place in the project is kept on this computer before the server moves it.
        placeFolders(plan.placements, plan.removed);
        return mutateSidebarLayout({ type: "nest", ...plan.server });
      }
      return mutateSidebarLayout({ type: "nest", ...plan.server }).then(() =>
        placeFolders(plan.placements, plan.removed),
      );
    }
    if (actionTouchesProject(action)) {
      warnProjectAgentMove(action);
      return Promise.resolve();
    }
    return mutateSidebarLayout(action);
  };
  /** An agent of a project stays in its project when it is dragged out: say so, and offer the project settings. */
  const warnProjectAgentMove = (action: SidebarLayoutAction) => {
    if (action.type !== "assign" && action.type !== "move-agent") return;
    const project = projects.visibleProjects().find((entry) => entry.agentIds.includes(action.agentId));
    if (!project) return;
    const agent = agentList().find((entry) => entry.id === action.agentId);
    actionToast.warning(t("project.drop.agentStays", { agent: agent?.name ?? "", project: project.name }), {
      action: { label: t("project.settings.title"), onClick: () => projects.setSettingsProjectId(project.id) },
    });
  };
  const actionTouchesProject = (action: SidebarLayoutAction) => {
    const ids = projectSectionIds();
    if ("sectionId" in action && action.sectionId && ids.has(action.sectionId)) return true;
    if ("parentId" in action && action.parentId && ids.has(action.parentId)) return true;
    if ("beforeSectionId" in action && action.beforeSectionId && ids.has(action.beforeSectionId)) return true;
    const agentId = "agentId" in action ? action.agentId : undefined;
    if (agentId) {
      if (projects.visibleProjects().some((project) => project.agentIds.includes(agentId))) return true;
    }
    return false;
  };
  const newProjectChat = (projectId: string) => {
    const agentId = projects.visibleProjects().find((project) => project.id === projectId)?.agentIds[0];
    if (!agentId) {
      projects.setSettingsProjectId(projectId);
      return;
    }
    const start = newAgentThread();
    if (start) start(agentId);
    else selectAgent(agentId);
  };
  const sectionMenu = (sectionId: string) => {
    const projectId = projectIdOfSection(sectionId);
    const create = {
      id: "new-project",
      label: t("project.new"),
      icon: BriefcaseBusiness,
      onSelect: () => projects.setCreateOpen(true),
    };
    if (!projectId) return [create];
    const sharing = sharingOfSection(sectionId);
    if (sharing && sharing.myLevel !== "owner") {
      const own: { id: string; label: string; icon: typeof Settings; onSelect: () => void }[] = [];
      if (sharing.myLevel !== "view") {
        own.push({
          id: "new-chat",
          label: t("project.chat.new"),
          icon: MessageCirclePlus,
          onSelect: () => newProjectChat(projectId),
        });
      }
      if (sharing.myLevel === "manage") {
        own.push({
          id: "settings",
          label: t("project.settings.title"),
          icon: Settings,
          onSelect: () => projects.setSettingsProjectId(projectId),
        });
      }
      if (sharing.canLeave !== false) {
        own.push({
          id: "leave-project",
          label: t("project.sharing.leave.action"),
          icon: LogOut,
          onSelect: () => projects.setLeaveProjectId(projectId),
        });
      }
      return own;
    }
    return [
      {
        id: "new-chat",
        label: t("project.chat.new"),
        icon: MessageCirclePlus,
        onSelect: () => newProjectChat(projectId),
      },
      {
        id: "settings",
        label: t("project.settings.title"),
        icon: Settings,
        onSelect: () => projects.setSettingsProjectId(projectId),
      },
      create,
      {
        id: "delete-project",
        label: t("project.menu.delete"),
        icon: Trash2,
        danger: true,
        onSelect: () => projects.setDeleteProjectId(projectId),
      },
    ];
  };
  const alertCards = createSidebarAlertCards(activeServer);
  createEffect(serverSettingsOpen, (open, wasOpen) => {
    if (!open && wasOpen) alertCards.refresh();
  });

  const channelsListed = () => channels.supported();
  const sidebarChannels = () =>
    !advanced.enabled("channels")
      ? []
      : !channels.state.listed &&
          (!serverScope.loaded() || channels.supported()) &&
          serverScope.frameChannels().length > 0
        ? serverScope.frameChannels()
        : channelsListed()
          ? channels.state.channels
          : [];
  const archivedChannelIdSet = () => archivedChannelIds(activeServerId());
  const setChannelArchivedHere = (channelId: string, archived: boolean) => {
    setChannelArchived(activeServerId(), channelId, archived);
    saveArchiveChange("channel", channelId, archived);
  };
  const visibleChannels = createMemo(() =>
    sidebarChannels().filter((channel) => !channel.archived && !archivedChannelIdSet().has(channel.id)),
  );
  const archivedChannels = createMemo(() =>
    sidebarChannels().filter((channel) => !channel.archived && archivedChannelIdSet().has(channel.id)),
  );

  const { agentStates: sidebarAgentStates, agentMoods, agentSubagents, agentProcesses } = createAgentActivity();

  const waits = createMemo((): ThreadWaits => {
    const prompts = Object.values(pendingPrompts());
    return {
      prompts: prompts.flatMap((event) => (event?.type === "prompt" ? [event] : [])),
      takeovers: prompts.flatMap((event) => (event?.type === "browser-takeover-requested" ? [event.request] : [])),
      approvals: approvals(),
    };
  });
  const channelWaits = createMemo(() => sidebarChannelWaits({ channels: visibleChannels(), ...waits() }));
  const activeAgentId = () => (activeDirectMember() || channels.state.selectedId ? "" : (activeAgent()?.id ?? ""));
  const agentChatShown = (agentId: string) => agentId === activeAgentId() && !windowPage.conversationCovered();
  const [archivedPeek, setArchivedPeek] = createSignal<{ agentId: string; shown: boolean } | null>(null);
  createEffect(activeAgentId, (agentId) => {
    const peek = archivedPeek();
    if (!peek) return;
    if (agentId === peek.agentId) {
      if (!peek.shown) setArchivedPeek({ agentId, shown: true });
    } else if (peek.shown) setArchivedPeek(null);
  });
  createEffect(activeServerId, () => {
    setArchivedPeek(null);
  });
  const archivedPeekAgentId = () => {
    const agentId = archivedPeek()?.agentId;
    return agentId && agentId === activeAgentId() && archivedIds().has(agentId) ? agentId : undefined;
  };
  const listedAgents = createMemo(() =>
    agentList()
      .filter((agent) => !archivedIds().has(agent.id) || agent.id === archivedPeekAgentId())
      .map((agent) => (mainChatClosed(agent.id) ? { ...agent, preview: t("project.sharing.closedMain.row") } : agent)),
  );
  const expandSectionOf = (agentId: string) => {
    const layout = mergedLayout();
    const sections = new Map(layout.sections.map((section) => [section.id, section]));
    const collapsed = new Set(collapsedSidebarSectionIds());
    let section = sections.get(layout.agentAssignments[agentId] ?? "");
    const seen = new Set<string>();
    while (section && !seen.has(section.id)) {
      seen.add(section.id);
      if (collapsed.has(section.id)) toggleSidebarSection(section.id);
      section = section.parentId ? sections.get(section.parentId) : undefined;
    }
  };
  const openArchivedAgent = (agentId: string) => {
    setArchivedPeek({ agentId, shown: agentId === activeAgentId() });
    expandSectionOf(agentId);
    if (!selectAgent(agentId, agentChatShown(agentId) ? MAIN_THREAD_ID : undefined)) setArchivedPeek(null);
  };
  const sideThreads = createMemo(() =>
    platform.chatWindow
      ? undefined
      : sidebarAgentThreads({
          tasks: agentTasks,
          tabs: agentThreads,
          activeAgentId,
          waits,
          openThread: (agentId, threadId) => void selectAgent(agentId, threadId),
          onNew: newAgentThread(),
        }),
  );

  return (
    <>
      <Sidebar
        channels={visibleChannels()}
        deletedChannels={sidebarChannels().filter((channel) => channel.archived)}
        archivedChannels={archivedChannels()}
        onArchiveChannel={(channelId) => setChannelArchivedHere(channelId, true)}
        onUnarchiveChannel={(channelId) => setChannelArchivedHere(channelId, false)}
        activeChannelId={channels.state.selectedId}
        onSelectChannel={(id) => void channels.open(id)}
        onEditChannel={(id) => void channels.editChannel(id)}
        onDeleteChannel={channels.deletionSupported() ? channels.remove : undefined}
        onRestoreChannel={channels.deletionSupported() ? channels.restore : undefined}
        showingArchivedChannels={channelsListed() && channels.state.archived}
        onToggleArchivedChannels={channelsListed() ? channels.toggleArchived : undefined}
        onCreateChannel={channelsListed() ? channels.create : undefined}
        onMarkAllRead={() => {
          void markAllAgentMessagesRead();
          void channels.markAllRead();
        }}
        hasUnread={
          listedAgents().some(
            (agent) => !userPausedAgentIds().has(agent.id) && (agentUnreadReplies()[agent.id] ?? 0) > 0,
          ) ||
          channels.state.channels.some((channel) => channel.unreadCount > 0 && !archivedChannelIdSet().has(channel.id))
        }
        serverName={activeServer()?.name ?? t("sidebar.topbar.localServer")}
        onOpenServerSettings={(trigger) => {
          const server = activeServer();
          if (server) openServerSettings(server.id, trigger);
        }}
        chatHistory={{
          back: backTarget(),
          forward: chatName(chatHistory.next()),
          keys: chatHistoryKeys(t),
          onBack: chatHistory.goBack,
          onForward: chatHistory.goForward,
        }}
        serverUpdate={(() => {
          const server = activeServer();
          const badge = server ? serverUpdateBadge(server.id) : null;
          return server && badge ? { ...badge, onOpen: () => void showServerUpdate(server.id) } : undefined;
        })()}
        topbarDetail={<DevWorktreeLabel />}
        serverMenu={
          platform.appInfo()
            ? {
                servers: serverActions.orderedServers(),
                view: layout.serverView(),
                onViewChange: layout.setServerView,
                onSelect: serverActions.select,
                onAdd: serverActions.add,
                addCreatesServer: serverActions.addCreatesServer(),
                hiddenServers: serverActions.hiddenServers(),
                ...serverActions.callbacks,
              }
            : undefined
        }
        agents={listedAgents()}
        archivedAgents={archivedAgents()}
        onArchiveAgent={(agentId) => setArchived(agentId, true)}
        onUnarchiveAgent={(agentId) => setArchived(agentId, false)}
        archivedPeekAgentId={archivedPeekAgentId()}
        onOpenArchivedAgent={openArchivedAgent}
        activeAgentId={activeAgentId()}
        showPeople={props.peopleEnabled}
        people={directPeople()}
        directThreads={directThreads()}
        activeDirectMemberId={activeDirectMemberId()}
        agentStates={sidebarAgentStates()}
        channelWaits={channelWaits()}
        channelPreviewsPending={!channels.state.listed}
        agentMoods={agentMoods()}
        agentSubagents={agentSubagents()}
        agentProcesses={agentProcesses()}
        renderBackgroundActivity={(agentId) => <AgentBackgroundActivity agentId={agentId} />}
        layout={mergedLayout()}
        layoutMutable={activeServerSupportsCapability("sidebar-layout")}
        chatOrder={layout.sidebarChatOrder()}
        onChatOrderChange={layout.setSidebarChatOrder}
        rowSize={agentRowSize()}
        onRowSizeChange={changeAgentRowSize}
        tabIds={sidebarTabIds()}
        onTabIdsChange={setSidebarTabIds}
        foldersSupported={activeServerSupportsCapability("sidebar-folders-v1")}
        collapsedSectionIds={collapsedSidebarSectionIds()}
        onMutateLayout={mutateLayout}
        sectionMenu={sectionMenu}
        sectionMark={sectionMark}
        onCreateProject={() => projects.setCreateOpen(true)}
        lockedSectionIds={projectSectionIds()}
        sectionDuplicateSupported={
          activeServerSupportsCapability("agent-duplication") && activeServerSupportsCapability("sidebar-layout")
        }
        duplicatingSectionIds={duplicatingSectionIds()}
        onDuplicateSection={duplicateSection}
        onToggleSection={toggleSidebarSection}
        pinnedItems={pinnedSidebarItems()}
        peopleOrder={sidebarPeopleOrder()}
        onPin={pinSidebarItem}
        onUnpin={unpinSidebarItem}
        onReorderPinned={reorderPinnedSidebarItems}
        onReorderPeople={reorderSidebarPeople}
        onSelectAgent={(agentId) => selectAgent(agentId, agentChatShown(agentId) ? MAIN_THREAD_ID : undefined)}
        onSelectPerson={(memberId) => void selectDirectMember(memberId)}
        onPreloadDirectConversation={props.peopleEnabled ? () => void DirectConversation.preload() : undefined}
        onCreateAgent={() => {
          channels.close();
          openAgentSetup();
        }}
        onEditAgent={editAgent}
        duplicateSupported={activeServerSupportsCapability("agent-duplication")}
        duplicatingAgentIds={duplicatingAgentIds()}
        onDuplicateAgent={duplicateAgent}
        onDeleteAgent={deleteAgent}
        userHiddenAgents={userHiddenAgents()}
        userHiddenAgentsWork={userHiddenAgentsWork()}
        unreadAgentIds={unreadAgentIds()}
        onMarkAgentRead={(agentId) => void markAgentChatRead(agentId)}
        onMarkAgentUnread={
          activeServerSupportsCapability(CONVERSATION_UNREAD_FROM_CAPABILITY)
            ? (agentId) => void markAgentChatUnread(agentId)
            : undefined
        }
        mutedAgentIds={muteSupported() ? mutedAgentIds() : undefined}
        onSetAgentMuted={muteSupported() ? (agentId, muted) => void setAgentMuted(agentId, muted) : undefined}
        onHideAgent={hideAllowed() ? (agentId) => void setAgentHiddenByUser(agentId, true) : undefined}
        onRestoreAgent={hideAllowed() ? (agentId) => void setAgentHiddenByUser(agentId, false) : undefined}
        onNewAgentThread={newAgentThread()}
        agentThreads={sideThreads()}
        onOpenAgentWindow={
          platform.landingPreview
            ? undefined
            : (agentId) => void appPort().openChatWindow({ serverId: activeServerId(), agentId })
        }
        windowAgentIds={windowAgentIds()}
        compact={layout.leftPanelCompact()}
        onExpand={layout.expandSidebar}
        onCollapse={() => layout.setSidebarClosed(true)}
        onOpenSearch={() => setGlobalSearchVisibility(true)}
        footer={
          <>
            <SidebarAlertCards
              cards={alertCards}
              serverName={activeServer()?.name ?? ""}
              members={teamPresence().members}
              onOpenStorage={(serverId) => openServerSettings(serverId, null, "storage")}
            />
            <SidebarUpdateIsland />
          </>
        }
        onOpenMarketplace={() => setSkillsMarketplaceOpen(true)}
        marketplaceSupported={advanced.enabled("marketplace")}
        agentsConnecting={agentListConnecting()}
        emptyAction={
          agentList().length === 0 && agentListSettled()
            ? {
                label: t("sidebar.empty.firstAgent"),
                avatarSeed: agentSetupDraft().avatarSeed,
                avatarHue: agentSetupDraft().avatarHue,
                avatarColor: agentSetupDraft().avatarColor ?? null,
                onSelect: () => {
                  channels.close();
                  openAgentSetup();
                },
              }
            : undefined
        }
      />
    </>
  );
}
