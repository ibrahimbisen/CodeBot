import {
  EXPLORER_LIMITS,
  type ExplorerGitChange,
  type ExplorerGitCommit,
  type ExplorerGitCommitFile,
  type ExplorerGitStatus,
  type ExplorerRoot,
  type ExplorerScope,
} from "@codebot/contracts/ipc";
import {
  ArrowDown,
  ArrowUp,
  Badge,
  Button,
  GitBranch,
  IconButton,
  NativeSelect,
  RefreshCw,
  SlidingTabs,
  Spinner,
  Tag,
} from "@codebot/ui";
import { createListVirtualizer } from "@codebot/ui/components/createListVirtualizer";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import {
  createEffect,
  createMemo,
  createSignal,
  createStore,
  For,
  Match,
  onCleanup,
  onSettled,
  Show,
  Switch,
  untrack,
} from "solid-js";
import { createMinuteClock } from "./explorer-clock";
import {
  type GitGraphRow,
  type GitRefLabel,
  gitRefLabels,
  gitRemoteNames,
  gitTimeAgo,
  layoutGitGraph,
} from "./explorer-git-graph";
import { explorerGitLetter } from "./explorer-git-marks";
import { explorerIconUrl, loadExplorerIcons } from "./explorer-icons";
import type { ExplorerPort } from "./explorer-port";
import { acquireExplorerSession, explorerGitRepository } from "./explorer-session";
import { explorerGitChangeText } from "./explorer-text";
import type { ExplorerDiffTarget } from "./explorer-types";

const LOG_PAGE = 100;
const LOG_REFRESH_MS = 600;
const COMMIT_ROW = 40;
const DETAIL_ROW = 24;
const LANE_WIDTH = 12;
const MAX_LANES = 8;
const NODE_RADIUS = 3.5;
const HEAD_RADIUS = 4.5;
const OVERSCAN = 8;
/** Automatic fetches wait this long after the last fetch of the same repository. The button always fetches. */
const FETCH_ON_FOCUS_MS = 60_000;
const FETCH_ON_OPEN_MS = 10_000;
/** Last fetch time per repository, shared by all panels, so reopening the panel does not fetch again at once. */
const lastFetches = new Map<string, number>();

export interface GitPanelProps {
  serverId: string;
  scope: ExplorerScope;
  port?: ExplorerPort | undefined;
  onOpenDiff: (target: ExplorerDiffTarget) => void;
  onOpenFile: (file: { path: string; name: string }) => void;
}

interface LogState {
  state: "loading" | "ready" | "not-repository" | "git-missing" | "error";
  error: unknown;
  commits: ExplorerGitCommit[];
  more: boolean;
  loadingMore: boolean;
  allBranches: boolean;
  narrowed: boolean;
}

interface GitOption {
  root: string;
  repository: string | null;
  label: string;
}

interface CommitFilesState {
  loading: boolean;
  error: unknown;
  files: ExplorerGitCommitFile[];
  truncated: boolean;
}

type GraphItem =
  | { type: "commit"; key: string; index: number }
  | { type: "file"; key: string; index: number; file: ExplorerGitCommitFile }
  | { type: "note"; key: string; index: number; state: "loading" | "error" | "empty" };

function nameOf(path: string, separator: string): string {
  const end = path.lastIndexOf(separator);
  return end === -1 ? path : path.slice(end + 1);
}

function folderOf(relativePath: string): string {
  const end = relativePath.lastIndexOf("/");
  return end === -1 ? "" : relativePath.slice(0, end);
}

function laneX(lane: number): number {
  return LANE_WIDTH / 2 + lane * LANE_WIDTH;
}

function curve(fromX: number, fromY: number, toX: number, toY: number): string {
  if (fromX === toX) return `M${fromX} ${fromY}V${toY}`;
  const middle = (fromY + toY) / 2;
  return `M${fromX} ${fromY}C${fromX} ${middle} ${toX} ${middle} ${toX} ${toY}`;
}

