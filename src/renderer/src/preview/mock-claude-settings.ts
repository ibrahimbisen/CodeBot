import type { ClaudeHook, ClaudeMarkdownFile, ClaudeSettingsOverview, CodeBotDesktopApi } from "@codebot/contracts/ipc";

export function createMockClaudeSettings(): Pick<CodeBotDesktopApi, "claudeSettings"> {
  const hooks: ClaudeHook[] = [
    {
      scope: "user",
      file: "~/.claude/settings.json",
      event: "PostToolUse",
      groupIndex: 0,
      hookIndex: 0,
      matcher: "Edit|Write",
      type: "command",
      command: "npx prettier --write .",
      timeout: null,
    },
  ];
  const files: { agent: ClaudeMarkdownFile[]; outputStyle: ClaudeMarkdownFile[] } = { agent: [], outputStyle: [] };
  const enabled = new Map<string, boolean>([["formatter@demo", true]]);
  const overview = (): ClaudeSettingsOverview => ({
    configDir: "~/.claude",
    projectFolder: null,
    scopes: [
      {
        scope: "user",
        file: "~/.claude/settings.json",
        exists: true,
        error: null,
        disableAllHooks: false,
        outputStyle: null,
      },
    ],
    hooks: [...hooks],
    enabledPlugins: [...enabled].map(([id, on]) => ({ scope: "user", id, enabled: on })),
    agents: [...files.agent],
    outputStyles: [...files.outputStyle],
    hookEvents: ["PreToolUse", "PostToolUse", "Stop", "SessionStart", "UserPromptSubmit", "Notification"],
  });
  return {
    claudeSettings: {
      get: async () => overview(),
      plugins: async () => ({
        installed: [...enabled].map(([id, on]) => ({ id, scope: "user", enabled: on, version: "1.0.0" })),
        marketplaces: [{ name: "demo", source: "github", repo: "example/demo" }],
        error: null,
      }),
      saveHook: async (input) => {
        hooks.push({
          scope: input.scope,
          file: "~/.claude/settings.json",
          event: input.event,
          groupIndex: hooks.length,
          hookIndex: 0,
          matcher: input.matcher,
          type: "command",
          command: input.command,
          timeout: input.timeout ?? null,
        });
      },
      removeHook: async (input) => {
        const index = hooks.findIndex(
          (hook) =>
            hook.event === input.event && hook.groupIndex === input.groupIndex && hook.hookIndex === input.hookIndex,
        );
        if (index >= 0) hooks.splice(index, 1);
      },
      setValue: async () => undefined,
      setPluginEnabled: async (input) => {
        enabled.set(input.id, input.enabled);
      },
      pluginCommand: async (input) => ({ ok: true, message: `${input.action} ${input.target}` }),
      saveFile: async (input) => {
        const list = files[input.kind];
        const index = list.findIndex((file) => file.name === (input.previousName ?? input.name));
        const file: ClaudeMarkdownFile = {
          scope: input.scope,
          name: input.name,
          path: `~/.claude/${input.name}.md`,
          title: input.name,
          description: null,
          model: null,
          tools: null,
          content: input.content,
        };
        if (index >= 0) list.splice(index, 1, file);
        else list.push(file);
      },
      deleteFile: async (input) => {
        const list = files[input.kind];
        const index = list.findIndex((file) => file.name === input.name);
        if (index >= 0) list.splice(index, 1);
      },
    },
  };
}
