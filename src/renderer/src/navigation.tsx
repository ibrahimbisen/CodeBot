import type { GlobalSearchPage } from "@codebot/ui/components/GlobalSearch";
import type { AgentMessage } from "@codebot/ui/data";
import { DRAFT_THREAD_ID, MAIN_THREAD_ID } from "@codebot/ui/features/conversation/threads/thread-types";
import { currentText } from "@codebot/ui/text";
import { createEffect, createSignal, flush, onSettled, untrack } from "solid-js";
import { desktopAnalytics } from "./analytics";
import { type ChatHistoryEntry, chatHistoryShortcut, type HistoryEntry, type HistoryPlace } from "./app-history";
import { useAppHistory } from "./app-history-context";
import { toAgentMessage } from "./app-message-projection";
import { appPort } from "./app-port";
import { useAgentTasks } from "./features/agent-tasks/agent-tasks-context";
import { useAgentThreads } from "./features/agent-threads/agent-threads-context";
import { useAgents } from "./features/agents/agents-context";
import { useChannels } from "./features/channels/channels-context";
import { guestChatServerId } from "./features/channels/guest-chat-state";
import { useGuestChats } from "./features/channels/guest-chats-context";
import { useConversation } from "./features/conversation/conversation-context";
import { useConversationController } from "./features/conversation/conversation-controller-context";
import { useDirectMessages } from "./features/conversation/direct-messages-context";
import { useRemoteDesktop } from "./features/remote-desktop/remote-desktop-context";
import type { ServerSettingsSection } from "./features/servers/ServerSettingsModal";
import { useServerSettings } from "./features/servers/server-settings";
import { useServerSwitch } from "./features/servers/server-switch";
import { useServers } from "./features/servers/servers-context";
import { useSettings } from "./features/settings/settings-context";
import { navItems } from "./features/settings/settings-tabs";
import { usePresence } from "./features/team/team-context";
import { useUsage } from "./features/usage/usage-context";
import { useWindowPage, type WindowPage } from "./features/window/window-page-context";
import { watchLinkIntent } from "./link-intent";
import { usePlatform } from "./platform";
import { createScopeGuard } from "./scope-lifetime";
import { createSimpleContext } from "./simple-context";

const NATIVE_BUTTON_EVENT = "codebot:history-button";

interface NativeButton {
  direction: "back" | "forward";
  source: "page" | "frame" | "swipe";
  x: number;
  y: number;
}

function isNativeButton(value: unknown): value is NativeButton {
  return (
    typeof value === "object" &&
    value !== null &&
    "direction" in value &&
    (value.direction === "back" || value.direction === "forward") &&
    "source" in value &&
    "x" in value &&
    typeof value.x === "number" &&
    "y" in value &&
    typeof value.y === "number"
  );
}

