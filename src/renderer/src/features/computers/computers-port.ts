import type { CodeBotDesktopApi } from "@codebot/contracts/ipc";

export interface ComputersPort {
  storage: Pick<CodeBotDesktopApi["storage"], "getMachineMetrics" | "getComputerUsage">;
  auth: Pick<CodeBotDesktopApi["auth"], "refreshServers">;
  servers: Pick<CodeBotDesktopApi["servers"], "retryConnection">;
  host: Pick<CodeBotDesktopApi["host"], "updateIdentity">;
  hostAdmin: Pick<
    CodeBotDesktopApi["hostAdmin"],
    "updateIdentity" | "getAdvancedFeatures" | "setAdvancedFeature" | "startUpdate" | "getUpdateStatus"
  >;
}

export function computersPort(): ComputersPort {
  return window.codebot;
}
