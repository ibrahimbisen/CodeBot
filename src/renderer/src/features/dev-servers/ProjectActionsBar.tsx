import type { DevServer, ProjectScript } from "@codebot/contracts/ipc";
import {
  Button,
  ChevronDown,
  ChevronUp,
  ExternalLink,
  IconButton,
  Pencil,
  Play,
  RotateCcw,
  Server,
  Square,
  Trash2,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createEffect, createSignal, For, onSettled, Show } from "solid-js";
import { appPort } from "../../app-port";
import { terminalScope } from "../terminal/terminal-sessions";
import {
  connectDevServers,
  devServerLog,
  devServersIn,
  isRunning,
  loadProjectScripts,
  projectScriptsOf,
  removeDevServer,
  restartDevServer,
  runProjectScript,
  stopDevServer,
  unwatchDevServerLog,
  watchDevServerLog,
} from "./dev-servers-store";
import { ProjectScriptsDialog } from "./ProjectScriptsDialog";

type StatusKey = `panel.devServers.status.${DevServer["status"]}`;

function statusKey(status: DevServer["status"]): StatusKey {
  return `panel.devServers.status.${status}`;
}

export function ProjectActionsBar(props: { scope: string; folder: string }): JSX.Element {
  const { t, errorMessage } = useText();
  const [editing, setEditing] = createSignal(false);
  const [expanded, setExpanded] = createSignal<string | null>(null);
  const [error, setError] = createSignal<unknown>(null);
  const servers = () => devServersIn(props.folder);
  const scripts = () => projectScriptsOf(props.folder);
  const terminalOpen = () => terminalScope(props.scope)?.open === true;
  const visible = () => terminalOpen() || servers().length > 0 || scripts().scripts.length > 0;

  onSettled(() => {
    connectDevServers();
  });

  createEffect(
    () => props.folder,
    (folder) => {
      void loadProjectScripts(folder);
    },
  );

  const act = async (work: () => Promise<unknown>) => {
    setError(null);
    try {
      await work();
    } catch (failure) {
      setError(failure);
    }
  };

  const runScript = (script: ProjectScript) => act(() => runProjectScript(props.scope, props.folder, script));

  const toggleOutput = (server: DevServer) => {
    const current = expanded();
    if (current) unwatchDevServerLog(current);
    if (current === server.id) {
      setExpanded(null);
      return;
    }
    setExpanded(server.id);
    void act(() => watchDevServerLog(server.id));
  };

  return (
    <Show when={visible()}>
      <section class="project-actions" aria-label={t("panel.devServers.label")}>
        <div class="project-actions-bar">
          <div class="project-actions-scripts">
            <For each={scripts().scripts}>
              {(script) => (
                <Button
                  variant="ghost"
                  size="sm"
                  class="project-actions-script"
                  title={script.command}
                  aria-label={t("panel.devServers.runScript", { name: script.name })}
                  onClick={() => void runScript(script)}
                >
                  <Play aria-hidden="true" />
                  {script.name}
                </Button>
              )}
            </For>
            <Show
              when={scripts().scripts.length > 0}
              fallback={
                <Button variant="ghost" size="sm" onClick={() => setEditing(true)}>
                  <Pencil aria-hidden="true" />
                  {t("panel.devServers.addScripts")}
                </Button>
              }
            >
              <IconButton
                label={t("panel.devServers.editScripts")}
                size="icon-xs"
                variant="ghost"
                onClick={() => setEditing(true)}
              >
                <Pencil />
              </IconButton>
            </Show>
          </div>
          <div class="project-actions-servers">
            <For each={servers()}>
              {(server) => (
                <div class="project-actions-server" data-status={server.status}>
                  <span class="project-actions-dot" aria-hidden="true" />
                  <Button
                    variant="ghost"
                    size="sm"
                    class="project-actions-server-name"
                    title={t(server.agentId ? "panel.devServers.serverTitleAgent" : "panel.devServers.serverTitle", {
                      command: server.command,
                      status: t(statusKey(server.status)),
                    })}
                    aria-expanded={expanded() === server.id ? "true" : "false"}
                    aria-label={t("panel.devServers.showOutput", { name: server.name })}
                    onClick={() => toggleOutput(server)}
                  >
                    <Server aria-hidden="true" />
                    {server.name}
                    <Show when={expanded() === server.id} fallback={<ChevronDown aria-hidden="true" />}>
                      <ChevronUp aria-hidden="true" />
                    </Show>
                  </Button>
                  <For each={server.ports}>
                    {(port) => {
                      const url = `http://localhost:${port}`;
                      return (
                        <Button
                          variant="ghost"
                          size="sm"
                          class="project-actions-port"
                          aria-label={t("panel.devServers.open", { url })}
                          onClick={() => void act(() => appPort().openUrl(url))}
                        >
                          <ExternalLink aria-hidden="true" />:{port}
                        </Button>
                      );
                    }}
                  </For>
                </div>
              )}
            </For>
          </div>
        </div>
        <Show when={servers().find((server) => server.id === expanded())}>
          {(server) => (
            <div class="project-actions-output">
              <header class="project-actions-output-bar">
                <span class="project-actions-output-title" title={server().cwd}>
                  {server().command}
                </span>
                <span class="project-actions-output-status">{t(statusKey(server().status))}</span>
                <IconButton
                  label={t("panel.devServers.restart")}
                  size="icon-xs"
                  variant="ghost"
                  onClick={() => void act(() => restartDevServer(server().id))}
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
                        setExpanded(null);
                        void act(() => removeDevServer(id));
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
                    onClick={() => void act(() => stopDevServer(server().id))}
                  >
                    <Square />
                  </IconButton>
                </Show>
                <IconButton
                  label={t("panel.devServers.hideOutput")}
                  size="icon-xs"
                  variant="ghost"
                  onClick={() => toggleOutput(server())}
                >
                  <ChevronUp />
                </IconButton>
              </header>
              <DevServerOutput id={server().id} empty={t("panel.devServers.noOutput")} />
            </div>
          )}
        </Show>
        <Show when={error()}>
          <p class="project-actions-error" role="alert">
            {errorMessage(error(), t("panel.devServers.failed"))}
          </p>
        </Show>
        <Show when={editing()}>
          <ProjectScriptsDialog folder={props.folder} scripts={scripts()} onClose={() => setEditing(false)} />
        </Show>
      </section>
    </Show>
  );
}

function DevServerOutput(props: { id: string; empty: string }): JSX.Element {
  let view: HTMLPreElement | undefined;
  let pinned = true;
  const text = () => devServerLog(props.id);
  createEffect(text, () => {
    if (view && pinned) view.scrollTop = view.scrollHeight;
  });
  return (
    <pre
      ref={view}
      class="project-actions-log"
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
