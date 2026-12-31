import type {
  ClaudeFileKind,
  ClaudeHook,
  ClaudeInstalledPlugin,
  ClaudeMarkdownFile,
  ClaudeSettingsScope,
} from "@codebot/contracts/ipc";
import { CLAUDE_SETTINGS_LIMITS, LOCAL_SERVER_ID } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import {
  Alert,
  AlertDescription,
  Badge,
  Button,
  ConfirmDialog,
  Field,
  Input,
  NativeSelect,
  Plus,
  RefreshCw,
  SettingsSection,
  SlidingTabs,
  Switch,
  SwitchField,
  Text,
  Textarea,
  TriangleAlert,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { useProjects } from "../projects/projects-context";
import { useServers } from "../servers/servers-context";
import {
  agentTemplate,
  type ClaudeCodeSection,
  type ClaudeCodeStore,
  createClaudeCodeStore,
  type FileDraft,
  type HookDraft,
  outputStyleTemplate,
} from "./claude-code-store";

const SECTIONS: ReadonlyArray<{ value: ClaudeCodeSection; key: AppTextKey }> = [
  { value: "hooks", key: "claudeCode.section.hooks" },
  { value: "plugins", key: "claudeCode.section.plugins" },
  { value: "agents", key: "claudeCode.section.agents" },
  { value: "outputStyles", key: "claudeCode.section.outputStyles" },
];

const SCOPE_KEY = {
  user: "claudeCode.scope.user",
  project: "claudeCode.scope.project",
  local: "claudeCode.scope.local",
} as const satisfies Record<ClaudeSettingsScope, AppTextKey>;

const BUILT_IN_STYLES = ["Explanatory", "Learning"];

interface PendingConfirm {
  title: string;
  confirmLabel?: string;
  run: () => Promise<void> | void;
}

type ReplaceDraft = (dirty: boolean, run: () => void) => void;

function scopeKey(scope: string): AppTextKey | null {
  return scope === "user" || scope === "project" || scope === "local" ? SCOPE_KEY[scope] : null;
}

function ScopeBadge(props: { scope: string }): JSX.Element {
  const { t } = useText();
  const label = () => {
    const key = scopeKey(props.scope);
    return key ? t(key) : props.scope;
  };
  return <Badge variant={props.scope === "user" ? "info-light" : "secondary"}>{label()}</Badge>;
}

function ScopeSelect(props: {
  value: ClaudeSettingsScope;
  scopes: readonly ClaudeSettingsScope[];
  disabled?: boolean;
  onChange: (scope: ClaudeSettingsScope) => void;
}): JSX.Element {
  const { t } = useText();
  return (
    <Field label={t("claudeCode.scope.label")}>
      <NativeSelect
        size="sm"
        value={props.value}
        disabled={props.disabled}
        onChange={(event) => {
          const next = props.scopes.find((scope) => scope === event.currentTarget.value);
          if (next) props.onChange(next);
        }}
      >
        <For each={props.scopes}>{(scope) => <option value={scope}>{t(SCOPE_KEY[scope])}</option>}</For>
      </NativeSelect>
    </Field>
  );
}

export function SettingsClaudeCodeTab(): JSX.Element {
  const { t, errorMessage } = useText();
  const store = createClaudeCodeStore();
  const projects = useProjects();
  const servers = useServers();
  const local = () => servers.activeServerId() === LOCAL_SERVER_ID;
  const projectFolders = () => (local() ? projects.visibleProjects() : []);
  const [confirm, setConfirm] = createSignal<PendingConfirm | null>(null);
  const [confirmPending, setConfirmPending] = createSignal(false);
  onSettled(() => {
    void store.reload();
  });
  onCleanup(store.keepDrafts);
  const replaceDraft: ReplaceDraft = (dirty, run) => {
    if (!dirty) run();
    else setConfirm({ title: t("common.discardTitle"), confirmLabel: t("common.discardConfirm"), run });
  };
  const settingsScopes = (): ClaudeSettingsScope[] => (store.state.project ? ["user", "project", "local"] : ["user"]);
  const fileScopes = (): ClaudeSettingsScope[] => (store.state.project ? ["user", "project"] : ["user"]);

  return (
    <div class="claude-code-tab">
      <Show when={!local()}>
        <Alert tone="neutral">
          <AlertDescription>{t("claudeCode.remoteServer")}</AlertDescription>
        </Alert>
      </Show>
      <Show when={store.state.userSetup === false}>
        <Alert tone="warning">
          <TriangleAlert aria-hidden="true" />
          <AlertDescription>{t("claudeCode.userSetupOff")}</AlertDescription>
        </Alert>
      </Show>
      <div class="claude-code-toolbar">
        <Field label={t("claudeCode.project.label")}>
          <NativeSelect
            size="sm"
            value={store.state.project ?? ""}
            onChange={(event) => {
              const next = event.currentTarget.value || null;
              event.currentTarget.value = store.state.project ?? "";
              replaceDraft(store.hookDirty() || store.fileDirty(), () => store.setProject(next));
            }}
          >
            <option value="">{t("claudeCode.project.none")}</option>
            <For each={projectFolders()}>{(project) => <option value={project.mainFolder}>{project.name}</option>}</For>
          </NativeSelect>
        </Field>
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={store.state.busy}
          onClick={() => void store.reload()}
        >
          <RefreshCw aria-hidden="true" />
          {t("claudeCode.reload")}
        </Button>
      </div>
      <Show when={store.state.loadError}>
        <Alert tone="danger">
          <AlertDescription>{errorMessage(store.state.loadError, t("claudeCode.loadFailed"))}</AlertDescription>
        </Alert>
      </Show>
      <For each={store.state.overview?.scopes.filter((scope) => scope.error) ?? []}>
        {(scope) => (
          <Alert tone="danger">
            <AlertDescription>
              {t("claudeCode.fileError", { file: scope.file, error: scope.error ?? "" })}
            </AlertDescription>
          </Alert>
        )}
      </For>
      <Show when={store.state.actionError}>
        <Alert tone="danger">
          <AlertDescription>{errorMessage(store.state.actionError, t("claudeCode.saveFailed"))}</AlertDescription>
        </Alert>
      </Show>
      <SlidingTabs.Root
        value={store.state.section}
        onChange={(value) => {
          const next = SECTIONS.find((section) => section.value === value);
          if (next) store.setSection(next.value);
        }}
      >
        <SlidingTabs.List aria-label={t("claudeCode.tab.title")}>
          <For each={SECTIONS}>
            {(section) => <SlidingTabs.Trigger value={section.value}>{t(section.key)}</SlidingTabs.Trigger>}
          </For>
        </SlidingTabs.List>
      </SlidingTabs.Root>
      <Show when={store.state.section === "hooks"}>
        <HooksSection store={store} scopes={settingsScopes()} onConfirm={setConfirm} onReplaceDraft={replaceDraft} />
      </Show>
      <Show when={store.state.section === "plugins"}>
        <PluginsSection store={store} scopes={settingsScopes()} onConfirm={setConfirm} />
      </Show>
      <Show when={store.state.section === "agents"}>
        <FilesSection
          store={store}
          kind="agent"
          scopes={fileScopes()}
          onConfirm={setConfirm}
          onReplaceDraft={replaceDraft}
        />
      </Show>
      <Show when={store.state.section === "outputStyles"}>
        <OutputStyleChoice store={store} />
        <FilesSection
          store={store}
          kind="outputStyle"
          scopes={fileScopes()}
          onConfirm={setConfirm}
          onReplaceDraft={replaceDraft}
        />
      </Show>
      <Text variant="caption" tone="muted">
        {t("claudeCode.backupNote")}
      </Text>
      <ConfirmDialog
        open={confirm() !== null}
        tone="destructive"
        title={confirm()?.title ?? ""}
        confirmLabel={confirm()?.confirmLabel ?? t("claudeCode.delete")}
        pending={confirmPending()}
        onCancel={() => setConfirm(null)}
        onConfirm={async () => {
          const pending = confirm();
          if (!pending) return;
          setConfirmPending(true);
          try {
            await pending.run();
          } finally {
            setConfirmPending(false);
            setConfirm(null);
          }
        }}
      />
    </div>
  );
}

function HooksSection(props: {
  store: ClaudeCodeStore;
  scopes: ClaudeSettingsScope[];
  onConfirm: (confirm: PendingConfirm) => void;
  onReplaceDraft: ReplaceDraft;
}): JSX.Element {
  const { t } = useText();
  const state = props.store.state;
  const hooks = () => state.overview?.hooks ?? [];
  const events = () => state.overview?.hookEvents ?? [];
  const openDraft = (draft: HookDraft) =>
    props.onReplaceDraft(props.store.hookDirty(), () => props.store.setHookDraft(draft));
  const startNew = () =>
    openDraft({
      original: null,
      scope: props.scopes.includes("project") ? "project" : "user",
      event: "PreToolUse",
      matcher: "",
      command: "",
      timeout: "",
    });
  const startEdit = (hook: ClaudeHook) =>
    openDraft({
      original: hook,
      scope: hook.scope,
      event: hook.event,
      matcher: hook.matcher,
      command: hook.command,
      timeout: hook.timeout === null ? "" : String(hook.timeout),
    });
  return (
    <SettingsSection
      title={t("claudeCode.section.hooks")}
      actions={
        <Button type="button" size="sm" variant="outline" disabled={state.busy} onClick={startNew}>
          <Plus aria-hidden="true" />
          {t("claudeCode.hooks.add")}
        </Button>
      }
    >
      <For each={state.overview?.scopes ?? []}>
        {(scope) => (
          <SwitchField
            label={
              <>
                {t("claudeCode.hooks.disableAll")} <ScopeBadge scope={scope.scope} />
              </>
            }
            description={t("claudeCode.hooks.disableAllDescription", { file: scope.file })}
            checked={scope.disableAllHooks}
            disabled={state.busy || scope.error !== null}
            onChange={(checked: boolean) => void props.store.setDisableAllHooks(scope.scope, checked)}
          />
        )}
      </For>
      <Show when={state.hookDraft}>
        {(draft) => (
          <form
            class="claude-code-form"
            onSubmit={(event) => {
              event.preventDefault();
              void props.store.saveHook();
            }}
          >
            <Text variant="label">{t(draft().original ? "claudeCode.hooks.edit" : "claudeCode.hooks.add")}</Text>
            <div class="claude-code-form-row">
              <ScopeSelect
                value={draft().scope}
                scopes={props.scopes}
                disabled={state.busy}
                onChange={(scope) => props.store.patchHookDraft({ scope })}
              />
              <Field label={t("claudeCode.hooks.event")}>
                <NativeSelect
                  size="sm"
                  value={draft().event}
                  disabled={state.busy}
                  onChange={(event) => props.store.patchHookDraft({ event: event.currentTarget.value })}
                >
                  <For each={events()}>{(name) => <option value={name}>{name}</option>}</For>
                </NativeSelect>
              </Field>
              <Field label={t("claudeCode.hooks.timeout")}>
                <Input
                  size="sm"
                  inputmode="numeric"
                  value={draft().timeout}
                  disabled={state.busy}
                  onValueChange={(value: string) => props.store.patchHookDraft({ timeout: value })}
                />
              </Field>
            </div>
            <Field label={t("claudeCode.hooks.matcher")} description={t("claudeCode.hooks.matcherHint")}>
              <Input
                size="sm"
                value={draft().matcher}
                maxlength={CLAUDE_SETTINGS_LIMITS.matcher}
                spellcheck={false}
                disabled={state.busy}
                onValueChange={(value: string) => props.store.patchHookDraft({ matcher: value })}
              />
            </Field>
            <Field label={t("claudeCode.hooks.command")}>
              <Input
                size="sm"
                value={draft().command}
                maxlength={CLAUDE_SETTINGS_LIMITS.command}
                spellcheck={false}
                autocomplete="off"
                disabled={state.busy}
                onValueChange={(value: string) => props.store.patchHookDraft({ command: value })}
              />
            </Field>
            <div class="claude-code-form-actions">
              <Button type="button" variant="outline" size="sm" onClick={() => props.store.setHookDraft(null)}>
                {t("common.cancel")}
              </Button>
              <Button
                type="submit"
                size="sm"
                loading={state.busy}
                loadingLabel={t("claudeCode.saving")}
                disabled={draft().command.trim() === ""}
              >
                {t("claudeCode.save")}
              </Button>
            </div>
          </form>
        )}
      </Show>
      <Show when={hooks().length > 0} fallback={<Text tone="secondary">{t("claudeCode.empty")}</Text>}>
        <ul class="claude-code-list">
          <For each={hooks()}>
            {(hook) => (
              <li class="claude-code-row">
                <div class="claude-code-row-main">
                  <div class="claude-code-row-title">
                    <ScopeBadge scope={hook.scope} />
                    <Text variant="label">{hook.event}</Text>
                    <Show when={hook.matcher}>
                      <Badge variant="outline">{hook.matcher}</Badge>
                    </Show>
                  </div>
                  <code class="claude-code-command">{hook.command}</code>
                </div>
                <div class="claude-code-row-actions">
                  <Show when={hook.type === "command"}>
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      disabled={state.busy}
                      onClick={() => startEdit(hook)}
                    >
                      {t("claudeCode.edit")}
                    </Button>
                  </Show>
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    disabled={state.busy}
                    onClick={() =>
                      props.onConfirm({
                        title: t("claudeCode.hooks.deleteConfirm", { file: hook.file }),
                        run: () => props.store.removeHook(hook),
                      })
                    }
                  >
                    {t("claudeCode.delete")}
                  </Button>
                </div>
              </li>
            )}
          </For>
        </ul>
      </Show>
    </SettingsSection>
  );
}

function pluginScope(plugin: ClaudeInstalledPlugin): ClaudeSettingsScope {
  return plugin.scope === "project" || plugin.scope === "local" ? plugin.scope : "user";
}

function PluginsSection(props: {
  store: ClaudeCodeStore;
  scopes: ClaudeSettingsScope[];
  onConfirm: (confirm: PendingConfirm) => void;
}): JSX.Element {
  const { t } = useText();
  const state = props.store.state;
  const [pluginTarget, setPluginTarget] = createSignal("");
  const [marketTarget, setMarketTarget] = createSignal("");
  const [installScope, setInstallScope] = createSignal<ClaudeSettingsScope>("user");
  const installed = () => state.plugins?.installed ?? [];
  const settingsOnly = () =>
    (state.overview?.enabledPlugins ?? []).filter(
      (entry) => !installed().some((plugin) => plugin.id === entry.id && pluginScope(plugin) === entry.scope),
    );
  const scope = () => (props.scopes.includes(installScope()) ? installScope() : "user");
  return (
    <>
      <Show when={state.note}>
        {(note) => (
          <Alert tone={note().ok ? "success" : "danger"}>
            <AlertDescription>
              <pre class="claude-code-output">{note().message}</pre>
            </AlertDescription>
          </Alert>
        )}
      </Show>
      <Show when={state.plugins?.error}>
        {(error) => (
          <Alert tone="warning">
            <AlertDescription>{t("claudeCode.plugins.cliFailed", { error: error() })}</AlertDescription>
          </Alert>
        )}
      </Show>
      <SettingsSection
        title={t("claudeCode.plugins.installed")}
        actions={
          <Show when={state.pluginsLoading || (state.busy && state.section === "plugins")}>
            <Text variant="caption" tone="muted">
              {t(state.pluginsLoading ? "claudeCode.plugins.loading" : "claudeCode.plugins.running")}
            </Text>
          </Show>
        }
      >
        <form
          class="claude-code-form-row"
          onSubmit={(event) => {
            event.preventDefault();
            const target = pluginTarget().trim();
            if (!target) return;
            void props.store.pluginCommand("install", target, scope()).then((ok) => ok && setPluginTarget(""));
          }}
        >
          <Field label={t("claudeCode.plugins.installTarget")}>
            <Input
              size="sm"
              value={pluginTarget()}
              maxlength={CLAUDE_SETTINGS_LIMITS.target}
              spellcheck={false}
              disabled={state.busy}
              onValueChange={(value: string) => setPluginTarget(value)}
            />
          </Field>
          <ScopeSelect value={scope()} scopes={props.scopes} disabled={state.busy} onChange={setInstallScope} />
          <Button type="submit" size="sm" disabled={state.busy || pluginTarget().trim() === ""}>
            {t("claudeCode.plugins.install")}
          </Button>
        </form>
        <Show
          when={installed().length > 0 || settingsOnly().length > 0}
          fallback={<Text tone="secondary">{t("claudeCode.empty")}</Text>}
        >
          <ul class="claude-code-list">
            <For each={installed()}>
              {(plugin) => (
                <li class="claude-code-row">
                  <div class="claude-code-row-main">
                    <div class="claude-code-row-title">
                      <ScopeBadge scope={plugin.scope ?? "user"} />
                      <Text variant="label">{plugin.id}</Text>
                      <Show when={plugin.version}>
                        <Text variant="caption" tone="muted">
                          {plugin.version}
                        </Text>
                      </Show>
                    </div>
                    <For each={plugin.errors ?? []}>
                      {(error) => (
                        <Text variant="caption" tone="danger">
                          {error}
                        </Text>
                      )}
                    </For>
                  </div>
                  <div class="claude-code-row-actions">
                    <Switch
                      aria-label={t("claudeCode.plugins.enabled")}
                      checked={plugin.enabled === true}
                      disabled={state.busy}
                      onChange={(checked: boolean) =>
                        void props.store.setPluginEnabled(pluginScope(plugin), plugin.id, checked)
                      }
                    />
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      disabled={state.busy}
                      onClick={() => void props.store.pluginCommand("update", plugin.id, pluginScope(plugin))}
                    >
                      {t("claudeCode.plugins.update")}
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      disabled={state.busy}
                      onClick={() =>
                        props.onConfirm({
                          title: t("claudeCode.plugins.uninstallConfirm", { name: plugin.id }),
                          run: async () => {
                            await props.store.pluginCommand("uninstall", plugin.id, pluginScope(plugin));
                          },
                        })
                      }
                    >
                      {t("claudeCode.plugins.uninstall")}
                    </Button>
                  </div>
                </li>
              )}
            </For>
            <For each={settingsOnly()}>
              {(entry) => (
                <li class="claude-code-row">
                  <div class="claude-code-row-main">
                    <div class="claude-code-row-title">
                      <ScopeBadge scope={entry.scope} />
                      <Text variant="label">{entry.id}</Text>
                      <Badge variant="outline">{t("claudeCode.plugins.settingsOnly")}</Badge>
                    </div>
                  </div>
                  <div class="claude-code-row-actions">
                    <Switch
                      aria-label={t("claudeCode.plugins.enabled")}
                      checked={entry.enabled}
                      disabled={state.busy}
                      onChange={(checked: boolean) => void props.store.setPluginEnabled(entry.scope, entry.id, checked)}
                    />
                  </div>
                </li>
              )}
            </For>
          </ul>
        </Show>
      </SettingsSection>
      <SettingsSection title={t("claudeCode.plugins.marketplaces")}>
        <form
          class="claude-code-form-row"
          onSubmit={(event) => {
            event.preventDefault();
            const target = marketTarget().trim();
            if (!target) return;
            void props.store.pluginCommand("marketplace-add", target, scope()).then((ok) => ok && setMarketTarget(""));
          }}
        >
          <Field label={t("claudeCode.plugins.marketplaceTarget")}>
            <Input
              size="sm"
              value={marketTarget()}
              maxlength={CLAUDE_SETTINGS_LIMITS.target}
              spellcheck={false}
              disabled={state.busy}
              onValueChange={(value: string) => setMarketTarget(value)}
            />
          </Field>
          <Button type="submit" size="sm" disabled={state.busy || marketTarget().trim() === ""}>
            {t("claudeCode.plugins.addMarketplace")}
          </Button>
        </form>
        <Show
          when={(state.plugins?.marketplaces ?? []).length > 0}
          fallback={<Text tone="secondary">{t("claudeCode.empty")}</Text>}
        >
          <ul class="claude-code-list">
            <For each={state.plugins?.marketplaces ?? []}>
              {(market) => (
                <li class="claude-code-row">
                  <div class="claude-code-row-main">
                    <Text variant="label">{market.name}</Text>
                    <Text variant="caption" tone="muted">
                      {market.repo ?? market.url ?? market.path ?? market.source ?? ""}
                    </Text>
                  </div>
                  <div class="claude-code-row-actions">
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      disabled={state.busy}
                      onClick={() => void props.store.pluginCommand("marketplace-update", market.name)}
                    >
                      {t("claudeCode.plugins.update")}
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      disabled={state.busy}
                      onClick={() =>
                        props.onConfirm({
                          title: t("claudeCode.plugins.removeMarketplaceConfirm", { name: market.name }),
                          run: async () => {
                            await props.store.pluginCommand("marketplace-remove", market.name);
                          },
                        })
                      }
                    >
                      {t("claudeCode.plugins.removeMarketplace")}
                    </Button>
                  </div>
                </li>
              )}
            </For>
          </ul>
        </Show>
      </SettingsSection>
    </>
  );
}

function OutputStyleChoice(props: { store: ClaudeCodeStore }): JSX.Element {
  const { t } = useText();
  const state = props.store.state;
  const target = (): ClaudeSettingsScope => (state.project ? "local" : "user");
  const current = () => state.overview?.scopes.find((scope) => scope.scope === target())?.outputStyle ?? "";
  const names = () => {
    const styles = (state.overview?.outputStyles ?? []).map((style) => style.title ?? style.name);
    return [...new Set([...BUILT_IN_STYLES, ...styles, ...(current() ? [current()] : [])])];
  };
  return (
    <SettingsSection title={t("claudeCode.outputStyles.active")}>
      <div class="claude-code-form-row">
        <Field label={t("claudeCode.outputStyles.active")}>
          <NativeSelect
            size="sm"
            value={current()}
            disabled={state.busy}
            onChange={(event) => void props.store.setOutputStyle(target(), event.currentTarget.value || null)}
          >
            <option value="">{t("claudeCode.outputStyles.default")}</option>
            <For each={names()}>{(name) => <option value={name}>{name}</option>}</For>
          </NativeSelect>
        </Field>
        <ScopeBadge scope={target()} />
      </div>
    </SettingsSection>
  );
}

function FilesSection(props: {
  store: ClaudeCodeStore;
  kind: ClaudeFileKind;
  scopes: ClaudeSettingsScope[];
  onConfirm: (confirm: PendingConfirm) => void;
  onReplaceDraft: ReplaceDraft;
}): JSX.Element {
  const { t } = useText();
  const state = props.store.state;
  const files = (): ClaudeMarkdownFile[] =>
    (props.kind === "agent" ? state.overview?.agents : state.overview?.outputStyles) ?? [];
  const title = () => t(props.kind === "agent" ? "claudeCode.section.agents" : "claudeCode.section.outputStyles");
  const draft = () => (state.fileDraft?.kind === props.kind ? state.fileDraft : null);
  const openDraft = (next: FileDraft) =>
    props.onReplaceDraft(props.store.fileDirty(), () => props.store.setFileDraft(next));
  const startNew = () => {
    const name = props.kind === "agent" ? "my-agent" : "my-style";
    openDraft({
      kind: props.kind,
      original: null,
      scope: props.scopes.includes("project") ? "project" : "user",
      name,
      content: props.kind === "agent" ? agentTemplate(name) : outputStyleTemplate(name),
    });
  };
  return (
    <SettingsSection
      title={title()}
      actions={
        <Button type="button" size="sm" variant="outline" disabled={state.busy} onClick={startNew}>
          <Plus aria-hidden="true" />
          {t("claudeCode.files.new")}
        </Button>
      }
    >
      <Show when={draft()}>
        {(current) => (
          <form
            class="claude-code-form"
            onSubmit={(event) => {
              event.preventDefault();
              void props.store.saveFile();
            }}
          >
            <div class="claude-code-form-row">
              <ScopeSelect
                value={current().scope}
                scopes={props.scopes}
                disabled={state.busy}
                onChange={(scope) => props.store.patchFileDraft({ scope })}
              />
              <Field label={t("claudeCode.files.name")} description={t("claudeCode.files.nameHint")}>
                <Input
                  size="sm"
                  value={current().name}
                  maxlength={CLAUDE_SETTINGS_LIMITS.name}
                  spellcheck={false}
                  disabled={state.busy}
                  onValueChange={(value: string) => props.store.patchFileDraft({ name: value })}
                />
              </Field>
            </div>
            <Field label={t("claudeCode.files.content")}>
              <Textarea
                class="claude-code-editor"
                rows={14}
                value={current().content}
                spellcheck={false}
                disabled={state.busy}
                onValueChange={(value: string) => props.store.patchFileDraft({ content: value })}
              />
            </Field>
            <div class="claude-code-form-actions">
              <Button type="button" variant="outline" size="sm" onClick={() => props.store.setFileDraft(null)}>
                {t("common.cancel")}
              </Button>
              <Button
                type="submit"
                size="sm"
                loading={state.busy}
                loadingLabel={t("claudeCode.saving")}
                disabled={current().name.trim() === ""}
              >
                {t("claudeCode.save")}
              </Button>
            </div>
          </form>
        )}
      </Show>
      <Show when={files().length > 0} fallback={<Text tone="secondary">{t("claudeCode.empty")}</Text>}>
        <ul class="claude-code-list">
          <For each={files()}>
            {(file) => (
              <li class="claude-code-row">
                <div class="claude-code-row-main">
                  <div class="claude-code-row-title">
                    <ScopeBadge scope={file.scope} />
                    <Text variant="label">{file.title ?? file.name}</Text>
                    <Show when={file.model}>
                      <Badge variant="outline">{file.model}</Badge>
                    </Show>
                  </div>
                  <Show when={file.description}>
                    <Text variant="caption" tone="muted">
                      {file.description}
                    </Text>
                  </Show>
                </div>
                <div class="claude-code-row-actions">
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    disabled={state.busy}
                    onClick={() =>
                      openDraft({
                        kind: props.kind,
                        original: file,
                        scope: file.scope,
                        name: file.name,
                        content: file.content,
                      })
                    }
                  >
                    {t("claudeCode.edit")}
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    disabled={state.busy}
                    onClick={() =>
                      props.onConfirm({
                        title: t("claudeCode.files.deleteConfirm", { name: file.name }),
                        run: () => props.store.deleteFile(props.kind, file),
                      })
                    }
                  >
                    {t("claudeCode.delete")}
                  </Button>
                </div>
              </li>
            )}
          </For>
        </ul>
      </Show>
    </SettingsSection>
  );
}
