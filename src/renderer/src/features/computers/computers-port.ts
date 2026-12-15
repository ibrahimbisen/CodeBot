import type { CodeBotDesktopApi } from "@codebot/contracts/ipc";

export interface ComputersPort {
  storage: Pick<CodeBotDesktopApi["storage"], "getMachineMetrics">;
  auth: Pick<CodeBotDesktopApi["auth"], "refreshServers">;
  servers: Pick<CodeBotDesktopApi["servers"], "retryConnection">;
}

export function computersPort(): ComputersPort {
  return window.codebot;
}
