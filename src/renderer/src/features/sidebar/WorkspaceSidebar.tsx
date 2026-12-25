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
import { sidebarRunStarts } from "@codebot/ui/features/sidebar/sidebar-attention";
import type { SidebarPinnedItem } from "@codebot/ui/features/sidebar/sidebar-pins";
import { teamMemberName } from "@codebot/ui/features/team/TeamPersonAvatar";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, onSettled } from "solid-js";
import { actionToast } from "../../action-toast";
import { type ChatHistoryEntry, chatHistoryKeys, type HistoryPlace } from "../../app-history";
import { appPort } from "../../app-port";
import { changeAgentRowSize, useAgentRowSize } from "../../appearance-choice";
import { matchesShortcut, shortcutLabel } from "../../keyboard-shortcut-preference";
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
import { guestChatId, guestChatServerId } from "../channels/guest-chat-state";
import { useGuestChats } from "../channels/guest-chats-context";
import { useConversation } from "../conversation/conversation-context";
import { useDirectMessages } from "../conversation/direct-messages-context";
import { mainChatClosed } from "../conversation/project-scope";
import { useSidebarInvitations } from "../invitations/InvitationCards";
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
import { chatPlacementKey, mergeChatPlacements, withChatPlacement } from "./chat-project-placement";
import { DevWorktreeLabel } from "./DevWorktreeLabel";
import {
  type GuestChatPlaces,
  mergeGuestChatLayout,
  mergeGuestChatPins,
  planGuestChatLayoutAction,
  planGuestChatPinOrder,
  readGuestChatPlaces,
  withGuestChatPin,
  withoutGuestChats,
  writeGuestChatPlaces,
} from "./guest-chat-places";
import { onPlacementsChanged } from "./placement-events";
import { planProjectDrop } from "./project-chat-drop";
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

const PAGE_NAMES = {
  tasks: "app.rail.tasks",
  schedule: "app.rail.schedule",
  workflows: "app.rail.workflows",
  usage: "app.rail.usage",
  library: "app.rail.library",
  livePages: "app.rail.livePages",
  browsers: "app.rail.browsers",
  computers: "app.rail.computers",
  velm: "app.rail.velm",
  crm: "app.rail.crm",
  marketplace: "app.rail.marketplace",
  settings: "app.settingsPage.title",
  "server-settings": "app.settingsPage.title",
} as const;

