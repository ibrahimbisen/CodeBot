import type { CodeBotDesktopApi } from "@codebot/contracts/ipc";

export interface GitActionsPort {
  plan: CodeBotDesktopApi["explorer"]["gitActionPlan"];
  run: CodeBotDesktopApi["explorer"]["gitActionRun"];
  draft: CodeBotDesktopApi["agent"]["draftGitText"];
  openUrl: CodeBotDesktopApi["openUrl"];
}

export function gitActionsPort(): GitActionsPort {
  return {
    plan: (input, serverId) => window.codebot.explorer.gitActionPlan(input, serverId),
    run: (input, serverId) => window.codebot.explorer.gitActionRun(input, serverId),
    draft: (input, serverId) => window.codebot.agent.draftGitText(input, serverId),
    openUrl: (url) => window.codebot.openUrl(url),
  };
}
