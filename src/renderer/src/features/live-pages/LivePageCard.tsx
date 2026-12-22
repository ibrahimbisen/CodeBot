import type { LivePage, LivePagePreviewProblem } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import {
  AppWindow,
  Badge,
  Button,
  buttonVariants,
  CircleAlert,
  ContextMenu,
  DropdownMenu,
  FolderInput,
  RefreshCw,
  Skeleton,
  SquareArrowOutUpRight,
  UserRoundPlus,
  WifiOff,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createEffect, createMemo, createSignal, createUniqueId, For, Match, Show, Switch } from "solid-js";
import { type LivePagePreviewsController, livePageVersion } from "./live-page-previews";

const PROBLEM_LABEL = {
  offline: "livePages.phase.offline",
  "signed-out": "livePages.phase.signedOut",
  missing: "livePages.phase.missing",
  "too-large": "livePages.phase.tooLarge",
  failed: "livePages.preview.failed",
} as const satisfies Record<LivePagePreviewProblem, AppTextKey>;

type Note = LivePagePreviewProblem | "none";

export interface LivePageCardProps {
  page: LivePage;
  previews: LivePagePreviewsController;
  position: number;
  total: number;
  style: JSX.CSSProperties;
  active: boolean;
  time: string;
  onFocus: () => void;
  onKeyDown: (event: KeyboardEvent) => void;
  onOpen: () => void;
  onShare: () => void;
  dragging: boolean;
  onDragStart: (event: PointerEvent) => void;
  moveMenu: () => JSX.Element;
  onOpenWindow: () => void;
}

