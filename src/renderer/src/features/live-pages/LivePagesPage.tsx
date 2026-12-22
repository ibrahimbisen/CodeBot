import type { LivePage } from "@codebot/contracts/ipc";
import { libraryFolderPath } from "@codebot/contracts/ipc";
import { useText } from "@codebot/ui/text";
import { createEffect, createSignal, createStore, onCleanup, onSettled, Show, untrack } from "solid-js";
import { actionToast } from "../../action-toast";
import { useNavigation } from "../../navigation";
import { useRemoteDesktop } from "../remote-desktop/remote-desktop-context";
import { useSettings } from "../settings/settings-context";
import { useWindowPage } from "../window/window-page-context";
import { LivePagesList, type LivePagesScrollRestore } from "./LivePagesList";
import { LivePageView } from "./LivePageView";
import { createLivePageFolders, LivePageFoldersSignedOut } from "./live-page-folders";
import { createLivePagesController } from "./live-pages-controller";
import { livePagesPort } from "./live-pages-port";
import { createLivePagesTrail, type LivePagesStep, nearestFolder } from "./live-pages-trail";
import type { LivePageQuery } from "./live-pages-view";

export function LivePagesPage() {
  const { t, errorMessage } = useText();
  const windowPage = useWindowPage();
  const { globalSearchOpen } = useNavigation();
  const { remoteDesktopWorkspaceVisible } = useRemoteDesktop();
  const settings = useSettings();
  const port = livePagesPort();
  const pages = createLivePagesController(port, (error) =>
    actionToast.error(errorMessage(error, t("livePages.refreshFailed"))),
  );
  const folders = createLivePageFolders(pages.accountKey, port.livePages, (error) =>
    actionToast.error(
      error instanceof LivePageFoldersSignedOut
        ? t("livePages.folder.signInFirst")
        : errorMessage(error, t("files.folder.changeFailed")),
    ),
  );
  const [query, setQuery] = createStore<LivePageQuery>({ search: "", filter: "all", sort: "newest", folder: null });
  const [activePath, setActivePath] = createSignal<string | null>(null);
  const [opened, setOpened] = createSignal<LivePage | null>(null);

  const folderIds = () => new Set(folders.snapshot().folders.map((folder) => folder.id));
  const lineageOf = (folderId: string | null): string[] =>
    libraryFolderPath(folders.snapshot().folders, folderId ?? undefined)
      .map((folder) => folder.id)
      .reverse();
  // The folder of a step, or the nearest one above it that still exists.
  const folderOfStep = (step: LivePagesStep) => nearestFolder(step, (id) => folderIds().has(id));
  const trail = createLivePagesTrail(
    { folder: null, lineage: [], page: null, search: "", scroll: 0 },
    (a, b) => folderOfStep(a) === folderOfStep(b) && a.page?.path === b.page?.path,
  );
  const [scrollRestore, setScrollRestore] = createSignal<LivePagesScrollRestore | null>(null);
  let scrolled = 0;

  const stepName = (step: LivePagesStep): string => {
    if (step.page) return step.page.name;
    const id = folderOfStep(step);
    return (id && folders.snapshot().folders.find((folder) => folder.id === id)?.name) || t("livePages.title");
  };

  function goInTrail(offset: 1 | -1): void {
    trail.update({ scroll: scrolled, search: query.search });
    const step = trail.move(offset);
    if (!step) return;
    const folder = folderOfStep(step);
    setQuery((draft) => {
      draft.folder = folder;
      draft.search = step.search;
    });
    setOpened(step.page);
    if (step.page) setActivePath(step.page.path);
    if (!step.page) {
      setScrollRestore({ top: step.scroll, nonce: Date.now() });
      pages.refresh();
    }
  }

  const nav = (offset: 1 | -1) => {
    const step = trail.peek(offset);
    return step ? { name: stepName(step), back: () => goInTrail(offset) } : null;
  };
  createEffect(
    () => ({ back: nav(-1), forward: nav(1) }),
    (value) => {
      windowPage.setLocalNav(value);
    },
  );
  onCleanup(() => windowPage.setLocalNav(null));

  function pushStep(step: Pick<LivePagesStep, "folder" | "page" | "search">): void {
    trail.update({ scroll: scrolled, search: query.search });
    trail.push({ ...step, lineage: lineageOf(step.folder), scroll: 0 });
    scrolled = 0;
  }

  function changeQuery(change: Partial<LivePageQuery>): void {
    const next = {
      folder: change.folder === undefined ? query.folder : change.folder,
      search: change.search ?? query.search,
    };
    const moved = next.folder !== query.folder;
    if (moved) pushStep({ ...next, page: null });
    setQuery((draft) => {
      Object.assign(draft, change);
    });
    if (!moved) trail.update({ search: next.search });
  }

  onSettled(() => {
    const refresh = () => {
      if (untrack(opened) === null) pages.refreshAfterFocus();
    };
    window.addEventListener("focus", refresh);
    return () => window.removeEventListener("focus", refresh);
  });

  function open(page: LivePage): void {
    setActivePath(page.path);
    pushStep({ folder: query.folder, page, search: query.search });
    setOpened(page);
  }

  function back(): void {
    if (trail.peek(-1)) goInTrail(-1);
    else {
      setOpened(null);
      pages.refresh();
    }
  }

  const openSignIn = (button: HTMLElement) => settings.openAppSettings(button, "cloud-sync");

  return (
    <Show
      when={opened()}
      keyed
      fallback={
        <LivePagesList
          pages={pages}
          folders={folders}
          query={query}
          onQueryChange={changeQuery}
          scrollRestore={scrollRestore()}
          onScroll={(top) => {
            scrolled = top;
          }}
          activePath={activePath()}
          onActivePathChange={setActivePath}
          onOpen={open}
          onOpenWindow={(page) =>
            void port.livePages
              .openWindow({ path: page.path, name: page.name })
              .catch((error) => actionToast.error(errorMessage(error, t("livePages.openWindowFailed"))))
          }
          onSignIn={openSignIn}
          onClose={windowPage.closeLivePages}
          onBack={trail.peek(-1) ? back : undefined}
        />
      }
    >
      {(page) => (
        <LivePageView
          page={page}
          sharePage={page}
          suspended={globalSearchOpen() || remoteDesktopWorkspaceVisible()}
          onBack={back}
          onSignIn={openSignIn}
        />
      )}
    </Show>
  );
}
