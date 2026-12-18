import type { CodeBotDesktopApi } from "@codebot/contracts/ipc";

export interface AgentsPort {
  agent: Pick<
    CodeBotDesktopApi["agent"],
    | "createAgent"
    | "deleteAgent"
    | "duplicateAgent"
    | "getAgentAdminSettings"
    | "getAgentHostSettings"
    | "updateAgentHostSettings"
    | "getAgentBackupModels"
    | "updateAgentBackupModels"
    | "getAgentNewChat"
    | "updateAgentNewChat"
    | "getAgentPlanCard"
    | "updateAgentPlanCard"
    | "getAgentBuiltinMemory"
    | "updateAgentBuiltinMemory"
    | "getAgentFastMode"
    | "updateAgentFastMode"
    | "listAgents"
    | "listConversationReads"
    | "listModels"
    | "onEvent"
    | "getRuntimeSnapshot"
    | "listPendingPrompts"
    | "readConversationPage"
    | "readSubagentTranscript"
    | "stopSubagents"
    | "setAgentHidden"
    | "setAgentNotificationLevel"
    | "setAvatar"
    | "updateAgent"
    | "updateAgentAdminSettings"
  >;
  providerAdmin: Pick<CodeBotDesktopApi["providerAdmin"], "accounts" | "accountUsage">;
  backgroundProcesses: Pick<CodeBotDesktopApi["backgroundProcesses"], "list">;
}

export function agentsPort(): AgentsPort {
  return window.codebot;
}
