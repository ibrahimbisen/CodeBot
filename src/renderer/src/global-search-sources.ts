import {
  ArrowUpToLine,
  BookMarked,
  Bot,
  CalendarClock,
  MessagesSquare,
  Server,
  Sparkles,
  Store,
  UsersRound,
} from "@codebot/ui";
import type {
  GlobalSearchAction,
  GlobalSearchFile,
  GlobalSearchPage,
  GlobalSearchRoutine,
} from "@codebot/ui/components/GlobalSearch";
import { visibleClearScreen } from "@codebot/ui/features/conversation/createClearScreen";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal } from "solid-js";
import { formatMessageTime } from "./app-message-projection";
import { appPort } from "./app-port";
import { useAdvancedFeatures } from "./features/advanced/advanced-features-context";
import { useAgents } from "./features/agents/agents-context";
import { useChannels } from "./features/channels/channels-context";
import { globalSearchChannels } from "./features/channels/global-search-channels";
import { useGuestChats } from "./features/channels/guest-chats-context";
import { scopedAgent } from "./features/conversation/project-scope";
import {
  activeServerHasProviderSettings,
  serverCanAdminister,
  serverHasAgentDefaults,
  serverSupportsCapability,
} from "./features/servers/server-capabilities";
import { useServerSettings } from "./features/servers/server-settings";
import { useServers } from "./features/servers/servers-context";
import { useSettings } from "./features/settings/settings-context";
import { navItems, settingsTabShown } from "./features/settings/settings-tabs";
import { useUsage } from "./features/usage/usage-context";
import { velmAvailableOn } from "./features/velm/velm-actions";
import { useNavigation } from "./navigation";
import { usePlatform } from "./platform";

const FILE_SEARCH_LIMIT = 50;

