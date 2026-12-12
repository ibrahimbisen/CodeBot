import { type ExplorerScope, explorerScopeKey, LOCAL_SERVER_ID } from "@codebot/contracts/ipc";
import { ArrowLeft, ConfirmDialog, IconButton } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createMemo, createSignal, Match, Show, Switch, untrack } from "solid-js";
import { ChatChangesPanel } from "./ChatChangesPanel";
import { CheckpointsPanel } from "./CheckpointsPanel";
import { DiffViewer } from "./DiffViewer";
import { type ExplorerFileTarget, ExplorerTree } from "./ExplorerTree";
import { explorerDrafts } from "./explorer-drafts";
import type { ExplorerPort } from "./explorer-port";
import type { ExplorerDiffTarget } from "./explorer-types";
import { FilePanel } from "./FilePanel";
import { GitPanel } from "./GitPanel";

export type ExplorerView = "files" | "git";

type ExplorerContent = { type: "file"; file: ExplorerFileTarget } | { type: "diff"; target: ExplorerDiffTarget };

export interface ExplorerPaneProps {
  view: ExplorerView;
  serverId: string;
  scope: ExplorerScope;
  port?: ExplorerPort | undefined;
  canReveal?: boolean | undefined;
  chatSince?: number | null | undefined;
  resizer?: JSX.Element;
  onOpenLink: (url: string) => void;
}

export default function ExplorerPane(props: ExplorerPaneProps): JSX.Element {
  const { t } = useText();
  const git = () => props.view === "git";
  const draftKey = untrack(() => `${props.view}\n${props.serverId}\n${explorerScopeKey(props.scope)}`);
  const kept = explorerDrafts.get(draftKey);
  const [content, setContent] = createSignal<ExplorerContent | null>(
    kept ? { type: "file", file: { path: kept.path, name: kept.name } } : null,
  );
  const [pending, setPending] = createSignal<{ next: ExplorerContent | null } | null>(null);

  function request(next: ExplorerContent | null): void {
    if (explorerDrafts.has(draftKey)) setPending({ next });
    else setContent(next);
  }

  const activePath = createMemo(() => {
    const current = content();
    return current?.type === "file" ? current.file.path : null;
  });

  const back = (
    <IconButton variant="ghost" size="icon-xs" label={t("explorer.pane.backToList")} onClick={() => request(null)}>
      <ArrowLeft aria-hidden="true" />
    </IconButton>
  );

  const openDiff = (target: ExplorerDiffTarget) => request({ type: "diff", target });
  const openFile = (file: ExplorerFileTarget) => request({ type: "file", file });

  return (
    <aside
      id={git() ? "explorer-git-panel" : "explorer-panel"}
      class="browser-panel explorer-pane"
      aria-label={t(git() ? "explorer.pane.changesAndGit" : "explorer.pane.title")}
    >
      {props.resizer}
      <div class="explorer-pane-body">
        <div class="explorer-pane-view" hidden={content() !== null}>
          <Show
            when={git()}
            fallback={
              <ExplorerTree
                serverId={props.serverId}
                scope={props.scope}
                port={props.port}
                activePath={activePath()}
                canReveal={props.canReveal}
                onOpenFile={openFile}
              />
            }
          >
            <ChatChangesPanel
              serverId={props.serverId}
              scope={props.scope}
              port={props.port}
              since={props.chatSince ?? null}
              onOpenDiff={openDiff}
            />
            <Show when={props.serverId === LOCAL_SERVER_ID}>
              <CheckpointsPanel serverId={props.serverId} scope={props.scope} port={props.port} />
            </Show>
            <GitPanel
              serverId={props.serverId}
              scope={props.scope}
              port={props.port}
              onOpenDiff={openDiff}
              onOpenFile={openFile}
            />
          </Show>
        </div>
        <Show when={content()} keyed>
          {(current) => (
            <div class="explorer-pane-view explorer-pane-content">
              <Switch>
                <Match when={current.type === "file" && current}>
                  {(file) => (
                    <FilePanel
                      serverId={props.serverId}
                      scope={props.scope}
                      port={props.port}
                      path={file().file.path}
                      name={file().file.name}
                      canReveal={props.canReveal}
                      onOpenLink={props.onOpenLink}
                      draftKey={draftKey}
                      leading={back}
                    />
                  )}
                </Match>
                <Match when={current.type === "diff" && current}>
                  {(diff) => (
                    <DiffViewer
                      serverId={props.serverId}
                      scope={props.scope}
                      port={props.port}
                      target={diff().target}
                      onOpenFile={openFile}
                      leading={back}
                    />
                  )}
                </Match>
              </Switch>
            </div>
          )}
        </Show>
      </div>
      <ConfirmDialog
        open={pending() !== null}
        title={t("explorer.file.discardTitle")}
        description={t("explorer.file.discardDescription")}
        confirmLabel={t("explorer.file.discard")}
        onCancel={() => setPending(null)}
        onConfirm={() => {
          const next = pending();
          setPending(null);
          if (!next) return;
          explorerDrafts.delete(draftKey);
          setContent(next.next);
        }}
      />
    </aside>
  );
}
