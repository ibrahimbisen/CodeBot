import { CHANNEL_CHATS_CAPABILITY, CHANNEL_TASK_CANCEL_CAPABILITY } from "@codebot/contracts/ipc";
import { CHANNEL_BROWSER_CAPABILITY } from "@codebot/contracts/team-protocol/channel-browser-v1";
import { CHANNEL_FOLDERS_CAPABILITY } from "@codebot/contracts/team-protocol/channel-folders-v1";
import { CHANNEL_ISOLATION_CAPABILITY } from "@codebot/contracts/team-protocol/channel-isolation-v1";
import { CHANNEL_PICTURE_CAPABILITY } from "@codebot/contracts/team-protocol/channel-picture-v1";
import { CHAT_GUESTS_CAPABILITY } from "@codebot/contracts/team-protocol/chat-guests-v1";
import { CHAT_HISTORY_CAPABILITY } from "@codebot/contracts/team-protocol/chat-history-v1";
import { GROUP_CHAT_CAPABILITY } from "@codebot/contracts/team-protocol/group-chat-v1";
import { MESSAGE_DELETE_CAPABILITY } from "@codebot/contracts/team-protocol/message-delete-v1";
import { VISITING_AGENTS_CAPABILITY } from "@codebot/contracts/team-protocol/visiting-agents-v1";
import { createContext, type ParentProps, untrack, useContext } from "solid-js";
import { noteAgentRequest } from "../../agent-requests";
import { useAuth } from "../account/account-context";
import { useAdvancedFeatures } from "../advanced/advanced-features-context";
import { useAgents } from "../agents/agents-context";
import { useDirectMessages } from "../conversation/direct-messages-context";
import { saveRemoteFrameChannels } from "../servers/remote-workspace-frame";
import { serverLacksCapability, serverRoleCanAdminister } from "../servers/server-capabilities";
import { useServers } from "../servers/servers-context";
import { usePresence } from "../team/team-context";
import { useWindowPage } from "../window/window-page-context";
import { readChannelSelection, writeChannelSelection } from "./channel-selection";
import { type ChannelsController, createChannelsController } from "./channels-controller";
import { type ChannelsPort, channelsPort } from "./channels-port";
import { desktopGroupChat } from "./group-chat-port";
import { guestChatServerId } from "./guest-chat-state";
import { useGuestChats } from "./guest-chats-context";

const ChannelsContext = createContext<ChannelsController>(undefined, { name: "Channels" });

export function useChannels(): ChannelsController {
  try {
    return useContext(ChannelsContext);
  } catch (cause) {
    throw new Error("Channels is unavailable outside its provider.", { cause });
  }
}

export function ChannelsControllerProvider(props: ParentProps<{ controller: ChannelsController }>) {
  return <ChannelsContext value={props.controller}>{props.children}</ChannelsContext>;
}

export function ChannelsProvider(props: ParentProps) {
  const { activeServer, activeServerId, activeServerSupportsCapability } = useServers();
  const advanced = useAdvancedFeatures();
  const { agentList, setAgentSetupOpen } = useAgents();
  const { clearDirectSelection, setDirectTyping } = useDirectMessages();
  const windowPage = useWindowPage();
  const guestChats = useGuestChats();
  const { centralAuth } = useAuth();
  const { readerMemberId } = usePresence();
  const selectionServerId = untrack(activeServerId);
  const accountKey = () => {
    const auth = centralAuth();
    return auth.status === "signed_in" ? auth.user.id : auth.status;
  };
  const port = (): ChannelsPort => {
    const base = channelsPort(selectionServerId);
    return {
      ...base,
      groupChat: desktopGroupChat(window.codebot, () => selectionServerId),
      agent: {
        ...base.agent,
        channelCommand: (command) => {
          const page = own.state.page;
          if (command.type === "send" && page?.channel.id === command.channelId) {
            for (const member of page.channel.members) noteAgentRequest(selectionServerId, member.agentId);
          }
          return base.agent.channelCommand(command);
        },
      },
    };
  };
  const own = createChannelsController({
    port,
    agents: agentList,
    scopeKey: accountKey,
    readSelection: (account) =>
      account === "loading" || account === "error"
        ? null
        : (readChannelSelection()[account]?.[selectionServerId] ?? null),
    writeSelection: (channelId) => {
      const status = centralAuth().status;
      if (status === "signed_in" || status === "signed_out") {
        writeChannelSelection(accountKey(), selectionServerId, channelId);
      }
    },
    supported: () => advanced.enabled("channels") && activeServerSupportsCapability(CHANNEL_CHATS_CAPABILITY),
    deletionSupported: () => activeServer()?.kind !== "remote" || serverRoleCanAdminister(activeServer()),
    taskCancelSupported: () => activeServerSupportsCapability(CHANNEL_TASK_CANCEL_CAPABILITY),
    isolationSupported: () => activeServerSupportsCapability(CHANNEL_ISOLATION_CAPABILITY),
    browserSupported: () => activeServerSupportsCapability(CHANNEL_BROWSER_CAPABILITY),
    messageDeletionSupported: () => activeServerSupportsCapability(MESSAGE_DELETE_CAPABILITY),
    deletesAnyMessage: () => activeServer()?.kind === "local" || serverRoleCanAdminister(activeServer()),
    pictureSupported: () =>
      activeServer()?.kind === "local" || activeServerSupportsCapability(CHANNEL_PICTURE_CAPABILITY),
    contextActionsSupported: () =>
      activeServer() !== undefined && activeServerSupportsCapability(CHAT_HISTORY_CAPABILITY),
    foldersMode: () => {
      const server = activeServer();
      if (server?.kind === "local") return "local";
      return server?.kind === "remote" &&
        activeServerSupportsCapability(CHANNEL_FOLDERS_CAPABILITY) &&
        serverRoleCanAdminister(server)
        ? "remote"
        : null;
    },
    groupChatSupported: () => activeServerSupportsCapability(GROUP_CHAT_CAPABILITY),
    guestsReady: () => activeServerSupportsCapability(CHAT_GUESTS_CAPABILITY),
    visitingReady: () => activeServerSupportsCapability(VISITING_AGENTS_CAPABILITY),
    visitingTooOld: () => serverLacksCapability(activeServer(), VISITING_AGENTS_CAPABILITY),
    hostName: () => activeServer()?.name ?? "",
    selfMemberId: () => readerMemberId(),
    canManagePeople: () => serverRoleCanAdminister(activeServer()),
    guestChatId: guestChats.openChatId,
    beforeOpen: () => {
      guestChats.close();
      setAgentSetupOpen(false);
      setDirectTyping(false);
      clearDirectSelection();
      windowPage.showAgents();
    },
    canMarkRead: () => document.hasFocus() && guestChats.openChatId() === null && !windowPage.conversationCovered(),
    onList: (channels) => {
      const server = activeServer();
      const auth = centralAuth();
      if (server?.kind === "remote" && auth.status === "signed_in")
        saveRemoteFrameChannels(auth.user.id, server.id, channels);
    },
  });
  const controller: ChannelsController = {
    ...own,
    open: async (channelId) => {
      const serverId = guestChatServerId(channelId);
      if (serverId === null) await own.open(channelId);
      else guestChats.openInvitedChat(serverId);
    },
    close: () => {
      guestChats.close();
      own.close();
    },
  };
  return <ChannelsControllerProvider controller={controller}>{props.children}</ChannelsControllerProvider>;
}
