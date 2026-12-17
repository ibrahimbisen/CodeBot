import {
  type AgentFolderBrowse,
  agentFolderName,
  HOST_FOLDER_NAME_LIMIT,
  typedHostFolder,
} from "@codebot/contracts/ipc";
import { ArrowUp, Button, Dialog, Folder, FolderPlus, HardDrive, IconButton, Input, X } from "@codebot/ui";
import { createEffect, createSignal, For, Show } from "solid-js";
import { useText } from "../../text";

export type HostFolderPickMode = "add" | "exclude" | "locate";

export interface HostFolderPick {
  mode: HostFolderPickMode;
  agentName: string;
  start: string | null;
  title?: string | undefined;
}

export function HostFolderPicker(props: {
  request: HostFolderPick | null;
  browse: (path: string | null) => Promise<AgentFolderBrowse>;
  create?: ((path: string, name: string) => Promise<AgentFolderBrowse>) | undefined;
  onDone: (path: string | null) => void;
}) {
  const { t, errorMessage } = useText();
  const [listing, setListing] = createSignal<AgentFolderBrowse | null>(null);
  const [loading, setLoading] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [typed, setTyped] = createSignal("");
  const [newName, setNewName] = createSignal<string | null>(null);
  let request = 0;

  function open(path: string | null, fallbackHome: boolean, opened?: (path: string) => void): void {
    const id = ++request;
    setLoading(true);
    setError(null);
    props
      .browse(path)
      .then((next) => {
        if (id !== request) return;
        setListing(next);
        setTyped(next.path);
        setNewName(null);
        setLoading(false);
        opened?.(next.path);
      })
      .catch((failure: unknown) => {
        if (id !== request) return;
        if (fallbackHome && path !== null) return open(null, false);
        setLoading(false);
        setError(errorMessage(failure, t("agentSettings.folders.browse.failed")));
      });
  }

  function createFolder(place: AgentFolderBrowse): void {
    const name = newName()?.trim();
    if (!name || !props.create || loading()) return;
    const id = ++request;
    setLoading(true);
    setError(null);
    props
      .create(place.path, name)
      .then((next) => {
        if (id !== request) return;
        setListing(next);
        setTyped(next.path);
        setNewName(null);
        setLoading(false);
      })
      .catch((failure: unknown) => {
        if (id !== request) return;
        setLoading(false);
        setError(errorMessage(failure, t("agentSettings.folders.browse.createFailed")));
      });
  }

  createEffect(
    () => props.request,
    (pick) => {
      setListing(null);
      setError(null);
      setTyped("");
      setNewName(null);
      if (pick) open(pick.start, true);
      else ++request;
    },
  );

  const title = () => {
    const pick = props.request;
    if (!pick) return "";
    if (pick.title) return pick.title;
    return pick.mode === "exclude"
      ? t("dialog.chooseAgentExclusion", { agent: pick.agentName })
      : t("dialog.chooseAgentFolder", { agent: pick.agentName });
  };
  const typedFolder = (place: AgentFolderBrowse) => typedHostFolder(typed(), place) ?? place.path;
  const choose = () => {
    const place = listing();
    if (!place) return;
    const target = typedFolder(place);
    if (target === place.path) props.onDone(place.path);
    else open(target, false, props.onDone);
  };
  const chooseLabel = () => {
    switch (props.request?.mode) {
      case "exclude":
        return t("agentSettings.folders.browse.exclude");
      case "locate":
        return t("agentSettings.folders.browse.locate");
      default:
        return t("agentSettings.folders.browse.add");
    }
  };

  return (
    <Dialog.Root
      open={props.request !== null}
      onOpenChange={(next) => {
        if (!next) props.onDone(null);
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="custom-provider-backdrop provider-more-backdrop">
          <Dialog.Content as="section" class="custom-provider-dialog provider-more-dialog host-folder-picker">
            <header class="provider-more-header">
              <Dialog.Title as="h2" class="provider-more-title">
                {title()}
              </Dialog.Title>
              <IconButton label={t("common.close")} variant="ghost" onClick={() => props.onDone(null)}>
                <X />
              </IconButton>
            </header>
            <Show when={listing()}>
              {(place) => (
                <>
                  <nav class="host-folder-picker-places" aria-label={t("agentSettings.folders.browse.places")}>
                    <Button variant="outline" size="xs" onClick={() => open(place().home, false)}>
                      <Folder aria-hidden="true" />
                      {t("agentSettings.folders.browse.home")}
                    </Button>
                    <For each={place().volumes} keyed={(volume) => volume.path}>
                      {(volume) => (
                        <Button variant="outline" size="xs" onClick={() => open(volume().path, false)}>
                          <HardDrive aria-hidden="true" />
                          {volume().name}
                        </Button>
                      )}
                    </For>
                  </nav>
                  <form
                    class="host-folder-picker-path"
                    onSubmit={(event) => {
                      event.preventDefault();
                      const target = typedFolder(place());
                      if (target !== place().path) open(target, false);
                    }}
                  >
                    <Input
                      size="sm"
                      value={typed()}
                      onValueChange={setTyped}
                      aria-label={t("agentSettings.folders.browse.path")}
                      autocomplete="off"
                      autocapitalize="off"
                      spellcheck={false}
                    />
                  </form>
                  <Show when={newName() !== null}>
                    <form
                      class="host-folder-picker-path host-folder-picker-create"
                      onSubmit={(event) => {
                        event.preventDefault();
                        createFolder(place());
                      }}
                    >
                      <Input
                        size="sm"
                        value={newName() ?? ""}
                        onValueChange={setNewName}
                        maxlength={HOST_FOLDER_NAME_LIMIT}
                        aria-label={t("agentSettings.folders.browse.newFolderName")}
                        placeholder={t("agentSettings.folders.browse.newFolderName")}
                        autocomplete="off"
                        spellcheck={false}
                      />
                      <Button type="submit" size="sm" disabled={loading() || !newName()?.trim()}>
                        {t("agentSettings.folders.browse.create")}
                      </Button>
                    </form>
                  </Show>
                </>
              )}
            </Show>
            <div class="provider-more-list" aria-busy={loading() ? "true" : "false"}>
              <Show when={listing()?.parentPath}>
                {(parent) => (
                  <Button variant="ghost" class="provider-more-row" onClick={() => open(parent(), false)}>
                    <ArrowUp aria-hidden="true" />
                    <span class="provider-picker-name">
                      {t("agentSettings.folders.browse.parent", { folder: agentFolderName(parent()) })}
                    </span>
                  </Button>
                )}
              </Show>
              <For each={listing()?.entries ?? []} keyed={(entry) => entry.path}>
                {(entry) => (
                  <Button variant="ghost" class="provider-more-row" onClick={() => open(entry().path, false)}>
                    <Folder aria-hidden="true" />
                    <span class="provider-picker-name">{entry().name}</span>
                  </Button>
                )}
              </For>
              <Show when={listing()?.entries.length === 0}>
                <p class="host-folder-picker-note">{t("agentSettings.folders.browse.empty")}</p>
              </Show>
              <Show when={listing()?.truncated && listing()}>
                {(place) => (
                  <p class="host-folder-picker-note">
                    {t("agentSettings.folders.browse.truncated", { count: place().entries.length })}
                  </p>
                )}
              </Show>
              <Show when={error()}>{(message) => <p class="host-folder-picker-note">{message()}</p>}</Show>
            </div>
            <footer class="host-folder-picker-footer">
              <Show when={props.create}>
                <Button
                  variant="ghost"
                  class="host-folder-picker-new"
                  disabled={!listing()}
                  aria-expanded={newName() === null ? "false" : "true"}
                  onClick={() => setNewName((name) => (name === null ? "" : null))}
                >
                  <FolderPlus aria-hidden="true" />
                  {t("agentSettings.folders.browse.newFolder")}
                </Button>
              </Show>
              <Button variant="ghost" onClick={() => props.onDone(null)}>
                {t("common.cancel")}
              </Button>
              <Button disabled={loading() || !listing()} onClick={choose}>
                {chooseLabel()}
              </Button>
            </footer>
          </Dialog.Content>
        </Dialog.Overlay>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
