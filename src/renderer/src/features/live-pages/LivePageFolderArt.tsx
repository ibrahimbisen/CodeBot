import type { LivePage } from "@codebot/contracts/ipc";
import { AppWindow, FolderOpen } from "@codebot/ui";
import type { JSX } from "@solidjs/web";
import { createEffect, For, Match, Show, Switch } from "solid-js";
import type { LivePagePreviewsController } from "./live-page-previews";

/** The pages that a folder card shows: at most 3, the newest first (it lies on top). */
export const FOLDER_ART_PAGES = 3;

export function newestLivePages(pages: readonly LivePage[]): LivePage[] {
  return [...pages].sort((a, b) => b.modifiedAt - a.modifiedAt).slice(0, FOLDER_ART_PAGES);
}

function FolderSheet(props: { page: LivePage; previews: LivePagePreviewsController }): JSX.Element {
  // The same preview as the page card: read from the preview cache, drawn only when no card drew it yet.
  createEffect(
    () => props.page,
    (page) => props.previews.show(page),
  );
  const preview = () => props.previews.entry(props.page)?.preview;
  return (
    <span class="library-folder-card-sheet live-pages-folder-sheet">
      <Switch fallback={<AppWindow class="live-pages-folder-sheet-icon" />}>
        <Match when={preview()?.kind === "image" && preview()}>
          {(shown) => {
            const image = shown();
            return image.kind === "image" ? <img src={image.url} alt="" decoding="async" draggable={false} /> : null;
          }}
        </Match>
        <Match when={preview()?.kind === "text" && preview()}>
          {(shown) => {
            const text = shown();
            return text.kind === "text" ? (
              <span class="live-pages-folder-paper">
                <For each={text.lines.slice(0, 5)}>
                  {(line) => (
                    <span class="live-pages-paper-line" data-kind={line.kind} dir="auto">
                      {line.text}
                    </span>
                  )}
                </For>
              </span>
            ) : null;
          }}
        </Match>
      </Switch>
    </span>
  );
}

/** The art of a Live Pages folder card: the thumbnails of its newest pages, fanned out; an empty folder icon else. */
export function LivePageFolderArt(props: {
  pages: readonly LivePage[];
  previews: LivePagePreviewsController;
}): JSX.Element {
  return (
    <Show
      when={props.pages.length > 0}
      fallback={
        <span class="library-folder-card-sheet live-pages-folder-empty">
          <FolderOpen />
        </span>
      }
    >
      <For each={props.pages} keyed={(page) => page.path}>
        {(page) => <FolderSheet page={page()} previews={props.previews} />}
      </For>
    </Show>
  );
}
