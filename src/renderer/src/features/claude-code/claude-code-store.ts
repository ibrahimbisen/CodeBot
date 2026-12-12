import type {
  ClaudeFileKind,
  ClaudeHook,
  ClaudeMarkdownFile,
  ClaudePluginAction,
  ClaudePluginsState,
  ClaudeSettingsOverview,
  ClaudeSettingsScope,
} from "@codebot/contracts/ipc";
import { LOCAL_SERVER_ID } from "@codebot/contracts/ipc";
import { createStore } from "solid-js";

export type ClaudeCodeSection = "hooks" | "plugins" | "agents" | "outputStyles";

export interface HookDraft {
  original: ClaudeHook | null;
  scope: ClaudeSettingsScope;
  event: string;
  matcher: string;
  command: string;
  timeout: string;
}

export interface FileDraft {
  kind: ClaudeFileKind;
  original: ClaudeMarkdownFile | null;
  scope: ClaudeSettingsScope;
  name: string;
  content: string;
}

export interface CommandNote {
  ok: boolean;
  message: string;
}

interface ClaudeCodeState {
  project: string | null;
  section: ClaudeCodeSection;
  overview: ClaudeSettingsOverview | null;
  plugins: ClaudePluginsState | null;
  pluginsLoading: boolean;
  userSetup: boolean | null;
  loadError: unknown;
  actionError: unknown;
  busy: boolean;
  note: CommandNote | null;
  hookDraft: HookDraft | null;
  fileDraft: FileDraft | null;
}

export function agentTemplate(name: string): string {
  return `---\nname: ${name}\ndescription: When Claude should use this subagent.\ntools: Read, Grep, Glob\n---\n\nYou are a focused helper. Describe the task and how to report the result.\n`;
}

export function outputStyleTemplate(name: string): string {
  return `---\nname: ${name}\ndescription: What this style changes.\n---\n\nWrite the instructions for how Claude answers.\n`;
}

