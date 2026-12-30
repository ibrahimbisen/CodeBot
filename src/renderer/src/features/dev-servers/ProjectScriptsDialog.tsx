import { DEV_SERVER_LIMITS, type ProjectScript, type ProjectScripts } from "@codebot/contracts/ipc";
import {
  Alert,
  AlertDescription,
  Button,
  ConfirmDialog,
  Dialog,
  Heading,
  IconButton,
  Input,
  Plus,
  SquareTerminal,
  SwitchField,
  Text,
  Trash2,
  X,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createSignal, createStore, For, Show, untrack } from "solid-js";
import { saveProjectScripts } from "./dev-servers-store";

interface ScriptDraft {
  key: string;
  id: string;
  name: string;
  command: string;
  server: boolean;
}

interface ScriptsDraft {
  rows: ScriptDraft[];
  setupKey: string | null;
  runSetupOnNewChat: boolean;
}

function draftOf(value: ProjectScripts): ScriptsDraft {
  const rows = value.scripts.map((script) => ({
    key: crypto.randomUUID(),
    id: script.id,
    name: script.name,
    command: script.command,
    server: script.runAs === "server",
  }));
  const setup = rows.find((row) => row.id === value.setupScriptId);
  return { rows, setupKey: setup?.key ?? null, runSetupOnNewChat: value.runSetupOnNewChat };
}

function slug(name: string): string {
  const value = name
    .toLowerCase()
    .replace(/[^a-z0-9]+/gu, "-")
    .replace(/^-+|-+$/gu, "")
    .slice(0, DEV_SERVER_LIMITS.scriptId);
  return value === "" ? "script" : value;
}

function isHalfFilled(row: ScriptDraft): boolean {
  return (row.name.trim() === "") !== (row.command.trim() === "");
}

function wasCleared(row: ScriptDraft): boolean {
  return row.id !== "" && row.name.trim() === "" && row.command.trim() === "";
}

function scriptsOf(draft: ScriptsDraft): ProjectScripts {
  const kept = draft.rows.filter((row) => row.name.trim() !== "" && row.command.trim() !== "");
  const taken = new Set(kept.map((row) => row.id).filter((id) => id !== ""));
  const ids = new Map<string, string>();
  for (const row of kept) {
    if (row.id !== "") {
      ids.set(row.key, row.id);
      continue;
    }
    const base = slug(row.name);
    let id = base;
    for (let number = 2; taken.has(id); number++) id = `${base}-${number}`;
    taken.add(id);
    ids.set(row.key, id);
  }
  const scripts: ProjectScript[] = kept.map((row) => ({
    id: ids.get(row.key) ?? row.id,
    name: row.name.trim(),
    command: row.command.trim(),
    runAs: row.server ? "server" : "terminal",
  }));
  const setupId = draft.setupKey ? (ids.get(draft.setupKey) ?? null) : null;
  return { scripts, setupScriptId: setupId, runSetupOnNewChat: setupId !== null && draft.runSetupOnNewChat };
}

