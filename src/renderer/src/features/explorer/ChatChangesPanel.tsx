import { type ExplorerGitFile, type ExplorerScope, explorerGitChange } from "@codebot/contracts/ipc";
import { Badge, Button, FileDiff, SlidingTabs, Spinner } from "@codebot/ui";
import { createListVirtualizer } from "@codebot/ui/components/createListVirtualizer";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import {
  createEffect,
  createMemo,
  createSignal,
  For,
  Match,
  onCleanup,
  onSettled,
  Show,
  Switch,
  untrack,
} from "solid-js";
import { explorerGitLetter } from "./explorer-git-marks";
import { explorerIconUrl, loadExplorerIcons } from "./explorer-icons";
import type { ExplorerPort } from "./explorer-port";
import { acquireExplorerSession, explorerGitRepository } from "./explorer-session";
import { explorerGitChangeText } from "./explorer-text";
import type { ExplorerDiffTarget } from "./explorer-types";
import { GitActionsBar, type GitActionTarget } from "./GitActionsBar";

const STAT_CONCURRENCY = 8;
const STAT_LIMIT = 400;
const REFRESH_MS = 500;
const ROW_HEIGHT = 24;
const OVERSCAN = 10;

type ChangesMode = "chat" | "all";

export interface ChatChangesPanelProps {
  serverId: string;
  scope: ExplorerScope;
  port?: ExplorerPort | undefined;
  since: number | null;
  onOpenDiff: (target: ExplorerDiffTarget) => void;
}

interface ChangedFile {
  root: string;
  repository: string | undefined;
  file: ExplorerGitFile;
}

function nameOf(path: string, separator: string): string {
  const end = path.lastIndexOf(separator);
  return end === -1 ? path : path.slice(end + 1);
}

function folderOf(relativePath: string): string {
  const end = relativePath.lastIndexOf("/");
  return end === -1 ? "" : relativePath.slice(0, end);
}

function byPath(first: ChangedFile, second: ChangedFile): number {
  return first.file.relativePath.localeCompare(second.file.relativePath);
}

