import type { ChatGuestView, CodeBotDesktopApi } from "@codebot/contracts/ipc";
import { currentText } from "@codebot/ui/text";
import type { ConversationRuntime } from "../conversation/conversation-runtime";
import type { ChannelsPort } from "./channels-port";
import { type GroupChatApi, ownAgentsForChats } from "./group-chat-port";

export interface GuestChatCalls {
  readView: () => Promise<ChatGuestView>;
  port: ChannelsPort;
  conversation: ConversationRuntime;
}

function refused(): Promise<never> {
  return Promise.reject(new Error(currentText().t("guest-chat.notAllowed")));
}

function silent(): () => void {
  return () => undefined;
}

function guestGroupChat(api: CodeBotDesktopApi, serverId: string): GroupChatApi {
  return {
    listPeople: () => api.servers.listPeople(serverId),
    setPeople: refused,
    setTyping: (input) => api.agent.channelTyping(input, serverId),
    guests: refused,
    visiting: (input) => api.agent.channelVisitingAgents(input, serverId),
    ownAgents: () => ownAgentsForChats(api),
    subscribe: (listener) =>
      api.agent.onScopedEvent(({ serverId: source, event }) => {
        if (source !== serverId) return;
        if (event.type === "channel-typing") {
          listener({ type: "typing", channelId: event.channelId, memberId: event.memberId, typing: event.typing });
        } else if (event.type === "channel-people-changed") {
          listener({ type: "people-changed", channelId: event.channelId });
        }
      }),
  };
}

export function guestChatCalls(api: CodeBotDesktopApi, serverId: string): GuestChatCalls {
  const port: ChannelsPort = {
    agent: {
      listChannels: () => api.agent.listChannels(serverId),
      readChannel: (input) => api.agent.readChannel(input, serverId),
      channelCommand: (command) =>
        command.type === "send" || command.type === "read" || command.type === "resume" || command.type === "stop"
          ? api.agent.channelCommand(command, serverId)
          : refused(),
      deleteChannelMessage: (input) => api.agent.deleteChannelMessage(input, serverId),
      chooseAttachments: (input) => api.agent.chooseAttachments(input, serverId),
      openAttachment: (input) => api.agent.openAttachment(input, serverId),
      discardDraftAttachment: (id) => api.agent.discardDraftAttachment(id, serverId),
      downloadAttachments: (input) => api.agent.downloadAttachments(input, serverId),
      respondToApproval: refused,
      respondToBrowserSecret: refused,
      respondToBrowserTakeover: refused,
      respondToPrompt: refused,
      listChannelMemories: refused,
      createChannelMemory: refused,
      updateChannelMemory: refused,
      deleteChannelMemory: refused,
      clearChannelMemories: refused,
      listChannelRoutines: refused,
      listChannelRoutineRuns: refused,
      createChannelRoutine: refused,
      updateChannelRoutine: refused,
      deleteChannelRoutine: refused,
      testChannelRoutine: refused,
      onEvent: silent,
    },
    groupChat: guestGroupChat(api, serverId),
    browser: { capturePreview: refused },
    openUrl: (url) => api.openUrl(url),
    fileActions: "native",
    onAttachmentImport: (listener) =>
      api.agent.onAttachmentImport((event) => {
        if (!("serverId" in event) || event.serverId === serverId) listener(event);
      }),
  };
  const conversation: ConversationRuntime = {
    agent: {
      discardDraftAttachment: (id, target = serverId) => api.agent.discardDraftAttachment(id, target),
      importAttachmentData: (data, target = serverId) => api.agent.importAttachmentData(data, target),
      downloadAttachments: (input) => api.agent.downloadAttachments(input, serverId),
      openAttachment: (input) => api.agent.openAttachment(input, serverId),
      stopAttachmentDownload: (id) => api.agent.stopAttachmentDownload(id, serverId),
      onAttachmentDownload: (listener) => api.agent.onAttachmentDownload(listener),
      onAttachmentImport: (listener) => api.agent.onAttachmentImport(listener),
      retryAttachmentImport: (requestId) => api.agent.retryAttachmentImport(requestId),
      discardAttachmentImport: (requestId) => api.agent.discardAttachmentImport(requestId),
      listInstalledSkills: () => Promise.resolve([]),
      listMcpServers: () => Promise.resolve([]),
      editQueuedMessage: refused,
      listWorkspaceDirectory: refused,
      openSharedFile: refused,
      openWorkspaceFile: refused,
      previewSharedFile: refused,
      previewWorkspaceFile: refused,
      respondToBrowserSecret: refused,
      setMessageReaction: refused,
    },
    browser: api.browser,
    voice: api.voice,
    openUrl: (url) => api.openUrl(url),
  };
  return { readView: () => api.agent.chatGuestView(serverId), port, conversation };
}
