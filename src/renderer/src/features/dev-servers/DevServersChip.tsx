import type { DevServer, ProjectScript } from "@codebot/contracts/ipc";
import { DEV_SERVER_LIMITS } from "@codebot/contracts/ipc";
import {
  Button,
  ChevronDown,
  ChevronUp,
  ExternalLink,
  IconButton,
  Input,
  Pencil,
  Play,
  Plus,
  Popover,
  RotateCcw,
  Square,
  Trash2,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createEffect, createSignal, For, onCleanup, Show, untrack } from "solid-js";
import { appPort } from "../../app-port";
import { serverOfScope, terminalScope } from "../terminal/terminal-sessions";
import {
  devServerLog,
  devServersIn,
  devServerUrl,
  followDevServers,
  isRunning,
  loadProjectScripts,
  projectScriptsOf,
  removeDevServer,
  restartDevServer,
  runProjectScript,
  setDevServerPath,
  stopDevServer,
  unwatchDevServerLog,
  watchDevServerLog,
} from "./dev-servers-store";
import { ProjectScriptsDialog } from "./ProjectScriptsDialog";

const STATUS_TEXT = {
  starting: "panel.devServers.status.starting",
  running: "panel.devServers.status.running",
  exited: "panel.devServers.status.exited",
  failed: "panel.devServers.status.failed",
  stopped: "panel.devServers.status.stopped",
} as const satisfies Record<DevServer["status"], string>;

function statusKey(status: DevServer["status"]) {
  return STATUS_TEXT[status];
}

const STATUS_ORDER: Record<DevServer["status"], number> = {
  running: 0,
  starting: 1,
  failed: 2,
  exited: 3,
  stopped: 4,
};

/** The chip shows the server that matters most: a running one first, then a starting one. */
function primaryServer(servers: readonly DevServer[]): DevServer | undefined {
  return [...servers].sort((a, b) => STATUS_ORDER[a.status] - STATUS_ORDER[b.status])[0];
}

/**
 * A chip in the chat header for the dev servers and the scripts of the project.
 * It shows only when a server is in the list, the project has scripts, or the terminal is open.
 */