export function ChatChangesPanel(props: ChatChangesPanelProps): JSX.Element {
  const { t, format } = useText();
  const acquired = untrack(() => acquireExplorerSession(props.serverId, props.scope, props.port));
  const session = acquired.session;
  onCleanup(acquired.release);
  const port = session.port;
  onSettled(() => {
    session.start();
    void loadExplorerIcons();
  });

  const [chosenMode, setChosenMode] = createSignal<ChangesMode>("chat");
  const mode = (): ChangesMode => (props.since === null ? "all" : chosenMode());
  const [found, setFound] = createSignal<ChangedFile[]>([]);
  const [busy, setBusy] = createSignal(true);
  let disposed = false;
  let run = 0;
  let timer: number | undefined;
  onCleanup(() => {
    disposed = true;
    if (timer !== undefined) window.clearTimeout(timer);
  });

  const repositories = () =>
    session.state.roots.flatMap((root) => {
      const status = session.state.git[root.path];
      return status?.state === "ready"
        ? [{ root: root.path, repository: explorerGitRepository(status), files: status.files }]
        : [];
    });
  const gitAvailable = () => repositories().length > 0;
  const uncommitted = createMemo(() => {
    const list: ChangedFile[] = [];
    for (const repository of repositories())
      for (const file of repository.files)
        if (explorerGitChange(file) !== "ignored")
          list.push({ root: repository.root, repository: repository.repository, file });
    return list.sort(byPath);
  });

  async function scan(): Promise<void> {
    const mine = ++run;
    const candidates = uncommitted().filter((item) => !item.file.directory);
    const since = props.since;
    const limited = candidates.slice(0, STAT_LIMIT);
    const matched: ChangedFile[] = [];
    let next = 0;
    async function worker(): Promise<void> {
      while (next < limited.length) {
        const item = limited[next];
        next += 1;
        if (!item) return;
        if (explorerGitChange(item.file) === "deleted" || since === null) {
          matched.push(item);
          continue;
        }
        const entry = await port.stat({ scope: props.scope, path: item.file.path }, props.serverId).catch(() => null);
        if (entry && entry.modifiedAt >= since) matched.push(item);
      }
    }
    await Promise.all(Array.from({ length: Math.min(STAT_CONCURRENCY, limited.length) }, worker));
    if (disposed || mine !== run) return;
    setFound(matched.toSorted(byPath));
    setBusy(false);
  }

  function schedule(): void {
    if (timer !== undefined) window.clearTimeout(timer);
    timer = window.setTimeout(() => {
      timer = undefined;
      void scan();
    }, REFRESH_MS);
  }

  createEffect(
    () => ({ gitLoaded: session.state.gitLoaded, files: uncommitted(), since: props.since, mode: mode() }),
    ({ gitLoaded, mode: current }) => {
      if (!gitLoaded || current !== "chat") return;
      schedule();
    },
  );

  const shown = () => (mode() === "chat" ? found() : uncommitted());
  const actionTarget = createMemo((): GitActionTarget | null => {
    const items = shown();
    const first = items[0];
    if (!first) return null;
    const same = items.filter((item) => item.root === first.root && item.repository === first.repository);
    return {
      root: first.root,
      repository: first.repository,
      paths:
        mode() === "chat"
          ? same.flatMap((item) =>
              item.file.originalPath ? [item.file.path, item.file.originalPath] : [item.file.path],
            )
          : null,
      count: same.length,
      others: same.length < items.length,
    };
  });
  const waiting = () => session.state.status !== "ready" || !session.state.gitLoaded || (mode() === "chat" && busy());

  function open(item: ChangedFile): void {
    props.onOpenDiff({
      root: item.root,
      path: item.file.path,
      name: nameOf(item.file.path, session.state.separator),
      originalPath: item.file.originalPath,
      hash: null,
      change: explorerGitChange(item.file),
      label: null,
      repository: item.repository,
    });
  }

  function ChangeList(): JSX.Element {
    let scroller: HTMLDivElement | undefined;
    const virtualizer = createListVirtualizer({
      rows: createMemo(() => shown().map((item) => ({ key: item.file.path, size: ROW_HEIGHT }))),
      getScrollElement: () => scroller,
      scrollMargin: () => 0,
      pinnedIndex: () => -1,
      overscan: OVERSCAN,
    });
    const indexByPath = createMemo(() => new Map(shown().map((item, index) => [item.file.path, index])));
    return (
      <div
        ref={(element: HTMLDivElement) => {
          scroller = element;
        }}
        class="explorer-changes-scroll"
      >
        <ul
          class="explorer-changes-canvas"
          aria-label={t(mode() === "chat" ? "explorer.chat.title" : "explorer.git.changes")}
          style={{ height: `${virtualizer.totalSize()}px` }}
        >
          <For each={virtualizer.items()} keyed={(entry) => entry.key}>
            {(entry) => {
              const item = createMemo(() => shown()[indexByPath().get(String(entry().key)) ?? -1]);
              return (
                <Show when={item()}>
                  {(current) => (
                    <li class="explorer-changes-row" style={{ top: `${entry().start}px` }}>
                      <Button
                        variant="ghost"
                        class="explorer-git-row"
                        data-git={explorerGitChange(current().file)}
                        title={current().file.relativePath}
                        onClick={() => open(current())}
                      >
                        <img
                          class="explorer-row-icon"
                          src={explorerIconUrl({
                            name: nameOf(current().file.path, session.state.separator),
                            directory: current().file.directory,
                          })}
                          alt=""
                        />
                        <span class="explorer-git-name">{nameOf(current().file.path, session.state.separator)}</span>
                        <span class="explorer-git-folder">{folderOf(current().file.relativePath)}</span>
                        <span
                          class="explorer-git-letter"
                          data-git={explorerGitChange(current().file)}
                          title={t(explorerGitChangeText(explorerGitChange(current().file)))}
                        >
                          {explorerGitLetter(explorerGitChange(current().file))}
                        </span>
                      </Button>
                    </li>
                  )}
                </Show>
              );
            }}
          </For>
        </ul>
      </div>
    );
  }

  return (
    <section
      class="explorer-git explorer-chat-changes"
      aria-label={t("explorer.changes.title")}
      hidden={
        session.state.status === "error" ||
        (session.state.status === "ready" && session.state.gitLoaded && !gitAvailable())
      }
    >
      <header class="explorer-git-header">
        <FileDiff class="explorer-git-branch-icon" aria-hidden="true" />
        <span class="explorer-git-title">{t("explorer.changes.title")}</span>
        <Show when={!waiting()}>
          <Badge variant="secondary">{format.number(shown().length)}</Badge>
        </Show>
        <span class="explorer-file-spacer" />
        <Show when={props.since !== null}>
          <SlidingTabs.Root value={mode()} onChange={(value) => setChosenMode(value === "all" ? "all" : "chat")}>
            <SlidingTabs.List class="explorer-git-tabs" aria-label={t("explorer.changes.modeLabel")}>
              <SlidingTabs.Trigger value="chat">{t("explorer.changes.thisChat")}</SlidingTabs.Trigger>
              <SlidingTabs.Trigger value="all">{t("explorer.changes.all")}</SlidingTabs.Trigger>
            </SlidingTabs.List>
          </SlidingTabs.Root>
        </Show>
      </header>
      <GitActionsBar serverId={props.serverId} scope={props.scope} target={waiting() ? null : actionTarget()} />
      <Switch>
        <Match when={waiting()}>
          <div class="explorer-git-state">
            <Spinner />
          </div>
        </Match>
        <Match when={shown().length === 0}>
          <div class="explorer-git-state">
            <FileDiff aria-hidden="true" />
            <p>{t(mode() === "chat" ? "explorer.chat.empty" : "explorer.git.clean")}</p>
          </div>
        </Match>
        <Match when={true}>
          <Show when={mode() === "chat"}>
            <p class="explorer-git-note">{t("explorer.chat.note")}</p>
          </Show>
          <ChangeList />
        </Match>
      </Switch>
    </section>
  );
}