export function ProjectScriptsDialog(props: {
  scope: string;
  folder: string;
  scripts: ProjectScripts;
  onClose: () => void;
}): JSX.Element {
  const { t, errorMessage } = useText();
  const [draft, setDraft] = createStore<ScriptsDraft>(draftOf(props.scripts));
  const [saving, setSaving] = createSignal(false);
  const [error, setError] = createSignal<unknown>(null);
  const [incomplete, setIncomplete] = createSignal(false);
  const [discarding, setDiscarding] = createSignal(false);
  const opened = untrack(() => JSON.stringify(draft));

  const requestClose = () => {
    if (saving()) return;
    if (JSON.stringify(draft) === opened) props.onClose();
    else setDiscarding(true);
  };

  const addRow = () =>
    setDraft((state) => {
      state.rows.push({ key: crypto.randomUUID(), id: "", name: "", command: "", server: false });
    });

  const save = async () => {
    const missing = draft.rows.some((row) => isHalfFilled(row) || wasCleared(row));
    setIncomplete(missing);
    if (missing) return;
    setSaving(true);
    setError(null);
    try {
      await saveProjectScripts(props.scope, props.folder, scriptsOf(draft));
      props.onClose();
    } catch (failure) {
      setError(failure);
    } finally {
      setSaving(false);
    }
  };

  return (
    <Dialog.Root open onOpenChange={(next) => !next && requestClose()}>
      <Dialog.Portal>
        <Dialog.Overlay class="custom-provider-backdrop">
          <Dialog.Content as="section" class="custom-provider-dialog project-scripts-dialog">
            <Dialog.Title class="sr-only">{t("panel.projectScripts.title")}</Dialog.Title>
            <header class="custom-provider-header">
              <span class="custom-provider-mark" aria-hidden="true">
                <SquareTerminal />
              </span>
              <div>
                <Heading as="h2" size="md">
                  {t("panel.projectScripts.title")}
                </Heading>
                <Text tone="secondary" variant="caption">
                  {t("panel.projectScripts.subtitle", { file: ".codebot/actions.json" })}
                </Text>
              </div>
              <IconButton
                class="custom-provider-close"
                label={t("common.close")}
                variant="ghost"
                disabled={saving()}
                onClick={requestClose}
              >
                <X />
              </IconButton>
            </header>
            <form
              class="custom-provider-body"
              onSubmit={(event) => {
                event.preventDefault();
                void save();
              }}
            >
              <div class="custom-provider-form project-scripts-form">
                <Show when={draft.rows.length === 0}>
                  <Text tone="secondary">{t("panel.projectScripts.empty")}</Text>
                </Show>
                <For each={draft.rows}>
                  {(row) => (
                    <div class="project-scripts-row">
                      <Input
                        class="project-scripts-name"
                        value={row.name}
                        placeholder={t("panel.projectScripts.name")}
                        aria-label={t("panel.projectScripts.name")}
                        maxlength={DEV_SERVER_LIMITS.scriptName}
                        disabled={saving()}
                        onValueChange={(value: string) =>
                          setDraft((state) => {
                            const target = state.rows.find((entry) => entry.key === row.key);
                            if (target) target.name = value;
                          })
                        }
                      />
                      <Input
                        class="project-scripts-command"
                        value={row.command}
                        placeholder={t("panel.projectScripts.command")}
                        aria-label={t("panel.projectScripts.command")}
                        maxlength={DEV_SERVER_LIMITS.command}
                        autocomplete="off"
                        spellcheck={false}
                        disabled={saving()}
                        onValueChange={(value: string) =>
                          setDraft((state) => {
                            const target = state.rows.find((entry) => entry.key === row.key);
                            if (target) target.command = value;
                          })
                        }
                      />
                      <Button
                        type="button"
                        size="sm"
                        variant={row.server ? "default" : "outline"}
                        aria-pressed={row.server ? "true" : "false"}
                        disabled={saving()}
                        onClick={() =>
                          setDraft((state) => {
                            const target = state.rows.find((entry) => entry.key === row.key);
                            if (target) target.server = !target.server;
                          })
                        }
                      >
                        {t("panel.projectScripts.server")}
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant={draft.setupKey === row.key ? "default" : "outline"}
                        aria-pressed={draft.setupKey === row.key ? "true" : "false"}
                        disabled={saving()}
                        onClick={() =>
                          setDraft((state) => {
                            state.setupKey = state.setupKey === row.key ? null : row.key;
                          })
                        }
                      >
                        {t("panel.projectScripts.setup")}
                      </Button>
                      <IconButton
                        label={t("panel.projectScripts.remove")}
                        size="icon-sm"
                        variant="ghost"
                        disabled={saving()}
                        onClick={() =>
                          setDraft((state) => {
                            state.rows = state.rows.filter((entry) => entry.key !== row.key);
                            if (state.setupKey === row.key) state.setupKey = null;
                          })
                        }
                      >
                        <Trash2 />
                      </IconButton>
                    </div>
                  )}
                </For>
                <div>
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    disabled={saving() || draft.rows.length >= DEV_SERVER_LIMITS.scripts}
                    onClick={addRow}
                  >
                    <Plus aria-hidden="true" />
                    {t("panel.projectScripts.add")}
                  </Button>
                </div>
                <SwitchField
                  label={t("panel.projectScripts.runSetup")}
                  description={t("panel.projectScripts.runSetupDescription")}
                  checked={draft.runSetupOnNewChat && draft.setupKey !== null}
                  disabled={saving() || draft.setupKey === null}
                  onChange={(checked: boolean) =>
                    setDraft((state) => {
                      state.runSetupOnNewChat = checked;
                    })
                  }
                />
              </div>
              <Show when={incomplete()}>
                <Alert tone="danger">
                  <AlertDescription>{t("panel.projectScripts.incomplete")}</AlertDescription>
                </Alert>
              </Show>
              <Show when={error()}>
                <Alert tone="danger">
                  <AlertDescription>{errorMessage(error(), t("panel.projectScripts.failed"))}</AlertDescription>
                </Alert>
              </Show>
              <footer class="custom-provider-actions">
                <Button type="button" variant="outline" disabled={saving()} onClick={props.onClose}>
                  {t("common.cancel")}
                </Button>
                <Button
                  type="submit"
                  variant="default"
                  loading={saving()}
                  loadingLabel={t("panel.projectScripts.saving")}
                >
                  {t("panel.projectScripts.save")}
                </Button>
              </footer>
            </form>
            <ConfirmDialog
              open={discarding()}
              title={t("common.discardTitle")}
              description={t("common.discardDescription")}
              confirmLabel={t("common.discardConfirm")}
              onCancel={() => setDiscarding(false)}
              onConfirm={props.onClose}
            />
          </Dialog.Content>
        </Dialog.Overlay>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