export function DevServersChip(props: {
  scope: string;
  folder: string;
  agentId?: string | undefined;
  onOpenPage?: ((server: DevServer, port: number) => Promise<void>) | undefined;
}): JSX.Element {
  const { t, errorMessage } = useText();
  const [open, setOpen] = createSignal(false);
  const [editing, setEditing] = createSignal(false);
  const [expanded, setExpanded] = createSignal<string | null>(null);
  const [error, setError] = createSignal<unknown>(null);
  const serverId = () => serverOfScope(props.scope);
  const servers = () => devServersIn(serverId(), props.folder, props.agentId);
  const scripts = () => projectScriptsOf(serverId(), props.folder);
  const terminalOpen = () => terminalScope(props.scope)?.open === true;
  const visible = () => servers().length > 0 || scripts().scripts.length > 0 || terminalOpen();
  const primary = () => primaryServer(servers());
  const others = () => Math.max(0, servers().length - 1);

  createEffect(serverId, (id) => followDevServers(id, () => untrack(open)));

  createEffect(
    () => ({ id: serverId(), folder: props.folder }),
    ({ id, folder }) => {
      void loadProjectScripts(id, folder);
    },
  );

  const openPage = (server: DevServer, port: number) =>
    props.onOpenPage ? props.onOpenPage(server, port) : appPort().openUrl(devServerUrl(server, port));

  const act = async (work: () => Promise<unknown>) => {
    setError(null);
    try {
      await work();
    } catch (failure) {
      setError(failure);
    }
  };

  const closeOutput = () => {
    const current = expanded();
    if (current) unwatchDevServerLog(serverId(), current);
    setExpanded(null);
  };

  onCleanup(() => untrack(closeOutput));

  const changeOpen = (next: boolean) => {
    setOpen(next);
    if (!next) {
      closeOutput();
      setError(null);
    }
  };

  const toggleOutput = (server: DevServer) => {
    const current = expanded();
    closeOutput();
    if (current === server.id) return;
    setExpanded(server.id);
    void act(() => watchDevServerLog(serverId(), server.id));
  };

  const runScript = (script: ProjectScript) => act(() => runProjectScript(props.scope, props.folder, script));

  const editScripts = () => {
    changeOpen(false);
    setEditing(true);
  };

  const chipLabel = () => {
    const server = primary();
    if (!server) return t("panel.devServers.label");
    return t("panel.devServers.chipLabel", { name: server.name, status: t(statusKey(server.status)) });
  };

  return (
    <>
      <Show when={visible()}>
        <Popover.Root open={open()} onOpenChange={changeOpen} placement="bottom-end" gutter={6}>
          <Popover.Trigger
            class="dev-server-chip no-drag"
            data-status={primary()?.status}
            aria-label={chipLabel()}
            title={chipLabel()}
          >
            <Show
              when={primary()}
              fallback={
                <>
                  <Play aria-hidden="true" class="dev-server-chip-icon" />
                  <span class="dev-server-chip-name">{t("panel.devServers.scripts")}</span>
                </>
              }
            >
              {(server) => (
                <>
                  <span class="dev-server-dot" data-status={server().status} aria-hidden="true" />
                  <span class="dev-server-chip-name">{server().name}</span>
                  <Show when={server().ports[0]}>{(port) => <span class="dev-server-chip-port">:{port()}</span>}</Show>
                  <Show when={others() > 0}>
                    <span class="dev-server-chip-more">+{others()}</span>
                  </Show>
                </>
              )}
            </Show>
            <ChevronDown aria-hidden="true" class="dev-server-chip-caret" />
          </Popover.Trigger>
          <Popover.Portal>
            <Popover.Content class="ui-popover-menu-surface dev-servers-popover" tabindex={-1}>
              <Show when={servers().length > 0}>
                <Popover.Title class="dev-servers-heading">{t("panel.devServers.servers")}</Popover.Title>
                <ul class="dev-servers-list">
                  <For each={servers()} keyed={(server) => server.id}>
                    {(server) => (
                      <li class="dev-servers-item">
                        <div class="dev-servers-row">
                          <span class="dev-server-dot" data-status={server().status} aria-hidden="true" />
                          <div
                            class="dev-servers-text"
                            title={t(
                              server().agentId ? "panel.devServers.serverTitleAgent" : "panel.devServers.serverTitle",
                              { command: server().command, status: t(statusKey(server().status)) },
                            )}
                          >
                            <span class="dev-servers-name">{server().name}</span>
                            <span class="dev-servers-status">
                              {t(statusKey(server().status))}
                              <Show when={server().path}>
                                {(path) => <span class="dev-servers-page"> · {path()}</span>}
                              </Show>
                              <Show
                                when={
                                  server().agentId && (server().status === "running" || server().status === "starting")
                                }
                              >
                                <span class="dev-servers-page"> · {t("panel.devServers.keepsAgentLoaded")}</span>
                              </Show>
                            </span>
                          </div>
                          <For each={server().ports}>
                            {(port) => (
                              <Button
                                variant="ghost"
                                size="sm"
                                class="dev-servers-port"
                                aria-label={t("panel.devServers.open", { url: devServerUrl(server(), port) })}
                                title={t("panel.devServers.open", { url: devServerUrl(server(), port) })}
                                onClick={() => void act(() => openPage(server(), port))}
                              >
                                :{port}
                                <ExternalLink aria-hidden="true" />
                              </Button>
                            )}
                          </For>
                          <div class="dev-servers-actions">
                            <IconButton
                              label={
                                expanded() === server().id
                                  ? t("panel.devServers.hideOutput")
                                  : t("panel.devServers.showOutput", { name: server().name })
                              }
                              size="icon-xs"
                              variant="ghost"
                              aria-expanded={expanded() === server().id ? "true" : "false"}
                              onClick={() => toggleOutput(server())}
                            >
                              <Show when={expanded() === server().id} fallback={<ChevronDown />}>
                                <ChevronUp />
                              </Show>
                            </IconButton>
                            <IconButton
                              label={t("panel.devServers.restart")}
                              size="icon-xs"
                              variant="ghost"
                              onClick={() => void act(() => restartDevServer(serverId(), server().id))}
                            >
                              <RotateCcw />
                            </IconButton>
                            <Show
                              when={isRunning(server())}
                              fallback={
                                <IconButton
                                  label={t("panel.devServers.remove")}
                                  size="icon-xs"
                                  variant="ghost"
                                  onClick={() => {
                                    const id = server().id;
                                    if (expanded() === id) closeOutput();
                                    void act(() => removeDevServer(serverId(), id));
                                  }}
                                >
                                  <Trash2 />
                                </IconButton>
                              }
                            >
                              <IconButton
                                label={t("panel.devServers.stop")}
                                size="icon-xs"
                                variant="ghost"
                                onClick={() => void act(() => stopDevServer(serverId(), server().id))}
                              >
                                <Square />
                              </IconButton>
                            </Show>
                          </div>
                        </div>
                        <Show when={expanded() === server().id}>
                          <DevServerPagePath
                            server={server()}
                            onSave={(path) => act(() => setDevServerPath(serverId(), server().id, path))}
                          />
                          <DevServerOutput
                            serverId={serverId()}
                            id={server().id}
                            empty={t("panel.devServers.noOutput")}
                          />
                        </Show>
                      </li>
                    )}
                  </For>
                </ul>
              </Show>
              <div class="dev-servers-heading">{t("panel.devServers.scripts")}</div>
              <ul class="dev-servers-list">
                <For each={scripts().scripts} keyed={(script) => script.id}>
                  {(script) => (
                    <li>
                      <Button
                        variant="ghost"
                        size="sm"
                        class="dev-servers-script"
                        title={script().command}
                        aria-label={t("panel.devServers.runScript", { name: script().name })}
                        onClick={() => void runScript(script())}
                      >
                        <Play aria-hidden="true" />
                        <span class="dev-servers-script-name">{script().name}</span>
                        <span class="dev-servers-script-command">{script().command}</span>
                      </Button>
                    </li>
                  )}
                </For>
                <li>
                  <Button variant="ghost" size="sm" class="dev-servers-script dev-servers-edit" onClick={editScripts}>
                    <Show when={scripts().scripts.length > 0} fallback={<Plus aria-hidden="true" />}>
                      <Pencil aria-hidden="true" />
                    </Show>
                    <span class="dev-servers-script-name">
                      {t(scripts().scripts.length > 0 ? "panel.devServers.editScripts" : "panel.devServers.addScripts")}
                    </span>
                  </Button>
                </li>
              </ul>
              <Show when={error()}>
                <p class="dev-servers-error" role="alert">
                  {errorMessage(error(), t("panel.devServers.failed"))}
                </p>
              </Show>
            </Popover.Content>
          </Popover.Portal>
        </Popover.Root>
      </Show>
      <Show when={editing()}>
        <ProjectScriptsDialog
          scope={props.scope}
          folder={props.folder}
          scripts={scripts()}
          onClose={() => setEditing(false)}
        />
      </Show>
    </>
  );
}