export function createClaudeCodeStore() {
  const api = () => window.codebot.claudeSettings;
  const [state, setState] = createStore<ClaudeCodeState>({
    project: null,
    section: "hooks",
    overview: null,
    plugins: null,
    pluginsLoading: false,
    userSetup: null,
    loadError: null,
    actionError: null,
    busy: false,
    note: null,
    hookDraft: null,
    fileDraft: null,
  });
  const projectInput = () => ({ projectFolder: state.project });

  async function loadOverview(): Promise<void> {
    try {
      const overview = await api().get(projectInput());
      setState((current) => {
        current.overview = overview;
        current.loadError = null;
      });
    } catch (error) {
      setState((current) => {
        current.loadError = error;
      });
    }
  }

  async function loadPlugins(): Promise<void> {
    setState((current) => {
      current.pluginsLoading = true;
    });
    try {
      const plugins = await api().plugins(projectInput());
      setState((current) => {
        current.plugins = plugins;
      });
    } catch (error) {
      setState((current) => {
        current.plugins = { installed: [], marketplaces: [], error: error instanceof Error ? error.message : null };
      });
    } finally {
      setState((current) => {
        current.pluginsLoading = false;
      });
    }
  }

  async function loadUserSetup(): Promise<void> {
    try {
      const setting = await window.codebot.hostAdmin.getClaudeUserSetup(LOCAL_SERVER_ID);
      setState((current) => {
        current.userSetup = setting.enabled;
      });
    } catch {
      setState((current) => {
        current.userSetup = null;
      });
    }
  }

  async function reload(): Promise<void> {
    await Promise.all([loadOverview(), loadUserSetup(), state.section === "plugins" ? loadPlugins() : undefined]);
  }

  async function act(work: () => Promise<void>, after: "overview" | "plugins" | "both" = "overview"): Promise<boolean> {
    setState((current) => {
      current.busy = true;
      current.actionError = null;
    });
    try {
      await work();
      if (after !== "plugins") await loadOverview();
      if (after !== "overview") await loadPlugins();
      return true;
    } catch (error) {
      setState((current) => {
        current.actionError = error;
      });
      return false;
    } finally {
      setState((current) => {
        current.busy = false;
      });
    }
  }

  function setProject(project: string | null): void {
    setState((current) => {
      current.project = project;
      current.hookDraft = null;
      current.fileDraft = null;
      current.plugins = null;
    });
    void reload();
  }

  function setSection(section: ClaudeCodeSection): void {
    setState((current) => {
      current.section = section;
    });
    if (section === "plugins" && state.plugins === null && !state.pluginsLoading) void loadPlugins();
  }

  function setHookDraft(draft: HookDraft | null): void {
    setState((current) => {
      current.hookDraft = draft;
    });
  }

  function patchHookDraft(patch: Partial<HookDraft>): void {
    setState((current) => {
      if (current.hookDraft) Object.assign(current.hookDraft, patch);
    });
  }

  function setFileDraft(draft: FileDraft | null): void {
    setState((current) => {
      current.fileDraft = draft;
    });
  }

  function patchFileDraft(patch: Partial<FileDraft>): void {
    setState((current) => {
      if (current.fileDraft) Object.assign(current.fileDraft, patch);
    });
  }

  async function saveHook(): Promise<void> {
    const draft = state.hookDraft;
    if (!draft) return;
    const seconds = Number(draft.timeout.trim());
    const original = draft.original;
    const saved = await act(async () => {
      if (original && original.scope !== draft.scope) {
        await api().removeHook({
          ...projectInput(),
          scope: original.scope,
          event: original.event,
          groupIndex: original.groupIndex,
          hookIndex: original.hookIndex,
        });
      }
      const sameScope = original !== null && original.scope === draft.scope;
      await api().saveHook({
        ...projectInput(),
        scope: draft.scope,
        event: draft.event,
        matcher: draft.matcher.trim(),
        command: draft.command.trim(),
        timeout: draft.timeout.trim() && Number.isFinite(seconds) && seconds > 0 ? seconds : null,
        ...(sameScope
          ? { previousEvent: original.event, groupIndex: original.groupIndex, hookIndex: original.hookIndex }
          : {}),
      });
    });
    if (saved) setHookDraft(null);
  }

  async function removeHook(hook: ClaudeHook): Promise<void> {
    await act(() =>
      api().removeHook({
        ...projectInput(),
        scope: hook.scope,
        event: hook.event,
        groupIndex: hook.groupIndex,
        hookIndex: hook.hookIndex,
      }),
    );
  }

  async function setDisableAllHooks(scope: ClaudeSettingsScope, value: boolean): Promise<void> {
    await act(() => api().setValue({ ...projectInput(), scope, key: "disableAllHooks", value }));
  }

  async function setOutputStyle(scope: ClaudeSettingsScope, value: string | null): Promise<void> {
    await act(() => api().setValue({ ...projectInput(), scope, key: "outputStyle", value }));
  }

  async function setPluginEnabled(scope: ClaudeSettingsScope, id: string, enabled: boolean): Promise<void> {
    await act(() => api().setPluginEnabled({ ...projectInput(), scope, id, enabled }), "both");
  }

  async function pluginCommand(
    action: ClaudePluginAction,
    target: string,
    scope?: ClaudeSettingsScope,
  ): Promise<boolean> {
    setState((current) => {
      current.note = null;
    });
    let ok = false;
    await act(async () => {
      const result = await api().pluginCommand({ ...projectInput(), action, target, ...(scope ? { scope } : {}) });
      ok = result.ok;
      setState((current) => {
        current.note = result;
      });
    }, "both");
    return ok;
  }

  async function saveFile(): Promise<void> {
    const draft = state.fileDraft;
    if (!draft) return;
    const original = draft.original;
    const saved = await act(async () => {
      const moved = original !== null && original.scope !== draft.scope;
      await api().saveFile({
        ...projectInput(),
        scope: draft.scope,
        kind: draft.kind,
        name: draft.name.trim(),
        content: draft.content,
        ...(original && !moved ? { previousName: original.name } : {}),
      });
      if (original && moved) {
        await api().deleteFile({ ...projectInput(), scope: original.scope, kind: draft.kind, name: original.name });
      }
    });
    if (saved) setFileDraft(null);
  }

  async function deleteFile(kind: ClaudeFileKind, file: ClaudeMarkdownFile): Promise<void> {
    await act(() => api().deleteFile({ ...projectInput(), scope: file.scope, kind, name: file.name }));
  }

  return {
    state,
    reload,
    loadPlugins,
    setProject,
    setSection,
    setHookDraft,
    patchHookDraft,
    setFileDraft,
    patchFileDraft,
    saveHook,
    removeHook,
    setDisableAllHooks,
    setOutputStyle,
    setPluginEnabled,
    pluginCommand,
    saveFile,
    deleteFile,
  };
}

export type ClaudeCodeStore = ReturnType<typeof createClaudeCodeStore>;
