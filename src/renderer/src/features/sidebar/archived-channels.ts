import { createArchivedChatIds } from "./archived-chats";

const archivedChannels = createArchivedChatIds("codebot:archived-channels:");

export const archivedChannelIds = archivedChannels.ids;
export const setChannelArchived = archivedChannels.setArchived;
export const replaceArchivedChannels = archivedChannels.replace;