export function LivePageCard(props: LivePageCardProps): JSX.Element {
  const { t } = useText();
  const id = createUniqueId();
  const [brokenUrl, setBrokenUrl] = createSignal<string | null>(null);
  const tabindex = () => (props.active ? 0 : -1);
  const entry = createMemo(() => props.previews.entry(props.page));
  const updating = () => {
    const shown = entry();
    return shown !== undefined && shown.version !== livePageVersion(props.page);
  };
  const picture = () => {
    const preview = entry()?.preview;
    return preview?.kind === "image" && preview.url !== brokenUrl() ? preview.url : null;
  };
  const lines = () => {
    const preview = entry()?.preview;
    return preview?.kind === "text" ? preview.lines : null;
  };
  const note = createMemo((): Note | null => {
    const preview = entry()?.preview;
    if (preview === undefined || preview.kind === "text") return null;
    if (preview.kind === "unavailable") return preview.reason;
    if (preview.kind === "image") return preview.url === brokenUrl() ? "failed" : null;
    return "none";
  });
  const failed = () => note() === "failed";
  const retry = () => {
    setBrokenUrl(null);
    props.previews.retry(props.page);
  };
  const noteLabel = (shown: Note) => t(shown === "none" ? "livePages.preview.none" : PROBLEM_LABEL[shown]);

  const noteText = () => {
    const shown = note();
    return shown === null ? "" : noteLabel(shown);
  };

  createEffect(
    () => props.page,
    (page) => props.previews.show(page),
  );

  return (
    <li
      class="live-pages-card"
      aria-setsize={props.total}
      aria-posinset={props.position + 1}
      style={props.style}
      data-updating={updating() ? "" : undefined}
      data-dragging={props.dragging ? "" : undefined}
    >
      <ContextMenu.Root>
        <ContextMenu.Trigger class="live-pages-card-menu">
          <Button
            type="button"
            variant="ghost"
            class="live-pages-card-main"
            data-live-page={props.page.path}
            data-cuelume-tap="navigate"
            tabindex={tabindex()}
            aria-labelledby={`${id}-name`}
            aria-describedby={`${id}-state ${id}-about`}
            onFocus={() => props.onFocus()}
            onKeyDown={(event: KeyboardEvent) => props.onKeyDown(event)}
            onPointerDown={(event: PointerEvent) => props.onDragStart(event)}
            onClick={() => props.onOpen()}
          >
            <span class="live-pages-thumb">
              <Switch fallback={<Skeleton class="live-pages-thumb-loading" aria-hidden="true" />}>
                <Match when={picture()}>
                  {(url) => (
                    <img src={url()} alt="" decoding="async" draggable={false} onError={() => setBrokenUrl(url())} />
                  )}
                </Match>
                <Match when={lines()}>
                  {(shown) => (
                    <span class="live-pages-paper" aria-hidden="true">
                      <For each={shown()}>
                        {(line) => (
                          <span class="live-pages-paper-line" data-kind={line.kind} dir="auto">
                            {line.text}
                          </span>
                        )}
                      </For>
                    </span>
                  )}
                </Match>
                <Match when={note()}>
                  {(shown) => (
                    <span class="live-pages-thumb-note">
                      <Switch fallback={<CircleAlert aria-hidden="true" />}>
                        <Match when={shown() === "offline"}>
                          <WifiOff aria-hidden="true" />
                        </Match>
                        <Match when={shown() === "none" || shown() === "too-large"}>
                          <AppWindow aria-hidden="true" />
                        </Match>
                      </Switch>
                      <span>{noteLabel(shown())}</span>
                    </span>
                  )}
                </Match>
              </Switch>
              <Show when={!props.page.canEdit}>
                <Badge class="live-pages-card-badge" variant="secondary">
                  {t("livePages.readOnly")}
                </Badge>
              </Show>
              <Show when={updating()}>
                <Badge class="live-pages-card-updating" variant="secondary">
                  {t("livePages.phase.updating")}
                </Badge>
              </Show>
            </span>
            <span id={`${id}-name`} class="live-pages-card-name" title={props.page.name} dir="auto">
              {props.page.name}
            </span>
          </Button>
        </ContextMenu.Trigger>
        <ContextMenu.Portal>
          <ContextMenu.Content>
            <ContextMenu.Item onSelect={() => props.onOpen()}>
              <AppWindow aria-hidden="true" />
              {t("livePages.openPage")}
            </ContextMenu.Item>
            <ContextMenu.Item onSelect={() => props.onOpenWindow()}>
              <SquareArrowOutUpRight aria-hidden="true" />
              {t("livePages.openWindow")}
            </ContextMenu.Item>
            <ContextMenu.Item onSelect={() => props.onShare()}>
              <UserRoundPlus aria-hidden="true" />
              {t("livePages.share.action")}
            </ContextMenu.Item>
          </ContextMenu.Content>
        </ContextMenu.Portal>
      </ContextMenu.Root>
      <div class="live-pages-card-foot">
        <span id={`${id}-about`} class="live-pages-card-about">
          <span class="live-pages-card-owner" title={props.page.ownerName || undefined}>
            {props.page.mine ? t("conversation.direct.you") : t("livePages.sharedBy", { name: props.page.ownerName })}
          </span>{" "}
          <span class="live-pages-card-time">{props.time}</span>
        </span>
        <span id={`${id}-state`} class="sr-only">
          {[props.page.canEdit ? "" : t("livePages.readOnly"), noteText()].filter(Boolean).join(", ")}
        </span>
        <Show when={failed()}>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            class="live-pages-card-retry"
            tabindex={tabindex()}
            aria-label={t("livePages.preview.retry", { name: props.page.name })}
            title={t("livePages.preview.retry", { name: props.page.name })}
            onFocus={() => props.onFocus()}
            onKeyDown={(event: KeyboardEvent) => props.onKeyDown(event)}
            onClick={() => retry()}
          >
            <RefreshCw aria-hidden="true" />
          </Button>
        </Show>
        <DropdownMenu.Root placement="bottom-end" gutter={4}>
          <DropdownMenu.Trigger
            class={`${buttonVariants({ variant: "ghost", size: "icon-sm" })} live-pages-card-move`}
            tabindex={tabindex()}
            aria-label={t("livePages.folder.moveTo", { name: props.page.name })}
            title={t("livePages.folder.moveTo", { name: props.page.name })}
            onFocus={() => props.onFocus()}
            onKeyDown={(event: KeyboardEvent) => props.onKeyDown(event)}
          >
            <FolderInput aria-hidden="true" />
          </DropdownMenu.Trigger>
          <DropdownMenu.Portal>
            <DropdownMenu.Content>{props.moveMenu()}</DropdownMenu.Content>
          </DropdownMenu.Portal>
        </DropdownMenu.Root>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          class="live-pages-card-share"
          tabindex={tabindex()}
          aria-label={t("livePages.sharePage", { name: props.page.name })}
          onFocus={() => props.onFocus()}
          onKeyDown={(event: KeyboardEvent) => props.onKeyDown(event)}
          onClick={() => props.onShare()}
        >
          <UserRoundPlus aria-hidden="true" />
          {t("livePages.share.action")}
        </Button>
      </div>
    </li>
  );
}