function DevServerPagePath(props: { server: DevServer; onSave: (path: string) => Promise<void> }): JSX.Element {
  const { t } = useText();
  const [draft, setDraft] = createSignal(props.server.path ?? "");
  const changed = () => draft().trim() !== (props.server.path ?? "");
  const save = () => {
    if (changed()) void props.onSave(draft().trim());
  };
  return (
    <form
      class="dev-servers-page-form"
      onSubmit={(event) => {
        event.preventDefault();
        save();
      }}
    >
      <label class="dev-servers-page-label" for={`dev-server-page-${props.server.id}`}>
        {t("panel.devServers.pagePath")}
      </label>
      <Input
        id={`dev-server-page-${props.server.id}`}
        class="dev-servers-page-input"
        value={draft()}
        placeholder="/"
        maxlength={DEV_SERVER_LIMITS.pagePath}
        autocomplete="off"
        spellcheck={false}
        onValueChange={(value: string) => setDraft(value)}
      />
      <Button type="submit" variant="ghost" size="sm" disabled={!changed()}>
        {t("panel.devServers.savePagePath")}
      </Button>
    </form>
  );
}

function DevServerOutput(props: { serverId: string; id: string; empty: string }): JSX.Element {
  let view: HTMLPreElement | undefined;
  let pinned = true;
  const text = () => devServerLog(props.serverId, props.id);
  createEffect(text, () => {
    if (view && pinned) view.scrollTop = view.scrollHeight;
  });
  return (
    <pre
      ref={view}
      class="dev-servers-log"
      tabindex={0}
      onScroll={(event) => {
        const target = event.currentTarget;
        pinned = target.scrollHeight - target.scrollTop - target.clientHeight < 24;
      }}
    >
      {text() || props.empty}
    </pre>
  );
}
