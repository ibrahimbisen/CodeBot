import type { LivePage } from "@codebot/contracts/ipc";
import { useText } from "@codebot/ui/text";
import { createSignal, createStore, onSettled, Show, untrack } from "solid-js";
import { actionToast } from "../../action-toast";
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
    setOpened(null);
    pages.refresh();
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
          onQueryChange={(change) =>
            setQuery((draft) => {
              Object.assign(draft, change);
            })
          }
          activePath={activePath()}
          onActivePathChange={setActivePath}
          onOpen={open}
          onSignIn={openSignIn}
          onClose={windowPage.closeLivePages}
        />
      }
    >
      {(page) => <LivePageView page={page} onBack={back} onSignIn={openSignIn} />}
    </Show>
  );
}