export function useGlobalSearchSources(open: () => boolean) {
  const { t, sourceText } = useText();
  const platform = usePlatform();
  const channels = useChannels();
  const guestChats = useGuestChats();
  const { agentList, agentSetupOpen, creatingAgent, openAgentSetup, setSettingsRequest } = useAgents();
  const { selectAgent, globalSearchOpener } = useNavigation();
  const { activeServer } = useServers();
  const advanced = useAdvancedFeatures();
  const { openServerSettings } = useServerSettings();
  const { openAppSettings, setSkillsMarketplaceOpen } = useSettings();
  const { openSchedule } = useUsage();
  const [routines, setRoutines] = createSignal<GlobalSearchRoutine[]>([]);
  const [routinesLoading, setRoutinesLoading] = createSignal(false);
  let routineRequest = 0;

  const filesSearchable = () => {
    const server = activeServer();
    return server?.kind === "local" || serverSupportsCapability(server, "conversation-file-search-v1");
  };

  const searchChannels = createMemo(
    () => {
      const invited = guestChats.listedScopes().map((scope) => ({
        id: scope.chatId,
        name: scope.name(),
        detail: t("guest-chat.row.preview", { host: scope.hostName() ?? t("guest-chat.hostFallback") }),
      }));
      if (!channels.supported()) return invited.length > 0 ? invited : undefined;
      return [...globalSearchChannels(channels.state.channels, sourceText), ...invited];
    },
    { lazy: true },
  );

  createEffect(
    () => (open() && advanced.enabled("routines") ? agentList() : null),
    (agents) => {
      const request = ++routineRequest;
      if (!agents) {
        setRoutines([]);
        setRoutinesLoading(false);
        return;
      }
      setRoutinesLoading(true);
      const names = new Map(agents.map((agent) => [agent.id, agent.name]));
      void Promise.all(
        agents
          .filter((agent) => !scopedAgent(agent.id))
          .map((agent) =>
            appPort()
              .agent.listRoutines(agent.id)
              .catch(() => []),
          ),
      ).then((lists) => {
        if (request !== routineRequest) return;
        setRoutines(() =>
          lists.flat().map((routine) => ({
            id: routine.id,
            name: routine.name,
            agentId: routine.agentId,
            detail: names.get(routine.agentId) ?? "",
          })),
        );
        setRoutinesLoading(false);
      });
    },
  );

  async function searchFiles(query: string, cursor?: string): Promise<GlobalSearchPage<GlobalSearchFile>> {
    const page = await appPort().agent.searchConversationFiles({
      query,
      ...(cursor === undefined ? {} : { cursor }),
      limit: FILE_SEARCH_LIMIT,
    });
    return {
      results: page.results.map((result) => ({
        id: result.attachment.id,
        name: result.attachment.name,
        agentId: result.agentId,
        messageId: result.messageId,
        time: formatMessageTime(result.createdAt),
      })),
      nextCursor: page.nextCursor,
    };
  }

  function selectRoutine(routine: GlobalSearchRoutine): void {
    const agentId = routine.agentId;
    if (!agentId || (agentSetupOpen() && creatingAgent())) return;
    selectAgent(agentId);
    setSettingsRequest({ agentId, nonce: Date.now(), routine: { routineId: routine.id, name: routine.name } });
  }

  const actions = createMemo<GlobalSearchAction[]>(
    () => {
      const server = activeServer();
      const settingsWindow = {
        platform: platform.appInfo()?.platform,
        chatWindow: platform.chatWindow !== null,
        advanced: advanced.settings(),
        velm: velmAvailableOn(platform),
      };
      const list: GlobalSearchAction[] = [
        {
          id: "new-agent",
          label: t("sidebar.new.agent"),
          group: "actions",
          icon: Bot,
          run: () => {
            channels.close();
            openAgentSetup();
          },
        },
      ];
      // Read at each opening: the chat in view can be another one, and it is not a signal.
      const clearScreen = open() ? visibleClearScreen() : undefined;
      if (clearScreen) {
        list.unshift({
          id: "clear-screen",
          label: t("composer.clearScreen.action"),
          detail: t("composer.clearScreen.hint"),
          group: "actions",
          icon: ArrowUpToLine,
          run: clearScreen,
        });
      }
      if (channels.supported()) {
        list.push({
          id: "new-channel",
          label: channels.groupChatSupported() ? t("sidebar.new.channel") : t("sidebar.new.channelPlain"),
          group: "actions",
          icon: MessagesSquare,
          run: channels.create,
        });
      }
      if (advanced.enabled("marketplace")) {
        list.push({
          id: "marketplace",
          label: t("sidebar.topbar.openMarketplace"),
          group: "actions",
          icon: Store,
          run: () => setSkillsMarketplaceOpen(true),
        });
      }
      if (server && advanced.enabled("routines")) {
        list.push({
          id: "schedule",
          label: t("routine.calendar.open"),
          group: "actions",
          icon: CalendarClock,
          run: () => openSchedule(server.id, globalSearchOpener()),
        });
      }
      for (const item of navItems) {
        if (!settingsTabShown(item.value, settingsWindow)) continue;
        list.push({
          id: `settings:${item.value}`,
          label: t(item.titleKey),
          detail: t("conversation.globalSearch.appSettings"),
          group: "settings",
          icon: item.icon,
          run: () => openAppSettings(globalSearchOpener(), item.value),
        });
      }
      if (server) {
        list.push(
          {
            id: "server:general",
            label: t("server.settings.generalTitle"),
            detail: server.name,
            group: "settings",
            icon: Server,
            run: () => openServerSettings(server.id, globalSearchOpener(), "general"),
          },
          {
            id: "server:members",
            label: t("server.settings.membersTitle"),
            detail: server.name,
            group: "settings",
            icon: UsersRound,
            run: () => openServerSettings(server.id, globalSearchOpener(), "members"),
          },
        );
        if (
          serverCanAdminister(server, "agent-memory-limit-v1") &&
          (server.kind === "local" || server.state === "online")
        ) {
          list.push({
            id: "server:memory-limit",
            label: t("server.settings.memoryLimit"),
            detail: server.name,
            group: "settings",
            icon: BookMarked,
            run: () => openServerSettings(server.id, globalSearchOpener(), "memory"),
          });
        }
        if (serverCanAdminister(server, "memory-review-v1") && (server.kind === "local" || server.state === "online")) {
          list.push({
            id: "server:memory-review",
            label: t("server.settings.memoryReview"),
            detail: server.name,
            group: "settings",
            icon: BookMarked,
            run: () => openServerSettings(server.id, globalSearchOpener(), "memory"),
          });
        }
        if (
          serverCanAdminister(server, "skill-learning-v1") &&
          (server.kind === "local" || server.state === "online")
        ) {
          list.push({
            id: "server:skill-learning",
            label: t("server.settings.skillLearning"),
            detail: server.name,
            group: "settings",
            icon: BookMarked,
            run: () => openServerSettings(server.id, globalSearchOpener(), "memory"),
          });
        }
        if (serverHasAgentDefaults(server)) {
          list.push({
            id: "server:agents",
            label: t("server.settings.agentDefaultsTitle"),
            detail: server.name,
            group: "settings",
            icon: Bot,
            run: () => openServerSettings(server.id, globalSearchOpener(), "agents"),
          });
        }
        if (activeServerHasProviderSettings(server)) {
          list.push({
            id: "server:providers",
            label: t("server.settings.providersTitle"),
            detail: server.name,
            group: "settings",
            icon: Sparkles,
            run: () => openServerSettings(server.id, globalSearchOpener(), "providers"),
          });
        }
      }
      return list;
    },
    { lazy: true },
  );

  return {
    channels: searchChannels,
    routines,
    routinesLoading,
    actions,
    searchFiles: () => (filesSearchable() ? searchFiles : undefined),
    openChannel: (channelId: string) => void channels.open(channelId),
    selectRoutine,
  };
}