export function WorkspaceSidebar(props: { peopleEnabled: boolean }) {
  const { t } = useText();
  const layout = useLayout();
  const agentRowSize = useAgentRowSize();
  const platform = usePlatform();
  const channels = useChannels();
  const advanced = useAdvancedFeatures();
  const windowPage = useWindowPage();
  const serverScope = useServerScope();
  const { servers, activeServer, activeServerId, activeServerSupportsCapability } = useServers();
  const guestChats = useGuestChats();
  const invitationProps = useSidebarInvitations(() => layout.leftPanelCompact());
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
  const { pendingPrompts, approvals, queues } = useTurns();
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
    const entry = chatHistory.previous();
    if (entry) return placeName(entry);
    return windowPage.page() === "agents" ? null : { name: t("app.rail.agents") };
  };
  const forwardTarget = (): { name: string } | null => {
    const entry = chatHistory.next();
    return entry ? placeName(entry) : null;
  };
  const placeName = (entry: HistoryPlace): { name: string } => {
    if (entry.serverId !== activeServerId())
      return { name: servers().find((server) => server.id === entry.serverId)?.name ?? "" };
    if (entry.detail) return { name: entry.detail.name };
    if (entry.chat) return chatName(entry.chat);
    const page = entry.page;
    if (page === "agents" || page === "pricing") return { name: t("app.rail.agents") };
    return { name: t(PAGE_NAMES[page]) };
  };
  const chatName = (entry: ChatHistoryEntry): { name: string } => {
    if (entry.kind === "agent") return { name: agentList().find((agent) => agent.id === entry.id)?.name ?? "" };
    if (entry.kind === "channel") {
      if (guestChatServerId(entry.id) !== null)
        return {
          name:
            guestChats
              .scopes()
              .find((scope) => scope.chatId === entry.id)
              ?.name() ?? "",
        };
      return { name: channels.state.channels.find((channel) => channel.id === entry.id)?.name ?? "" };
    }
    const member = directPeople().find((person) => person.id === entry.id);
    return { name: member ? teamMemberName(member) : "" };
  };
  const {
    sidebarLayout,
    collapsedSidebarSectionIds,
    mutateSidebarLayout,
    applySidebarLayoutAction,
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
    savePlacements(next);
  };
  const savePlacements = (next: ProjectFolderPlacements) => {
    setPlacements(next);
    writeLocalPlacements(next);
    if (placementsOnServer()) {
      const serverId = activeServerId();
      void placementServer(serverId)
        .write(next)
        .catch(() => actionToast.warning(t("project.placement.notSaved")));
    }
  };
  /** The place of a chat in a project is layout only, kept with the places of this person. */
  const placeChat = (chatId: string, place: { projectSectionId: string; beforeChatId: string | null } | null) => {
    const current = placements()[chatPlacementKey(chatId)];
    if (
      current?.parentId === (place?.projectSectionId ?? undefined) &&
      current?.beforeSectionId === (place?.beforeChatId ?? undefined)
    ) {
      return;
    }
    if (!current && !place) return;
    savePlacements(withChatPlacement(placements(), chatId, place));
  };
  const ownLayout = createMemo((): SidebarLayoutSnapshot => {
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
    return mergeChatPlacements(
      { ...base, ...mergeProjectFolders(base, folders, placements()), agentAssignments: assignments },
      projectSectionIds(),
      new Set(channels.state.channels.map((channel) => channel.id)),
      placements(),
    );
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
  const mutateOwnLayout = (action: SidebarLayoutAction): Promise<void> => {
    const ids = projectSectionIds();
    const drop = planProjectDrop(action, {
      projects: projects.visibleProjects(),
      agentIds: new Set(agentList().map((agent) => agent.id)),
      channelIds: new Set(channels.state.channels.map((channel) => channel.id)),
      canAddAgents: projectAgentAddSupported(),
    });
    if (drop) {
      if (drop.kind === "gone") {
        actionToast.warning(t("project.drop.gone"));
        return Promise.resolve();
      }
      if (drop.kind === "notAllowed") {
        actionToast.warning(t("project.drop.notAllowed", { project: drop.project }));
        return Promise.resolve();
      }
      const target = drop.addToProjectId === null ? null : projects.project(drop.addToProjectId);
      if (target?.sharing && target.sharing.myLevel !== "owner") {
        actionToast.warning(t("project.drop.notAllowed", { project: target.name }));
        return Promise.resolve();
      }
      if (drop.addToProjectId === null) {
        placeChat(drop.chatId, drop.place);
        return Promise.resolve();
      }
      return projects.addAgent(drop.addToProjectId, drop.chatId).then(() => placeChat(drop.chatId, drop.place));
    }
    if (action.type === "rename" && ids.has(action.sectionId)) {
      const projectId = projectIdOfSection(action.sectionId);
      const name = action.name.trim().slice(0, PROJECT_LIMITS.name);
      if (!projectId || !name) return Promise.resolve();
      return projects.updateProject({ projectId, name }).then(() => undefined);
    }
    if (action.type === "nest") {
      if (ids.size === 0) return mutateSidebarLayout(action);
      const plan = planFolderNest(ownLayout(), ids, action);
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
    if (action.type === "assign" || action.type === "move-agent") placeChat(action.agentId, null);
    return mutateSidebarLayout(action);
  };
  const mutateLayout = async (action: SidebarLayoutAction): Promise<void> => {
    const plan = planGuestChatLayoutAction(action, guestLayout(), guestChatIdSet(), guestPlaces());
    if (!plan) return mutateOwnLayout(action);
    const createdFor = plan.createdForChatId;
    if (createdFor !== null && plan.ownAction) {
      const known = new Set(sidebarLayout().sections.map((section) => section.id));
      const created = (await applySidebarLayoutAction(plan.ownAction)).sections.find(
        (section) => !known.has(section.id),
      );
      if (created)
        saveGuestPlaces({
          ...guestPlaces(),
          chats: { ...guestPlaces().chats, [createdFor]: { sectionId: created.id, next: [] } },
        });
      return;
    }
    if (plan.ownAction) await mutateOwnLayout(plan.ownAction);
    saveGuestPlaces(plan.places);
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

  const [guestPlaces, setGuestPlaces] = createSignal<GuestChatPlaces>(readGuestChatPlaces(activeServerId()));
  const saveGuestPlaces = (next: GuestChatPlaces) => {
    setGuestPlaces(next);
    writeGuestChatPlaces(activeServerId(), next);
  };
  onSettled(() =>
    guestChats.onLeft((serverIds) =>
      saveGuestPlaces(withoutGuestChats(guestPlaces(), new Set(serverIds.map(guestChatId)))),
    ),
  );
  const guestChatIds = createMemo(() => guestChats.listedScopes().map((scope) => scope.chatId));
  const guestChatIdSet = createMemo(() => new Set(guestChatIds()));
  const guestLayout = createMemo(() =>
    mergeGuestChatLayout(
      ownLayout(),
      [...channels.state.channels.map((channel) => channel.id), ...agentList().map((agent) => agent.id)],
      guestChatIds(),
      guestPlaces(),
    ),
  );
  const mergedLayout = () => guestLayout().layout;
  const pinnedItems = createMemo(() => mergeGuestChatPins(pinnedSidebarItems(), guestChatIds(), guestPlaces()));
  const pinItem = (item: SidebarPinnedItem, pinned: boolean) => {
    if (guestChatIdSet().has(item.id)) saveGuestPlaces(withGuestChatPin(guestPlaces(), item.id, pinned));
    else if (pinned) pinSidebarItem(item);
    else unpinSidebarItem(item);
  };
  const reorderPins = (items: SidebarPinnedItem[]) => {
    const plan = planGuestChatPinOrder(items, guestChatIdSet(), guestPlaces());
    const current = pinnedSidebarItems().filter((item) => item.kind !== "person");
    const changed =
      plan.own.length !== current.length ||
      plan.own.some((item, index) => item.id !== current[index]?.id || item.kind !== current[index]?.kind);
    if (changed) reorderPinnedSidebarItems(plan.own);
    saveGuestPlaces(plan.places);
  };
  const guestChatRows = createMemo(
    () => new Map(guestChats.listedScopes().map((scope) => [scope.chatId, scope.sidebarChat()])),
  );
  const guestChannels = createMemo(() => guestChats.listedScopes().map((scope) => scope.sidebarChannel()));
  const listedMutedIds = createMemo((): ReadonlySet<string> | undefined => {
    const guests = guestChats
      .listedScopes()
      .filter((scope) => scope.server().notificationsMuted)
      .map((scope) => scope.chatId);
    const own = muteSupported() ? mutedAgentIds() : undefined;
    return guests.length === 0 ? own : new Set([...(own ?? []), ...guests]);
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
  const activeAgentId = () => (activeDirectMember() || channels.openChatId() ? "" : (activeAgent()?.id ?? ""));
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
        channels={[...guestChannels(), ...visibleChannels()]}
        deletedChannels={sidebarChannels().filter((channel) => channel.archived)}
        archivedChannels={archivedChannels()}
        onArchiveChannel={(channelId) => setChannelArchivedHere(channelId, true)}
        onUnarchiveChannel={(channelId) => setChannelArchivedHere(channelId, false)}
        activeChannelId={channels.openChatId()}
        onSelectChannel={(id) => void channels.open(id)}
        onEditChannel={(id) => void channels.editChannel(id)}
        onDeleteChannel={channels.deletionSupported() ? channels.remove : undefined}
        onRestoreChannel={channels.deletionSupported() ? channels.restore : undefined}
        showingArchivedChannels={channelsListed() && channels.state.archived}
        onToggleArchivedChannels={channelsListed() ? channels.toggleArchived : undefined}
        onCreateChannel={channelsListed() ? channels.create : undefined}
        peopleChats={channels.groupChatSupported()}
        channelPeople={channels.people()}
        onMarkAllRead={() => {
          void markAllAgentMessagesRead();
          void channels.markAllRead();
          for (const scope of guestChats.listedScopes()) void scope.controller.markAllRead();
        }}
        hasUnread={
          guestChannels().some((channel) => channel.unreadCount > 0) ||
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
          forward: forwardTarget(),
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
        guestChats={guestChatRows()}
        topChatIds={guestLayout().topChatIds}
        guestChatActions={serverActions.callbacks}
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
        agentRunStarts={sidebarRunStarts(queues())}
        nextShortcut={{
          text: shortcutLabel("nextUnread", t),
          matches: (event) => matchesShortcut(event, "nextUnread"),
        }}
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
        sectionColor={(sectionId) => projects.project(projectIdOfSection(sectionId))?.color ?? null}
        onCreateProject={() => projects.setCreateOpen(true)}
        lockedSectionIds={projectSectionIds()}
        sectionDuplicateSupported={
          activeServerSupportsCapability("agent-duplication") && activeServerSupportsCapability("sidebar-layout")
        }
        duplicatingSectionIds={duplicatingSectionIds()}
        onDuplicateSection={duplicateSection}
        onToggleSection={toggleSidebarSection}
        pinnedItems={pinnedItems()}
        peopleOrder={sidebarPeopleOrder()}
        onPin={(item) => pinItem(item, true)}
        onUnpin={(item) => pinItem(item, false)}
        onReorderPinned={reorderPins}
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
        mutedAgentIds={listedMutedIds()}
        onSetAgentMuted={
          muteSupported() ? (agentId, muted, until) => void setAgentMuted(agentId, muted, until) : undefined
        }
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
        {...invitationProps()}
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
        agentsUnknown={!agentListSettled()}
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
