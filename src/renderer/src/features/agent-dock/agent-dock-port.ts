import type { CodeBotDesktopApi } from "@codebot/contracts/ipc";

export interface AgentDockPort {
  agentDock: CodeBotDesktopApi["agentDock"];
  agent: Pick<
    CodeBotDesktopApi["agent"],
    | "respondToBrowserSecret"
    | "importAttachmentData"
    | "discardDraftAttachment"
    | "readConversationPage"
    | "readTask"
    | "readChannel"
  >;
  servers: Pick<CodeBotDesktopApi["servers"], "list">;
}

export function agentDockPort(): AgentDockPort {
  return window.codebot;
}
