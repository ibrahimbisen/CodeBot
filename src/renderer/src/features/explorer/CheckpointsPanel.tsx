import type { ExplorerCheckpoint, ExplorerCheckpointList, ExplorerScope } from "@codebot/contracts/ipc";
import { Badge, Button, ConfirmDialog, History, IconButton, RefreshCw, Spinner } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createSignal, For, Match, onCleanup, onSettled, Show, Switch, untrack } from "solid-js";
import { createMinuteClock } from "./explorer-clock";
import { gitTimeAgo } from "./explorer-git-graph";
import type { ExplorerPort } from "./explorer-port";
import { acquireExplorerSession } from "./explorer-session";
import { explorerCheckpointKindText } from "./explorer-text";

const RELOAD_MS = 1_000;

export interface CheckpointsPanelProps {
  serverId: string;
  scope: ExplorerScope;
  port?: ExplorerPort | undefined;
}

export function CheckpointsPanel(props: CheckpointsPanelProps): JSX.Element {
  const { t, format, errorMessage } = useText();
  const now = createMinuteClock();
  const acquired = untrack(() => acquireExplorerSession(props.serverId, props.scope, props.port));
  const session = acquired.session;
  onCleanup(acquired.release);
  const port = session.port;

  const [list, setList] = createSignal<ExplorerCheckpointList | null>(null);
  const [loadError, setLoadError] = createSignal<unknown>(null);
  const [target, setTarget] = createSignal<ExplorerCheckpoint | null>(null);
  const [restoreError, setRestoreError] = createSignal<string | undefined>();
  const [restoredCount, setRestoredCount] = createSignal<number | null>(null);
  let disposed = false;
  let run = 0;
  let timer: number | undefined;

  async function load(): Promise<void> {
    const mine = ++run;
    try {
      const next = await port.listCheckpoints(props.scope, props.serverId);
      if (disposed || mine !== run) return;
      setList(next);
      setLoadError(null);
    } catch (error) {
      if (disposed || mine !== run) return;
      setLoadError(error);
    }
  }

  function schedule(): void {
    if (timer !== undefined) window.clearTimeout(timer);
    timer = window.setTimeout(() => {
      timer = undefined;
      void load();
    }, RELOAD_MS);
  }

  onSettled(() => {
    void load();
    const stop = session.onChange(schedule);
    return () => stop();
  });
  onCleanup(() => {
    disposed = true;
    if (timer !== undefined) window.clearTimeout(timer);
  });

  const checkpoints = () => list()?.checkpoints ?? [];
  const at = (checkpoint: ExplorerCheckpoint) =>
    format.date(checkpoint.createdAt, { dateStyle: "medium", timeStyle: "medium" });

  const targetTime = () => {
    const checkpoint = target();
    return checkpoint ? at(checkpoint) : "";
  };

  async function restore(): Promise<void> {
    const checkpoint = target();
    if (!checkpoint) return;
    try {
      const result = await port.restoreCheckpoint({ scope: props.scope, id: checkpoint.id }, props.serverId);
      setRestoredCount(result.changedFiles);
      setTarget(null);
      setRestoreError(undefined);
      session.refreshGit();
      await load();
    } catch (error) {
      setRestoreError(errorMessage(error, t("explorer.checkpoints.restoreFailed")));
    }
  }

  return (
    <section
      class="explorer-git explorer-chat-changes explorer-checkpoints"
      aria-label={t("explorer.checkpoints.title")}
      hidden={list() !== null && list()?.state !== "ready"}
    >
      <header class="explorer-git-header">
        <History class="explorer-git-branch-icon" aria-hidden="true" />
        <span class="explorer-git-title">{t("explorer.checkpoints.title")}</span>
        <Show when={list()}>
          <Badge variant="secondary">{format.number(checkpoints().length)}</Badge>
        </Show>
        <span class="explorer-file-spacer" />
        <IconButton variant="ghost" size="icon-xs" label={t("explorer.tree.refresh")} onClick={() => void load()}>
          <RefreshCw aria-hidden="true" />
        </IconButton>
      </header>
      <Show when={restoredCount() !== null}>
        <p class="explorer-git-note">{t("explorer.checkpoints.restored", { count: restoredCount() ?? 0 })}</p>
      </Show>
      <Switch>
        <Match when={loadError() !== null && list() === null}>
          <div class="explorer-git-state">
            <History aria-hidden="true" />
            <p>{errorMessage(loadError(), t("explorer.checkpoints.loadFailed"))}</p>
            <Button variant="outline" size="sm" onClick={() => void load()}>
              {t("common.retry")}
            </Button>
          </div>
        </Match>
        <Match when={list() === null}>
          <div class="explorer-git-state">
            <Spinner />
          </div>
        </Match>
        <Match when={checkpoints().length === 0}>
          <div class="explorer-git-state">
            <History aria-hidden="true" />
            <p>{t("explorer.checkpoints.empty")}</p>
          </div>
        </Match>
        <Match when={true}>
          <div class="explorer-changes-scroll explorer-checkpoints-scroll">
            <ul class="explorer-checkpoints-list" aria-label={t("explorer.checkpoints.title")}>
              <For each={checkpoints()} keyed={(checkpoint) => checkpoint.id}>
                {(checkpoint) => (
                  <li class="explorer-checkpoints-row" data-kind={checkpoint().kind}>
                    <span class="explorer-git-name" title={at(checkpoint())}>
                      {t(explorerCheckpointKindText(checkpoint().kind))}
                    </span>
                    <span class="explorer-git-folder" title={at(checkpoint())}>
                      {gitTimeAgo(format.locale, checkpoint().createdAt, now())}
                    </span>
                    <Button
                      variant="ghost"
                      size="xs"
                      aria-label={t("explorer.checkpoints.restoreLabel", { time: at(checkpoint()) })}
                      onClick={() => {
                        setRestoreError(undefined);
                        setTarget(checkpoint());
                      }}
                    >
                      {t("explorer.checkpoints.restore")}
                    </Button>
                  </li>
                )}
              </For>
            </ul>
          </div>
        </Match>
      </Switch>
      <ConfirmDialog
        open={target() !== null}
        tone="default"
        title={t("explorer.checkpoints.restoreTitle")}
        description={t("explorer.checkpoints.restoreDescription", {
          time: targetTime(),
        })}
        confirmLabel={t("explorer.checkpoints.restoreConfirm")}
        error={restoreError()}
        onCancel={() => {
          setTarget(null);
          setRestoreError(undefined);
        }}
        onConfirm={restore}
      />
    </section>
  );
}