const Navigation = createSimpleContext({
  name: "Navigation",
  init: () => {
    const platform = usePlatform();
    const { peopleEnabled } = platform;
    const { activeServerId, servers } = useServers();
    const { currentTeamMember, directPeople } = usePresence();
    const {
      agentList,
      activeAgent,
      activeAgentId,
      setActiveAgentId,
      agentSetupOpen,
      setAgentSetupOpen,
      setAgentSetupError,
      creatingAgent,
      setSettingsRequest,
      setExplicitlyOpenedAgentChatId,
      appendUiError,
    } = useAgents();
    const { activeDirectMember, setDirectTyping, clearDirectSelection, openDirectConversation } = useDirectMessages();
    const channels = useChannels();
    const guestChats = useGuestChats();
    const agentTasks = useAgentTasks();
    const agentThreads = useAgentThreads();
    const windowPage = useWindowPage();
    const appHistory = useAppHistory();
    const { history } = appHistory;
    const settings = useSettings();
    const serverSettings = useServerSettings();
    const usage = useUsage();
    const { rightPanels, setRightPanels } = useConversationController();
    const { remoteDesktopWorkspaceVisible } = useRemoteDesktop();
    const scopeIsCurrent = createScopeGuard();
    const {
      pruneInactiveAgentHistory,
      clearRecentReply,
      requestConversationRead,
      loadAgentMessagePage,
      markAgentMessagesRead,
    } = useConversation();

    const [globalSearchOpen, setGlobalSearchOpen] = createSignal(false);
    const [messageFocusRequest, setMessageFocusRequest] = createSignal<{
      agentId: string;
      messageId: string;
      nonce: number;
    } | null>(null);

    function selectAgent(agentId: string, tabId?: string): boolean {
      if (agentSetupOpen() && creatingAgent()) return false;
      return openAgent(agentId, tabId);
    }

    function openCreatedAgent(agentId: string): boolean {
      return openAgent(agentId);
    }

    function openAgent(agentId: string, tabId?: string): boolean {
      if (tabId !== undefined) agentThreads.open(agentId, tabId);
      const chatWindow = platform.chatWindow;
      if (chatWindow && agentId !== chatWindow.agentId) {
        void appPort().openChatWindow({ serverId: chatWindow.serverId, agentId });
        return false;
      }
      windowPage.showAgents();
      channels.close();
      const previousAgentId = activeAgentId();
      if (previousAgentId && previousAgentId !== agentId) pruneInactiveAgentHistory(previousAgentId);
      setAgentSetupOpen(false);
      setAgentSetupError(null);
      setDirectTyping(false);
      clearDirectSelection();
      clearRecentReply(agentId);
      setExplicitlyOpenedAgentChatId(agentId);
      setActiveAgentId(agentId);
      requestConversationRead(agentId, true);
      return true;
    }

    async function selectDirectMember(memberId: string): Promise<void> {
      if (agentSetupOpen() && creatingAgent()) return;
      if (!peopleEnabled || !currentTeamMember() || !directPeople().some((member) => member.id === memberId)) return;
      windowPage.showAgents();
      channels.close();
      const previousAgentId = activeAgentId();
      if (previousAgentId) pruneInactiveAgentHistory(previousAgentId);
      setExplicitlyOpenedAgentChatId(null);
      setAgentSetupOpen(false);
      setAgentSetupError(null);
      setSettingsRequest(null);
      await openDirectConversation(memberId);
    }

    const { pendingDirectSelection, setPendingDirectSelection } = useServerSwitch();
    createEffect(
      () => {
        const pending = pendingDirectSelection();
        if (!pending || pending.serverId !== activeServerId()) return null;
        return currentTeamMember() && directPeople().some((member) => member.id === pending.memberId)
          ? pending.memberId
          : null;
      },
      (memberId) => {
        if (!memberId) return;
        setPendingDirectSelection(null);
        void selectDirectMember(memberId);
      },
    );

    let globalSearchOpener: HTMLElement | null = null;

    function setGlobalSearchVisibility(open: boolean): void {
      if (open && !globalSearchOpen()) {
        globalSearchOpener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      }
      setGlobalSearchOpen(open);
    }

    const searchHitThreads = new Map<string, string>();
    const searchHitKey = (agentId: string, messageId: string) => `${agentId}\n${messageId}`;

    async function searchGlobalMessages(
      query: string,
      cursor?: string,
    ): Promise<GlobalSearchPage<{ agentId: string; message: AgentMessage }>> {
      const analytics = desktopAnalytics.scope();
      try {
        const page = await appPort().agent.searchConversationMessages({
          query,
          ...(cursor === undefined ? {} : { cursor }),
          limit: 100,
          includeSideThreads: true,
        });
        if (cursor === undefined) searchHitThreads.clear();
        for (const result of page.results) {
          if (result.taskId) searchHitThreads.set(searchHitKey(result.agentId, result.message.id), result.taskId);
        }
        if (cursor === undefined) {
          analytics.track("search_action", { scope: "global", result: "succeeded", result_count: page.total });
        }
        return {
          results: page.results.map((result) => ({
            agentId: result.agentId,
            message: toAgentMessage(result.message, result.agentId),
          })),
          total: page.total,
          nextCursor: page.nextCursor,
        };
      } catch (error) {
        if (cursor === undefined) {
          analytics.track("search_action", { scope: "global", result: "failed", failure_code: "search_failed" });
        }
        throw error;
      }
    }

    function selectGlobalSearchMessage(agentId: string, messageId: string): void {
      const taskId = searchHitThreads.get(searchHitKey(agentId, messageId));
      if (taskId) {
        agentThreads.open(agentId, taskId);
        selectAgent(agentId);
        return;
      }
      if (!selectAgent(agentId) && platform.chatWindow) return;
      void openAgentMessage(agentId, messageId);
    }

    async function openAgentMessage(agentId: string, messageId: string): Promise<boolean> {
      const serverId = activeServerId();
      await Promise.resolve();
      if (!scopeIsCurrent()) return false;
      try {
        const page = await loadAgentMessagePage(agentId, messageId);
        if (!page) return false;
        setMessageFocusRequest({ agentId, messageId, nonce: Date.now() });
        try {
          let readBoundary = page.messages.at(-1)?.id ?? messageId;
          try {
            if (!scopeIsCurrent()) return true;
            const latestPage = await appPort().agent.readConversationPage({
              agentId,
              anchor: { type: "latest" },
              limit: 1,
            });
            if (!scopeIsCurrent()) return true;
            readBoundary = latestPage.messages.at(-1)?.id ?? readBoundary;
          } catch {}
          await markAgentMessagesRead(agentId, readBoundary, serverId);
        } catch (error) {
          appendUiError(agentId, error, currentText().t("chat.errorStatus.readState"), serverId);
        }
        return true;
      } catch (error) {
        appendUiError(agentId, error, currentText().t("app.errorStatus.messageLoad"), serverId);
        return false;
      }
    }

    const threadShown = (agentId: string, thread: string | undefined): boolean => {
      if (thread === undefined || thread === MAIN_THREAD_ID) return true;
      if (thread === DRAFT_THREAD_ID) return agentThreads.hasDraft(agentId);
      return agentThreads.openIds(agentId).includes(thread);
    };
    const chatExists = (entry: ChatHistoryEntry): boolean => {
      if (entry.kind === "agent") {
        return agentList().some((agent) => agent.id === entry.id) && threadShown(entry.id, entry.thread);
      }
      if (entry.kind === "channel") {
        if (guestChatServerId(entry.id) !== null)
          return guestChats.listedScopes().some((scope) => scope.chatId === entry.id);
        return (
          channels.supported() &&
          channels.state.channels.some((channel) => channel.id === entry.id && !channel.archived)
        );
      }
      return peopleEnabled && directPeople().some((member) => member.id === entry.id);
    };
    const placeExists = (place: HistoryPlace): boolean => {
      if (place.serverId !== activeServerId()) return servers().some((server) => server.id === place.serverId);
      return place.chat === undefined || chatExists(place.chat);
    };

    const currentChat = (): ChatHistoryEntry | null => {
      if (agentSetupOpen() && !guestChats.openScope()) return null;
      const channelId = channels.openChatId();
      if (channelId) return { kind: "channel", id: channelId };
      const member = activeDirectMember();
      if (member) return { kind: "person", id: member.id };
      const agent = activeAgent();
      if (!agent) return null;
      if (!agentTasks.snapshot(agent.id)) return { kind: "agent", id: agent.id };
      return { kind: "agent", id: agent.id, thread: agentThreads.activeId(agent.id) };
    };
    const serverSections = new Map<string, ServerSettingsSection>();
    const sectionOf = (page: WindowPage): string | undefined => {
      if (page === "settings") return settings.appSettingsShownTab();
      if (page === "server-settings") {
        const section = serverSettings.serverSettingsShownSection();
        if (section === null) return undefined;
        serverSections.set(section, section);
        return section;
      }
      return page === "usage" ? usage.state.agentId : undefined;
    };
    const currentPlace = (): HistoryPlace | null => {
      const page = windowPage.page();
      const serverId = activeServerId();
      if (page === "pricing" || !serverId) return null;
      if (page === "agents") {
        const chat = currentChat();
        if (!chat) return null;
        const fullBrowser = chat.kind === "agent" && rightPanels()[chat.id] === "browser-expanded";
        return { serverId, page, chat, ...(fullBrowser ? { fullBrowser } : {}) };
      }
      const section = sectionOf(page);
      const detail = appHistory.detail(page);
      return { serverId, page, ...(section === undefined ? {} : { section }), ...(detail ? { detail } : {}) };
    };
    createEffect(
      () => {
        const place = currentPlace();
        return place
          ? JSON.stringify({ ...place, detail: place.detail && [place.detail.key, place.detail.name] })
          : null;
      },
      () =>
        untrack(() => {
          const place = currentPlace();
          if (place) history.record(place);
        }),
    );

    function openChat(chat: ChatHistoryEntry, fullBrowser: boolean): void {
      windowPage.showAgents();
      if (chat.kind === "agent") {
        selectAgent(chat.id, chat.thread);
        const panel = rightPanels()[chat.id];
        if (fullBrowser !== (panel === "browser-expanded")) {
          setRightPanels((panels) => ({ ...panels, [chat.id]: fullBrowser ? "browser-expanded" : "none" }));
        }
      } else if (chat.kind === "channel") void channels.open(chat.id);
      else void selectDirectMember(chat.id);
    }

    function openPage(entry: HistoryEntry): void {
      const openers: Record<Exclude<WindowPage, "agents" | "pricing">, () => void> = {
        tasks: () => windowPage.openTasks(null),
        schedule: () => windowPage.openSchedule(null),
        workflows: () => {
          const workflowId = entry.detail?.key;
          windowPage.openWorkflows(
            null,
            workflowId === undefined ? undefined : { serverId: entry.serverId, workflowId },
          );
        },
        usage: () => usage.openUsage(entry.serverId, null, entry.section),
        library: () => windowPage.openLibrary(null),
        livePages: () => windowPage.openLivePages(null),
        browsers: () => windowPage.openBrowsers(null),
        computers: () => windowPage.openComputers(null),
        velm: () => windowPage.openVelm(null),
        crm: () => windowPage.openCrm(null),
        marketplace: () => {
          windowPage.leavePricing();
          settings.setSkillsMarketplaceOpen(true);
        },
        settings: () => {
          settings.openAppSettings(undefined, undefined);
          flush();
          const tab = navItems.find((item) => item.value === entry.section)?.value;
          if (tab) settings.openAppSettings(undefined, tab);
        },
        "server-settings": () =>
          serverSettings.openServerSettings(entry.serverId, null, serverSections.get(entry.section ?? "") ?? null),
      };
      if (entry.page === "agents" || entry.page === "pricing") return;
      if (entry.detail) appHistory.requestDetail(entry.detail.data);
      openers[entry.page]();
    }

    let openServer: ((serverId: string) => void) | undefined;
    let applied: HistoryEntry | null = null;

    function applyHistory(entry: HistoryEntry): void {
      if (entry.serverId !== activeServerId()) {
        openServer?.(entry.serverId);
        return;
      }
      applied = entry;
      if (entry.page !== "agents") openPage(entry);
      else if (entry.chat) openChat(entry.chat, entry.fullBrowser === true);
    }

    createEffect(
      () => {
        const target = history.pending();
        return target && target.serverId === activeServerId() && placeExists(target) ? target.id : null;
      },
      (id) =>
        untrack(() => {
          const target = history.pending();
          if (id !== null && target && applied !== target) applyHistory(target);
        }),
    );

    function goInHistory(offset: 1 | -1): boolean {
      const entry = history.go(offset, placeExists);
      if (!entry) return false;
      applyHistory(entry);
      return true;
    }
    const goBack = () => {
      const pageBack = windowPage.pageBack();
      if (pageBack) pageBack.back();
      else if (!goInHistory(-1) && windowPage.page() !== "agents") windowPage.showAgents();
    };
    const goForward = () => {
      goInHistory(1);
    };

    const modalOpen = (): boolean =>
      document.querySelector('[aria-modal="true"], [role=alertdialog]') !== null ||
      document.body.style.pointerEvents === "none";
    const insideOverlay = (target: EventTarget | null): boolean =>
      target instanceof Element && target.closest("[role=dialog], [role=alertdialog], [role=menu]") !== null;
    const historyBlocked = (event: Event): boolean =>
      event.defaultPrevented || remoteDesktopWorkspaceVisible() || modalOpen() || insideOverlay(event.target);

    function move(direction: "back" | "forward"): void {
      if (direction === "back") goBack();
      else goForward();
    }

    onSettled(watchLinkIntent);

    onSettled(() => {
      const onKeyDown = (event: KeyboardEvent) => {
        const command = chatHistoryShortcut(event);
        if (!command) {
          if (!event.metaKey && !event.ctrlKey && !event.altKey) history.cancelRestore();
          return;
        }
        if (historyBlocked(event)) return;
        event.preventDefault();
        move(command);
      };
      const onPointerDown = (event: PointerEvent) => {
        if (event.button === 0) history.cancelRestore();
      };
      const onMouseDown = (event: MouseEvent) => {
        if (event.button === 3 || event.button === 4) event.preventDefault();
      };
      const onMouseUp = (event: MouseEvent) => {
        if (event.button !== 3 && event.button !== 4) return;
        const blocked = historyBlocked(event);
        event.preventDefault();
        if (!blocked) move(event.button === 3 ? "back" : "forward");
      };
      const onNativeButton = (event: Event) => {
        const detail = event instanceof CustomEvent ? event.detail : null;
        if (!isNativeButton(detail)) return;
        const at = detail.source === "page" ? null : document.elementFromPoint(detail.x, detail.y);
        if (detail.source === "frame" && at?.tagName !== "IFRAME") return;
        if (remoteDesktopWorkspaceVisible() || modalOpen() || insideOverlay(at)) return;
        move(detail.direction);
      };
      window.addEventListener("keydown", onKeyDown);
      window.addEventListener("pointerdown", onPointerDown, true);
      window.addEventListener("mousedown", onMouseDown);
      window.addEventListener("mouseup", onMouseUp);
      window.addEventListener(NATIVE_BUTTON_EVENT, onNativeButton);
      return () => {
        window.removeEventListener("keydown", onKeyDown);
        window.removeEventListener("pointerdown", onPointerDown, true);
        window.removeEventListener("mousedown", onMouseDown);
        window.removeEventListener("mouseup", onMouseUp);
        window.removeEventListener(NATIVE_BUTTON_EVENT, onNativeButton);
      };
    });

    return {
      selectAgent,
      openCreatedAgent,
      selectDirectMember,
      openAgentMessage,
      messageFocusRequest,
      globalSearchOpen,
      setGlobalSearchVisibility,
      globalSearchOpener: () => globalSearchOpener,
      searchGlobalMessages,
      selectGlobalSearchMessage,
      chatHistory: {
        previous: () => history.peek(-1, placeExists),
        next: () => history.peek(1, placeExists),
        pageBack: windowPage.pageBack,
        goBack,
        goForward,
        setServerOpener: (open: (serverId: string) => void) => {
          openServer = open;
        },
      },
    };
  },
});

export const NavigationProvider = Navigation.provider;
export const useNavigation = Navigation.use;