function GraphCell(props: {
  row: GitGraphRow | undefined;
  lanes: number;
  height: number;
  node: boolean;
  head: boolean;
}): JSX.Element {
  const middle = () => props.height / 2;
  const paths = () => {
    const row = props.row;
    if (!row) return [];
    if (!props.node)
      return row.below.map((lane) => ({
        color: lane.color,
        d: curve(laneX(lane.lane), 0, laneX(lane.lane), props.height),
      }));
    return row.lines.map((line) => {
      if (line.part === "full")
        return { color: line.color, d: curve(laneX(line.from), 0, laneX(line.to), props.height) };
      if (line.part === "top") return { color: line.color, d: curve(laneX(line.from), 0, laneX(line.to), middle()) };
      return { color: line.color, d: curve(laneX(line.from), middle(), laneX(line.to), props.height) };
    });
  };
  return (
    <svg
      class="explorer-graph"
      width={props.lanes * LANE_WIDTH}
      height={props.height}
      viewBox={`0 0 ${props.lanes * LANE_WIDTH} ${props.height}`}
      aria-hidden="true"
    >
      <For each={paths()}>{(path) => <path class="explorer-graph-line" data-color={path.color} d={path.d} />}</For>
      <Show when={props.node && props.row}>
        {(row) => (
          <circle
            class={props.head ? "explorer-graph-node explorer-graph-head" : "explorer-graph-node"}
            data-color={row().color}
            cx={laneX(row().lane)}
            cy={middle()}
            r={props.head ? HEAD_RADIUS : NODE_RADIUS}
          />
        )}
      </Show>
    </svg>
  );
}

function RefBadge(props: { label: GitRefLabel; headText: string }): JSX.Element {
  const variant = () => {
    if (props.label.current) return "primary-light";
    if (props.label.kind === "tag") return "warning-light";
    if (props.label.kind === "remote") return "outline";
    return "info-light";
  };
  return (
    <Badge variant={variant()} class="explorer-graph-ref" title={props.label.name}>
      <Show when={props.label.kind === "tag"} fallback={<GitBranch aria-hidden="true" />}>
        <Tag aria-hidden="true" />
      </Show>
      <span>{props.label.kind === "head" ? props.headText : props.label.name}</span>
    </Badge>
  );
}

