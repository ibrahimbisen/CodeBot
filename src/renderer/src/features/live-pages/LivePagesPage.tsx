import type { LivePage } from "@codebot/contracts/ipc";
import { libraryFolderPath } from "@codebot/contracts/ipc";
import { useText } from "@codebot/ui/text";
import { createEffect, createSignal, createStore, onCleanup, onSettled, Show, untrack } from "solid-js";
import { actionToast } from "../../action-toast";
import type { LivePagesStep } from "../../app-history";
import { useAppHistory } from "../../app-history-context";
import { useNavigation } from "../../navigation";
import { useRemoteDesktop } from "../remote-desktop/remote-desktop-context";
import { useSettings } from "../settings/settings-context";
import { useWindowPage } from "../window/window-page-context";
import { LivePagesList } from "./LivePagesList";
import { LivePageView } from "./LivePageView";
import { createLivePageFolders, LivePageFoldersSignedOut } from "./live-page-folders";
import { createLivePagesController } from "./live-pages-controller";
import { livePagesPort } from "./live-pages-port";
import type { LivePageQuery } from "./live-pages-view";

export function LivePagesPage() {
  const { t, errorMessage } = useText();
  const windowPage = useWindowPage();
  const { globalSearchOpen, chatHistory } = useNavigation();
  const appHistory = useAppHistory();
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
  const requested = (): LivePagesStep | null => {
    const request = appHistory.detailRequest();
    return request?.data.kind === "livePages" ? request.data.step : null;
  };
  const first = untrack(requested);
  const [query, setQuery] = createStore<LivePageQuery>({
    search: first?.search ?? "",
    filter: "all",
    sort: "newest",
    folder: first?.folder ?? null,
  });
  const [activePath, setActivePath] = createSignal<string | null>(first?.page?.path ?? null);
  const [opened, setOpened] = createSignal<LivePage | null>(first?.page ?? null);

  const folderIds = () => new Set(folders.snapshot().folders.map((folder) => folder.id));
  const lineageOf = (folderId: string | null): string[] =>
    libraryFolderPath(folders.snapshot().folders, folderId ?? undefined)
      .map((folder) => folder.id)
      .reverse();

  createEffect(requested, (step) => {
    if (!step) return;
    appHistory.takeDetailRequest();
    const folder = step.lineage.find((id) => untrack(folderIds).has(id)) ?? step.folder;
    setQuery((draft) => {
      draft.folder = folder;
      draft.search = step.search;
    });
    setOpened(step.page);
    if (step.page) setActivePath(step.page.path);
    else pages.refresh();
  });

  createEffect(
    () => {
      const page = opened();
      const folder = query.folder;
      const data: LivePagesStep = { folder, lineage: lineageOf(folder), page, search: query.search };
      const folderName = folder && folders.snapshot().folders.find((entry) => entry.id === folder)?.name;
      return {
        key: page ? `page:${page.path}` : `folder:${folder ?? ""}`,
        name: page?.name || folderName || t("livePages.title"),
        data: { kind: "livePages" as const, step: data },
      };
    },
    (detail) => appHistory.publishDetail("livePages", detail),
  );
  onCleanup(() => appHistory.publishDetail("livePages", undefined));

  const previousIsLivePages = () => chatHistory.previous()?.page === "livePages";

  function changeQuery(change: Partial<LivePageQuery>): void {
    setQuery((draft) => {
      Object.assign(draft, change);
    });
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
    setOpened(page);
  }

  function back(): void {
    if (previousIsLivePages()) chatHistory.goBack();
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
          onBack={previousIsLivePages() ? back : undefined}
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
