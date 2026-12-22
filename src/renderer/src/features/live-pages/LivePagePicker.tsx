import type { LivePage } from "@codebot/contracts/ipc";
import { AppWindow, Button, ContextMenu, ErrorReference, Skeleton, SquareArrowOutUpRight } from "@codebot/ui";
import { FileSearch } from "@codebot/ui/features/files/FileList";
import { useText } from "@codebot/ui/text";
import { errorReference } from "@codebot/user-errors";
import type { JSX } from "@solidjs/web";
import { createMemo, createSignal, For, Match, onSettled, Show, Switch } from "solid-js";
import { actionToast } from "../../action-toast";
import { LivePagesMessage, LivePagesSignInMessage } from "./live-page-messages";
import { createLivePagesController } from "./live-pages-controller";
import { livePagesPort } from "./live-pages-port";
import { livePageTime, searchLivePages, sortLivePages } from "./live-pages-view";

const SHOWN = 50;

export function LivePagePicker(props: {
  onPick: (page: LivePage) => void;
  onSignIn: (button: HTMLElement) => void;
}): JSX.Element {
  const { t, format, locale, errorMessage } = useText();
  const port = livePagesPort();
  const pages = createLivePagesController(port, (error) =>
    actionToast.error(errorMessage(error, t("livePages.refreshFailed"))),
  );
  const [search, setSearch] = createSignal("");
  const all = () => pages.list()?.pages ?? [];
  const found = createMemo(() =>
    sortLivePages(searchLivePages(all(), search(), locale()), "newest", locale()).slice(0, SHOWN),
  );
  const signedIn = () => pages.state.account === "signed-in";

  onSettled(() => {
    const refresh = () => pages.refreshAfterFocus();
    window.addEventListener("focus", refresh);
    return () => window.removeEventListener("focus", refresh);
  });

  const openWindow = (page: LivePage) => {
    port.livePages
      .openWindow({ path: page.path, name: page.name })
      .catch((error) => actionToast.error(errorMessage(error, t("livePages.openWindowFailed"))));
  };

  return (
    <div class="live-picker">
      <Show when={signedIn() && all().length > 0}>
        <FileSearch value={search()} label={t("livePages.search")} onChange={setSearch} />
      </Show>
      <div class="live-picker-body">
        <Switch
          fallback={
            <div class="live-picker-loading" role="status" aria-label={t("livePages.loading")}>
              <For each={[1, 2, 3, 4]}>{() => <Skeleton class="live-picker-skeleton" aria-hidden="true" />}</For>
            </div>
          }
        >
          <Match when={pages.state.accountFailed}>
            <LivePagesMessage title={t("livePages.loadFailed")} tone="danger">
              <Button size="sm" variant="secondary" onClick={() => pages.readAccount()}>
                {t("common.tryAgain")}
              </Button>
            </LivePagesMessage>
          </Match>
          <Match when={pages.state.account !== null && !signedIn()}>
            <LivePagesSignInMessage account={pages.state.account} onSignIn={props.onSignIn} />
          </Match>
          <Match when={signedIn() && pages.state.phase === "error"}>
            <LivePagesMessage
              title={t("livePages.loadFailed")}
              description={errorMessage(pages.state.error, t("livePages.loadFailedDetail"))}
              tone="danger"
            >
              <ErrorReference reference={errorReference(pages.state.error)} />
              <Button size="sm" variant="secondary" onClick={() => pages.retry()}>
                {t("common.tryAgain")}
              </Button>
            </LivePagesMessage>
          </Match>
          <Match when={signedIn() && pages.state.phase === "ready" && all().length === 0}>
            <LivePagesMessage title={t("livePages.empty")} description={t("livePages.emptyDetail")} />
          </Match>
          <Match when={signedIn() && pages.state.phase === "ready" && found().length === 0}>
            <LivePagesMessage title={t("livePages.noMatches")} />
          </Match>
          <Match when={signedIn() && pages.state.phase === "ready"}>
            <ul class="live-picker-list">
              <For each={found()} keyed={(page) => page.path}>
                {(page) => (
                  <li>
                    <ContextMenu.Root>
                      <ContextMenu.Trigger class="live-picker-row">
                        <Button variant="ghost" class="live-picker-item" onClick={() => props.onPick(page())}>
                          <AppWindow aria-hidden="true" />
                          <span class="live-picker-name" dir="auto">
                            {page().name}
                          </span>
                          <span class="live-picker-about">{livePageTime(page(), Date.now(), locale(), format)}</span>
                        </Button>
                      </ContextMenu.Trigger>
                      <ContextMenu.Portal>
                        <ContextMenu.Content>
                          <ContextMenu.Item onSelect={() => props.onPick(page())}>
                            <AppWindow aria-hidden="true" />
                            {t("livePages.openPage")}
                          </ContextMenu.Item>
                          <ContextMenu.Item onSelect={() => openWindow(page())}>
                            <SquareArrowOutUpRight aria-hidden="true" />
                            {t("livePages.openWindow")}
                          </ContextMenu.Item>
                        </ContextMenu.Content>
                      </ContextMenu.Portal>
                    </ContextMenu.Root>
                  </li>
                )}
              </For>
            </ul>
          </Match>
        </Switch>
      </div>
    </div>
  );
}
