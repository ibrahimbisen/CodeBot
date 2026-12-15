import type { LibraryFolder } from "@codebot/contracts/ipc";
import { Button, ChevronRight, Folder } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { For } from "solid-js";

interface LivePageFolderPathProps {
  path: readonly LibraryFolder[];
  dropMark: (folderId: string | null) => "into" | undefined;
  onGo: (folderId: string | null) => void;
}

export function LivePageFolderPath(props: LivePageFolderPathProps): JSX.Element {
  const { t } = useText();
  const parents = () => props.path.slice(0, -1);
  const current = () => props.path.at(-1);
  return (
    <nav class="library-path-head live-pages-path" aria-label={t("livePages.folder.path")}>
      <div class="library-path">
        <Button
          type="button"
          variant="ghost"
          size="sm"
          class="library-crumb"
          data-live-page-folder=""
          data-drop={props.dropMark(null)}
          onClick={() => props.onGo(null)}
        >
          <span class="library-truncate">{t("livePages.title")}</span>
        </Button>
        <ChevronRight class="library-path-rule" aria-hidden="true" />
        <For each={parents()} keyed={(folder) => folder.id}>
          {(folder) => (
            <>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                class="library-crumb"
                data-live-page-folder={folder().id}
                data-drop={props.dropMark(folder().id)}
                onClick={() => props.onGo(folder().id)}
              >
                <span class="library-truncate" dir="auto">
                  {folder().name}
                </span>
              </Button>
              <ChevronRight class="library-path-rule" aria-hidden="true" />
            </>
          )}
        </For>
        <h2 class="library-path-current" aria-current="page">
          <Folder aria-hidden="true" />
          <span class="library-truncate" dir="auto">
            {current()?.name}
          </span>
        </h2>
      </div>
    </nav>
  );
}