export function GitPanel(props: GitPanelProps): JSX.Element {
  const { t, format, errorMessage } = useText();
  const now = createMinuteClock();
  const acquired = untrack(() => acquireExplorerSession(props.serverId, props.scope, props.port));
  const session = acquired.session;
  onCleanup(acquired.release);
  const port = session.port;
  onSettled(() => {
    session.start();
    void loadExplorerIcons();
  });

  const repositoryDepth = (root: ExplorerRoot): number => {
    const found = session.state.git[root.path];
    if (found?.state !== "ready") return Number.POSITIVE_INFINITY;
    const inside = explorerGitRepository(found);
    return inside === undefined ? 0 : inside.slice(root.path.length + 1).split(session.state.separator).length;
  };
  const activeRoot = createMemo((): ExplorerRoot | null => {
    const roots = session.state.roots;
    const chosen = roots.find((root) => root.path === session.state.gitChoice.root);
    if (chosen) return chosen;
    let best = roots[0] ?? null;
    let bestDepth = best ? repositoryDepth(best) : Number.POSITIVE_INFINITY;
    for (const root of roots) {
      const depth = repositoryDepth(root);
      if (depth < bestDepth) {
        best = root;
        bestDepth = depth;
      }
    }
    return best;
  });
  const status = (): ExplorerGitStatus | undefined => {
    const root = activeRoot();
    return root ? session.state.git[root.path] : undefined;
  };
  const repository = () => explorerGitRepository(status());
  const gitError = () => {
    const root = activeRoot();
    return root && status() === undefined ? session.state.gitErrors[root.path] : undefined;
  };
  const options = createMemo((): GitOption[] =>
    session.state.roots.flatMap((root): GitOption[] => {
      const found = session.state.git[root.path]?.repositories ?? [];
      if (found.length === 0) return [{ root: root.path, repository: null, label: root.name }];
      return found.map((path) => ({
        root: root.path,
        repository: path,
        label: `${root.name}${session.state.separator}${path.slice(root.path.length + 1)}`,
      }));
    }),
  );
  const selectedOption = () => {
    const root = activeRoot()?.path;
    const current = repository();
    const exact = options().findIndex(
      (option) => option.root === root && (option.repository === null || option.repository === current),
    );
    return exact === -1 ? options().findIndex((option) => option.root === root) : exact;
  };

  const [wantAll, setWantAll] = createSignal(true);
  const [log, setLog] = createStore<LogState>({
    state: "loading",
    error: null,
    commits: [],
    more: false,
    loadingMore: false,
    allBranches: false,
    narrowed: false,
  });
  const [openCommit, setOpenCommit] = createSignal<string | null>(null);
  const [commitFiles, setCommitFiles] = createStore<Record<string, CommitFilesState | undefined>>({});
  const [fetching, setFetching] = createSignal(false);
  const [fetchError, setFetchError] = createSignal<string | null>(null);
  let disposed = false;
  let logTimer: number | undefined;
  let logRun = 0;
  let fetchedTarget: string | null = null;
  onCleanup(() => {
    disposed = true;
    if (logTimer !== undefined) window.clearTimeout(logTimer);
  });

  async function loadLog(root: string, inside: string | undefined, reset: boolean): Promise<void> {
    const run = ++logRun;
    const skip = reset ? 0 : log.commits.length;
    const allBranches = reset ? wantAll() : log.allBranches;
    if (!reset)
      setLog((draft) => {
        draft.loadingMore = true;
      });
    const keep = reset ? Math.max(LOG_PAGE, log.commits.length) : LOG_PAGE;
    try {
      const result = await port.gitLog(
        {
          scope: props.scope,
          root,
          repository: inside,
          skip,
          limit: Math.min(keep, EXPLORER_LIMITS.gitLogPage),
          allBranches,
        },
        props.serverId,
      );
      if (disposed || run !== logRun) return;
      const shownAll = result.allBranches === true;
      if (!reset && shownAll !== log.allBranches) {
        void loadLog(root, inside, true);
        return;
      }
      setLog((draft) => {
        draft.error = null;
        draft.loadingMore = false;
        if (result.state !== "ready") {
          draft.state = result.state;
          draft.commits = [];
          draft.more = false;
          return;
        }
        draft.state = "ready";
        draft.commits = reset ? result.commits : [...draft.commits, ...result.commits];
        draft.more = result.more;
        draft.allBranches = shownAll;
        draft.narrowed = allBranches && result.allBranches === false && result.commits.length > 0;
      });
    } catch (error) {
      if (disposed || run !== logRun) return;
      setLog((draft) => {
        draft.state = "error";
        draft.error = error;
        draft.loadingMore = false;
      });
    }
  }

  function reloadLog(): void {
    const root = activeRoot()?.path;
    if (root) void loadLog(root, repository(), true);
  }

  /** `git fetch --all` in the background (never a merge), then read the status and the log again. */
  const fetchKey = (root: string) => `${props.serverId}\u0000${root}\u0000${repository() ?? ""}`;

  async function fetchRemote(throttleMs = 0): Promise<void> {
    const root = activeRoot()?.path;
    if (!root || fetching()) return;
    const key = fetchKey(root);
    if (Date.now() - (lastFetches.get(key) ?? 0) < throttleMs) return;
    lastFetches.set(key, Date.now());
    setFetching(true);
    try {
      const result = await port.gitLog(
        { scope: props.scope, root, repository: repository(), skip: 0, limit: 1, fetch: true },
        props.serverId,
      );
      if (disposed) return;
      setFetchError(result.fetchError ?? null);
    } catch (error) {
      if (disposed) return;
      setFetchError(errorMessage(error, t("explorer.git.logFailed")));
    } finally {
      if (!disposed) setFetching(false);
    }
    if (disposed) return;
    session.refreshGit();
    reloadLog();
  }

  function refreshAll(): void {
    session.refreshGit();
    reloadLog();
    void fetchRemote();
  }

  // Fetch once when the panel opens on a repository (and when it moves to another one), and on window focus.
  createEffect(
    () => {
      const root = activeRoot()?.path;
      if (root === undefined || !session.state.gitLoaded || status()?.state !== "ready") return null;
      return `${root}\u0000${repository() ?? ""}`;
    },
    (target) => {
      if (target === null || target === fetchedTarget) return;
      fetchedTarget = target;
      setFetchError(null);
      void fetchRemote(FETCH_ON_OPEN_MS);
    },
  );
  const onWindowFocus = () => {
    if (status()?.state === "ready") void fetchRemote(FETCH_ON_FOCUS_MS);
  };
  window.addEventListener("focus", onWindowFocus);
  onCleanup(() => window.removeEventListener("focus", onWindowFocus));

  createEffect(
    () => {
      const root = activeRoot()?.path;
      return root === undefined ? null : `${root}\u0000${repository() ?? ""}`;
    },
    (target) => {
      if (target === null) return;
      setOpenCommit(null);
    },
  );

  createEffect(
    () => {
      const root = activeRoot()?.path;
      if (root === undefined || !session.state.gitLoaded) return null;
      const branch = status()?.branch;
      return [root, repository() ?? "", wantAll() ? "all" : "one", branch?.name ?? "", branch?.head ?? ""].join(
        "\u0000",
      );
    },
    (target) => {
      if (target !== null) reloadLog();
    },
  );

  const stopChanges = session.onChange((change) => {
    if (!activeRoot() || !(change.git || change.overflow)) return;
    if (logTimer !== undefined) window.clearTimeout(logTimer);
    logTimer = window.setTimeout(() => {
      logTimer = undefined;
      reloadLog();
    }, LOG_REFRESH_MS);
  });
  onCleanup(stopChanges);

  async function toggleCommit(commit: ExplorerGitCommit): Promise<void> {
    const root = activeRoot()?.path;
    if (!root) return;
    if (openCommit() === commit.hash) {
      setOpenCommit(null);
      return;
    }
    setOpenCommit(commit.hash);
    if (commitFiles[commit.hash]?.files.length) return;
    setCommitFiles((draft) => {
      draft[commit.hash] = { loading: true, error: null, files: [], truncated: false };
    });
    try {
      const result = await port.gitCommitFiles(
        { scope: props.scope, root, repository: repository(), hash: commit.hash },
        props.serverId,
      );
      if (disposed) return;
      setCommitFiles((draft) => {
        draft[commit.hash] = { loading: false, error: null, files: result.files, truncated: result.truncated };
      });
    } catch (error) {
      if (disposed) return;
      setCommitFiles((draft) => {
        draft[commit.hash] = { loading: false, error, files: [], truncated: false };
      });
    }
  }

  function openCommitFile(commit: ExplorerGitCommit, file: ExplorerGitCommitFile): void {
    const root = activeRoot()?.path;
    if (!root) return;
    props.onOpenDiff({
      root,
      path: file.path,
      name: nameOf(file.path, session.state.separator),
      originalPath: file.originalPath,
      hash: commit.hash,
      change: file.change,
      label: commit.shortHash,
      repository: repository(),
    });
  }

  const branchName = () => {
    const branch = status()?.branch;
    if (!branch) return "";
    return branch.name ?? t("explorer.git.detached", { head: branch.head ?? "" });
  };
  const changeBadge = (change: ExplorerGitChange): JSX.Element => (
    <span class="explorer-git-letter" data-git={change} title={t(explorerGitChangeText(change))}>
      {explorerGitLetter(change)}
    </span>
  );
  const unavailable = () => {
    const found = status();
    if (found && found.state !== "ready") return found.state;
    return null;
  };

  const graph = createMemo(() => layoutGitGraph(log.commits));
  const lanes = createMemo(() => {
    let widest = 1;
    for (const row of graph()) widest = Math.max(widest, row.width);
    return Math.min(widest, MAX_LANES);
  });
  const remotes = createMemo(() => gitRemoteNames(status()?.branch?.upstream));
  const headHash = () => status()?.branch?.head ?? null;
  const items = createMemo((): GraphItem[] => {
    const open = openCommit();
    const list: GraphItem[] = [];
    log.commits.forEach((commit, index) => {
      list.push({ type: "commit", key: commit.hash, index });
      if (commit.hash !== open) return;
      const files = commitFiles[commit.hash];
      if (!files || files.loading)
        list.push({ type: "note", key: `${commit.hash}\u0000note`, index, state: "loading" });
      else if (files.error) list.push({ type: "note", key: `${commit.hash}\u0000note`, index, state: "error" });
      else if (files.files.length === 0)
        list.push({ type: "note", key: `${commit.hash}\u0000note`, index, state: "empty" });
      else
        for (const file of files.files)
          list.push({ type: "file", key: `${commit.hash}\u0000${file.path}`, index, file });
    });
    return list;
  });

  function GraphList(): JSX.Element {
    let scroller: HTMLDivElement | undefined;
    const virtualizer = createListVirtualizer({
      rows: createMemo(() =>
        items().map((item) => ({ key: item.key, size: item.type === "commit" ? COMMIT_ROW : DETAIL_ROW })),
      ),
      getScrollElement: () => scroller,
      scrollMargin: () => 0,
      pinnedIndex: () => -1,
      overscan: OVERSCAN,
    });
    const indexByKey = createMemo(() => new Map(items().map((item, index) => [item.key, index])));
    const itemAt = (key: string) => items()[indexByKey().get(key) ?? -1];
    // Size the graph column to the rows on screen, not the widest row in the whole history, so a busy part far
    // down does not leave an empty gap before the text of every row.
    const visibleLanes = createMemo(() => {
      let widest = 1;
      for (const entry of virtualizer.items()) {
        const item = itemAt(String(entry.key));
        const row = item ? graph()[item.index] : undefined;
        if (row) widest = Math.max(widest, row.width);
      }
      return Math.min(widest, lanes());
    });
    const graphWidth = () => `${visibleLanes() * LANE_WIDTH}px`;

    const CommitRow = (view: { index: number }) => {
      const commit = () => log.commits[view.index];
      const labels = createMemo(() => gitRefLabels(commit()?.refs ?? [], remotes()));
      const head = () => {
        const hash = headHash();
        const current = commit();
        return labels().some((label) => label.current) || (hash !== null && current?.hash.startsWith(hash) === true);
      };
      return (
        <Show when={commit()}>
          {(current) => (
            <Button
              variant="ghost"
              class="explorer-graph-commit"
              aria-expanded={openCommit() === current().hash ? "true" : "false"}
              title={t("explorer.git.commitTitle", {
                subject: current().subject,
                hash: current().shortHash,
                author: current().author,
                date: format.date(current().authoredAt, { dateStyle: "medium", timeStyle: "short" }),
              })}
              onClick={() => void toggleCommit(current())}
            >
              <GraphCell row={graph()[view.index]} lanes={visibleLanes()} height={COMMIT_ROW} node head={head()} />
              <span class="explorer-graph-text">
                <span class="explorer-graph-title">
                  <For each={labels()} keyed={(label) => `${label.kind}\u0000${label.name}`}>
                    {(label) => <RefBadge label={label()} headText={t("explorer.git.head")} />}
                  </For>
                  <span class="explorer-graph-subject">{current().subject}</span>
                </span>
                <span class="explorer-graph-meta">
                  <span class="explorer-graph-hash">{current().shortHash}</span>
                  <span class="explorer-graph-author">{current().author}</span>
                  <span class="explorer-graph-time">{gitTimeAgo(format.locale, current().authoredAt, now())}</span>
                </span>
              </span>
            </Button>
          )}
        </Show>
      );
    };

    const DetailRow = (view: { item: Exclude<GraphItem, { type: "commit" }> }) => (
      <div class="explorer-graph-detail">
        <GraphCell
          row={graph()[view.item.index]}
          lanes={visibleLanes()}
          height={DETAIL_ROW}
          node={false}
          head={false}
        />
        <Switch>
          <Match when={view.item.type === "file" && view.item}>
            {(item) => {
              const commit = () => log.commits[item().index];
              return (
                <Button
                  variant="ghost"
                  class="explorer-git-row explorer-graph-file"
                  title={item().file.relativePath}
                  onClick={() => {
                    const current = commit();
                    if (current) openCommitFile(current, item().file);
                  }}
                >
                  <img
                    class="explorer-row-icon"
                    src={explorerIconUrl({ name: nameOf(item().file.path, session.state.separator), directory: false })}
                    alt=""
                  />
                  <span class="explorer-git-name">{nameOf(item().file.path, session.state.separator)}</span>
                  <span class="explorer-git-folder">{folderOf(item().file.relativePath)}</span>
                  {changeBadge(item().file.change)}
                </Button>
              );
            }}
          </Match>
          <Match when={view.item.type === "note" && view.item}>
            {(item) => (
              <span class="explorer-graph-note">
                <Switch>
                  <Match when={item().state === "loading"}>
                    <Spinner size="sm" />
                  </Match>
                  <Match when={item().state === "error"}>
                    {errorMessage(
                      commitFiles[log.commits[item().index]?.hash ?? ""]?.error,
                      t("explorer.git.filesFailed"),
                    )}
                  </Match>
                  <Match when={true}>{t("explorer.git.noFiles")}</Match>
                </Switch>
              </span>
            )}
          </Match>
        </Switch>
      </div>
    );

    return (
      <div
        ref={(element: HTMLDivElement) => {
          scroller = element;
        }}
        class="explorer-graph-scroll"
        style={{ "--explorer-graph-width": graphWidth() }}
      >
        <ul
          class="explorer-graph-canvas"
          aria-label={t("explorer.git.history")}
          style={{ height: `${virtualizer.totalSize()}px` }}
        >
          <For each={virtualizer.items()} keyed={(item) => item.key}>
            {(entry) => {
              const item = createMemo(() => itemAt(String(entry().key)));
              return (
                <li class="explorer-graph-row" style={{ top: `${entry().start}px`, height: `${entry().size}px` }}>
                  <Switch>
                    <Match when={item()?.type === "commit" && item()}>
                      {(found) => <CommitRow index={found().index} />}
                    </Match>
                    <Match when={item()?.type !== "commit" && item()}>
                      {(found) => {
                        const detail = found();
                        return detail.type === "commit" ? null : <DetailRow item={detail} />;
                      }}
                    </Match>
                  </Switch>
                </li>
              );
            }}
          </For>
        </ul>
        <Show when={log.more}>
          <Button
            variant="link"
            size="xs"
            class="explorer-git-more"
            loading={log.loadingMore}
            disabled={log.loadingMore}
            onClick={() => {
              const root = activeRoot()?.path;
              if (root) void loadLog(root, repository(), false);
            }}
          >
            {t("explorer.git.loadMore")}
          </Button>
        </Show>
      </div>
    );
  }

  return (
    <section class="explorer-git" aria-label={t("explorer.git.tree")}>
      <header class="explorer-git-header">
        <GitBranch class="explorer-git-branch-icon" aria-hidden="true" />
        <span class="explorer-git-title">{t("explorer.git.tree")}</span>
        <Show when={status()?.branch}>
          {(branch) => (
            <>
              <span class="explorer-git-branch" title={branchName()}>
                {branchName()}
              </span>
              <Show when={branch().ahead > 0}>
                <span class="explorer-git-sync" title={t("explorer.git.ahead", { count: branch().ahead })}>
                  <ArrowUp aria-hidden="true" />
                  {branch().ahead}
                </span>
              </Show>
              <Show when={branch().behind > 0}>
                <span class="explorer-git-sync" title={t("explorer.git.behind", { count: branch().behind })}>
                  <ArrowDown aria-hidden="true" />
                  {branch().behind}
                </span>
              </Show>
            </>
          )}
        </Show>
        <span class="explorer-file-spacer" />
        <SlidingTabs.Root value={wantAll() ? "all" : "current"} onChange={(value) => setWantAll(value === "all")}>
          <SlidingTabs.List class="explorer-git-tabs" aria-label={t("explorer.git.branchScope")}>
            <SlidingTabs.Trigger value="current">{t("explorer.git.currentBranch")}</SlidingTabs.Trigger>
            <SlidingTabs.Trigger value="all">{t("explorer.git.allBranches")}</SlidingTabs.Trigger>
          </SlidingTabs.List>
        </SlidingTabs.Root>
        <IconButton
          variant="ghost"
          size="icon-xs"
          label={fetching() ? t("explorer.git.fetching") : t("explorer.git.refresh")}
          aria-busy={fetching() ? "true" : undefined}
          disabled={fetching()}
          onClick={refreshAll}
        >
          <Show when={fetching()} fallback={<RefreshCw aria-hidden="true" />}>
            <Spinner size="sm" />
          </Show>
        </IconButton>
      </header>
      <Show when={fetchError()}>
        {(detail) => (
          <p class="explorer-git-note explorer-git-fetch-error" role="alert">
            {t("explorer.git.fetchFailed", { detail: detail() })}
          </p>
        )}
      </Show>
      <Show when={options().length > 1}>
        <div class="explorer-git-roots">
          <NativeSelect
            size="sm"
            aria-label={t("explorer.git.folder")}
            value={String(selectedOption())}
            onChange={(event) => {
              const option = options()[Number(event.currentTarget.value)];
              if (option) session.chooseGit(option.root, option.repository);
            }}
          >
            <For each={options()} keyed={(option) => `${option.root}\u0000${option.repository ?? ""}`}>
              {(option, index) => <option value={String(index())}>{option().label}</option>}
            </For>
          </NativeSelect>
        </div>
      </Show>
      <Show when={log.narrowed}>
        <p class="explorer-git-note">{t("explorer.git.branchesNarrowed")}</p>
      </Show>
      <div class="explorer-git-body">
        <Switch>
          <Match when={session.state.status === "error"}>
            <div class="explorer-git-state">
              <GitBranch aria-hidden="true" />
              <p>{errorMessage(session.state.error, t("explorer.tree.loadFailed"))}</p>
              <Button variant="outline" size="sm" onClick={() => void session.reload()}>
                {t("common.retry")}
              </Button>
            </div>
          </Match>
          <Match when={session.state.status !== "ready" || (!session.state.gitLoaded && activeRoot() !== null)}>
            <div class="explorer-git-state">
              <Spinner />
            </div>
          </Match>
          <Match when={activeRoot() === null}>
            <div class="explorer-git-state">
              <p>{t("explorer.tree.noFolders")}</p>
            </div>
          </Match>
          <Match when={gitError()}>
            {(failed) => (
              <div class="explorer-git-state">
                <GitBranch aria-hidden="true" />
                <p>{errorMessage(failed().error, t("explorer.git.statusFailed"))}</p>
                <Button variant="outline" size="sm" loading={session.state.gitBusy} onClick={refreshAll}>
                  {t("common.retry")}
                </Button>
              </div>
            )}
          </Match>
          <Match when={unavailable() === "not-repository" || log.state === "not-repository"}>
            <div class="explorer-git-state">
              <GitBranch aria-hidden="true" />
              <p>{t("explorer.git.notRepository")}</p>
            </div>
          </Match>
          <Match when={unavailable() === "git-missing" || log.state === "git-missing"}>
            <div class="explorer-git-state">
              <GitBranch aria-hidden="true" />
              <p>{t("explorer.git.missing")}</p>
            </div>
          </Match>
          <Match when={log.state === "loading"}>
            <div class="explorer-git-state">
              <Spinner />
            </div>
          </Match>
          <Match when={log.state === "error"}>
            <div class="explorer-git-state">
              <GitBranch aria-hidden="true" />
              <p>{errorMessage(log.error, t("explorer.git.logFailed"))}</p>
              <Button variant="outline" size="sm" onClick={reloadLog}>
                {t("common.retry")}
              </Button>
            </div>
          </Match>
          <Match when={log.commits.length === 0}>
            <div class="explorer-git-state">
              <p>{t("explorer.git.noCommits")}</p>
            </div>
          </Match>
          <Match when={true}>
            <GraphList />
          </Match>
        </Switch>
      </div>
    </section>
  );
}
