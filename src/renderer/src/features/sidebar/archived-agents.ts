import { createArchivedChatIds } from "./archived-chats";

const archivedAgents = createArchivedChatIds("codebot:archived-agents:");

export const archivedAgentIds = archivedAgents.ids;
export const setAgentArchived = archivedAgents.setArchived;
export const replaceArchivedAgents = archivedAgents.replace;
