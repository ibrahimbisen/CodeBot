import type { AttachmentSummary, CodeBotDesktopApi, FilePreview } from "@codebot/contracts/ipc";
import type { AttachmentMediaSource } from "@codebot/ui/features/conversation/AttachmentCards";
import type { ChannelMemoriesApi } from "../conversation/memories-port";
import type { EventRoutinesApi } from "../conversation/routine-webhooks-api";
import type { ChannelRoutinesApi } from "../conversation/routines-port";
import type { ChannelFoldersApi } from "./channel-folders-port";
import type { GroupChatApi } from "./group-chat-port";

export interface ChannelsPort {
  agent: Pick<
    CodeBotDesktopApi["agent"],
    | "channelCommand"
    | "chooseAttachments"
    | "listChannels"
    | "openAttachment"
    | "readChannel"
    | "respondToApproval"
    | "respondToBrowserSecret"
    | "respondToBrowserTakeover"
    | "respondToPrompt"
  > &
    ChannelMemoriesApi &
    ChannelRoutinesApi &
    Partial<Pick<CodeBotDesktopApi["agent"], "discardDraftAttachment" | "downloadAttachments">> &
    Partial<Pick<CodeBotDesktopApi["agent"], "deleteChannelMessage">> &
    Partial<Pick<CodeBotDesktopApi["agent"], "setChannelImage">> &
    Partial<ChannelFoldersApi & Pick<CodeBotDesktopApi["agent"], "chooseChannelFolder">> &
    Partial<
      Pick<
        CodeBotDesktopApi["agent"],
        "clearChannelContext" | "compactChannelContext" | "channelCompactAvailability" | "deleteChannelHistory"
      >
    >;
  eventRoutines?: EventRoutinesApi | undefined;
  groupChat?: GroupChatApi | undefined;
  browser: Pick<CodeBotDesktopApi["browser"], "capturePreview">;
  openUrl: CodeBotDesktopApi["openUrl"];
  fileActions: "native" | "browser";
  previewAttachment?: (attachment: AttachmentSummary) => Promise<FilePreview>;
  attachmentMedia?: AttachmentMediaSource;
  visualPage?: (attachment: AttachmentSummary) => Promise<string>;
  importAttachments?: (files: File[]) => Promise<AttachmentSummary[]>;
  onAttachmentImport?: CodeBotDesktopApi["agent"]["onAttachmentImport"];
}

function channelCallsOf(agent: CodeBotDesktopApi["agent"], serverId: string): ChannelsPort["agent"] {
  return {
    ...agent,
    listChannels: () => agent.listChannels(serverId),
    readChannel: (input) => agent.readChannel(input, serverId),
    channelCommand: (input) => agent.channelCommand(input, serverId),
    deleteChannelMessage: (input) => agent.deleteChannelMessage(input, serverId),
    setChannelImage: (input) => agent.setChannelImage(input, serverId),
    respondToApproval: (input) => agent.respondToApproval(input, serverId),
    respondToBrowserSecret: (input) => agent.respondToBrowserSecret(input, serverId),
    respondToBrowserTakeover: (input) => agent.respondToBrowserTakeover(input, serverId),
    respondToPrompt: (input) => agent.respondToPrompt(input, serverId),
    clearChannelContext: (channelId) => agent.clearChannelContext(channelId, serverId),
    compactChannelContext: (channelId) => agent.compactChannelContext(channelId, serverId),
    channelCompactAvailability: (channelId) => agent.channelCompactAvailability(channelId, serverId),
    deleteChannelHistory: (channelId) => agent.deleteChannelHistory(channelId, serverId),
  };
}

export function channelsPort(serverId: string): ChannelsPort {
  const api = window.codebot;
  return {
    agent: channelCallsOf(api.agent, serverId),
    browser: api.browser,
    openUrl: (url) => api.openUrl(url),
    fileActions: "native",
    onAttachmentImport: (listener) => api.agent.onAttachmentImport(listener),
  };
}
