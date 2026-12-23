import type { ServerSummary } from "@codebot/contracts/ipc";
import {
  BellOff,
  buttonVariants,
  ChevronRight,
  ChevronsUpDown,
  ContextMenu,
  DropdownMenu,
  MotionTooltip,
  Plus,
} from "@codebot/ui";
import { SwapLabel } from "@codebot/ui/components/SwapLabel";
import { createEffect, createSignal, For, Show, untrack } from "solid-js";
import { useText } from "../../text";
import { type ServerActionCallbacks, ServerActionItems } from "./ServerActionItems";
import { type ServerLayoutChoice, ServerLayoutSubmenu } from "./ServerLayoutSubmenu";
import { ServerMenuCheck } from "./ServerMenuCheck";
import {
  addServerLabel,
  type HiddenServer,
  HiddenServerFolderItem,
  ServerMark,
  serverPlaceLabel,
  serverStatusLabels,
} from "./ServerRail";
import { createServerUnreachable, createUnreachableRetry } from "./server-reachability";

export interface ServerMenuProps extends ServerActionCallbacks, ServerLayoutChoice {
  servers: ServerSummary[];
  serverName: string;
  onSelect: (serverId: string) => void;
  onAdd?: () => void;
  addCreatesServer?: boolean | undefined;
  onCreateLocal?: (() => void) | undefined;
  hiddenServers?: HiddenServer[] | undefined;
  compact?: boolean;
  rail?: boolean;
}

function isContextMenuKey(event: KeyboardEvent): boolean {
  return event.key === "ContextMenu" || (event.shiftKey && event.key === "F10");
}

let lastShown: { id: string | undefined; name: string } | undefined;

export function ServerMenu(props: ServerMenuProps) {
  const { t } = useText();
  const [menuOpen, setMenuOpen] = createSignal(false);
  const rail = untrack(() => props.rail === true);
  let anchor: HTMLElement | undefined;
  let trigger: HTMLElement | undefined;
  const retryUnreachable = createUnreachableRetry(() => props.onRetryUnreachable);
  const activeServer = () => props.servers.find((server) => server.active);
  const activeServers = () => props.servers.filter((server) => server.active);
  const triggerTitle = () => props.serverName;
  const shownBefore = lastShown;
  let markId = shownBefore?.id;
  createEffect(
    () => ({ id: activeServer()?.id, name: props.serverName }),
    (shown) => {
      lastShown = shown;
    },
  );

  function openActions(clientX: number, clientY: number): void {
    anchor?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX, clientY }));
  }

  function selectServer(server: ServerSummary): void {
    setMenuOpen(false);
    if (!server.active) props.onSelect(server.id);
  }

  function selectOnKey(row: HTMLElement, server: () => ServerSummary): void {
    row.addEventListener("keydown", (event) => {
      if (event.key !== "Enter" && event.key !== " ") return;
      event.preventDefault();
      event.stopPropagation();
      selectServer(server());
    });
  }

  const triggerButton = () => (
    <DropdownMenu.Trigger
      ref={(element) => (trigger = element)}
      class={
        rail
          ? "window-rail-button window-rail-server"
          : buttonVariants({ variant: "ghost", size: "sm", class: "sidebar-server-name no-drag" })
      }
      aria-label={[t("server.menu.open", { name: props.serverName })].join(", ")}
      aria-hidden={props.compact ? "true" : undefined}
      aria-keyshortcuts="Shift+F10"
      tabindex={props.compact ? -1 : 0}
      title={rail ? undefined : triggerTitle()}
      onContextMenu={(event) => {
        event.preventDefault();
        openActions(event.clientX, event.clientY);
      }}
      onKeyDown={(event) => {
        if (!isContextMenuKey(event)) return;
        event.preventDefault();
        const bounds = event.currentTarget.getBoundingClientRect();
        if (rail) openActions(bounds.right, bounds.top);
        else openActions(bounds.left, bounds.bottom);
      }}
    >
      <For each={activeServers()} keyed={(server) => server.id}>
        {(server) => {
          const id = untrack(() => server().id);
          const entering = markId !== undefined && markId !== id;
          markId = id;
          const unreachable = createServerUnreachable(server);
          return (
            <span
              class="server-menu-mark sidebar-server-name-mark"
              data-entering={entering ? "" : undefined}
              data-unreachable={unreachable() ? "" : undefined}
              aria-hidden="true"
            >
              <ServerMark server={server()} />
            </span>
          );
        }}
      </For>
      <Show when={!rail}>
        <SwapLabel class="sidebar-server-name-label" text={props.serverName} from={shownBefore?.name} dir="auto" />
        <ChevronsUpDown class="sidebar-server-name-chevron" aria-hidden="true" />
      </Show>
    </DropdownMenu.Trigger>
  );

  return (
    <>
      <DropdownMenu.Root
        open={menuOpen()}
        onOpenChange={setMenuOpen}
        placement={rail ? "right-end" : "bottom-start"}
        gutter={rail ? 10 : 6}
      >
        <Show when={rail} fallback={triggerButton()}>
          <MotionTooltip content={triggerTitle()} suppressed={menuOpen()}>
            {triggerButton()}
          </MotionTooltip>
        </Show>
        <DropdownMenu.Portal>
          <DropdownMenu.Content class="agent-context-menu server-menu" aria-label={t("server.menu.label")}>
            <Show
              when={props.view !== "rail"}
              fallback={
                <>
                  <Show when={props.onOpenSettings ? activeServer() : undefined}>
                    {(server) => (
                      <ServerActionItems
                        menu={DropdownMenu}
                        server={server()}
                        trigger={() => trigger ?? null}
                        onOpenSettings={props.onOpenSettings}
                        onLeave={props.onLeave}
                        onDelete={props.onDelete}
                        canDelete={props.canDelete}
                        onRestart={props.onRestart}
                        canRestart={props.canRestart}
                        onRemove={props.onRemove}
                        canRemove={props.canRemove}
                        onHide={props.onHide}
                        canHide={props.canHide}
                        onOpenRemoteWindow={props.onOpenRemoteWindow}
                        canOpenRemoteWindow={props.canOpenRemoteWindow}
                      />
                    )}
                  </Show>
                </>
              }
            >
              <div class="ui-menu-label" aria-hidden="true">
                {t("server.rail.label")}
              </div>
              <div class="server-menu-list">
                <For each={props.servers} keyed={(server) => server.id}>
                  {(server) => {
                    const unreachable = createServerUnreachable(server);
                    return (
                      <DropdownMenu.Sub>
                        <DropdownMenu.SubTrigger
                          class="server-menu-row"
                          aria-label={[
                            server().name,
                            serverPlaceLabel(server(), t, unreachable()),
                            ...serverStatusLabels(server(), t, unreachable()),
                          ].join(", ")}
                          aria-current={server().active ? "true" : undefined}
                          data-cuelume-navigate=""
                          onPointerEnter={() => {
                            if (unreachable()) retryUnreachable(server().id);
                          }}
                          onClick={() => {
                            if (unreachable()) retryUnreachable(server().id);
                            selectServer(server());
                          }}
                          ref={(row) => selectOnKey(row, server)}
                        >
                          <ServerMenuCheck checked={server().active} />
                          <span
                            class="server-menu-mark"
                            data-unreachable={unreachable() ? "" : undefined}
                            aria-hidden="true"
                          >
                            <ServerMark server={server()} />
                          </span>
                          <span class="server-menu-text">
                            <span class="server-menu-name">{server().name}</span>
                            <span
                              class="server-menu-place"
                              data-state={
                                server().kind === "local" ? "local" : unreachable() ? "unreachable" : server().state
                              }
                            >
                              {serverPlaceLabel(server(), t, unreachable())}
                            </span>
                          </span>
                          <Show when={server().notificationsMuted}>
                            <BellOff class="server-menu-muted size-3" aria-hidden="true" />
                          </Show>
                          <ChevronRight class="agent-context-submenu-chevron size-4" aria-hidden="true" />
                        </DropdownMenu.SubTrigger>
                        <DropdownMenu.Portal>
                          <DropdownMenu.SubContent
                            class="ui-action-menu agent-context-menu server-submenu"
                            aria-label={t("server.rail.actions")}
                          >
                            <ServerActionItems
                              menu={DropdownMenu}
                              server={server()}
                              trigger={() => trigger ?? null}
                              onSetMuted={props.onSetMuted}
                              onOpenNotificationSettings={props.onOpenNotificationSettings}
                              onOpenSettings={props.onOpenSettings}
                              onLeave={props.onLeave}
                              onDelete={props.onDelete}
                              canDelete={props.canDelete}
                              onRestart={props.onRestart}
                              canRestart={props.canRestart}
                              onRemove={props.onRemove}
                              canRemove={props.canRemove}
                              onHide={props.onHide}
                              canHide={props.canHide}
                              onOpenRemoteWindow={props.onOpenRemoteWindow}
                              canOpenRemoteWindow={props.canOpenRemoteWindow}
                            />
                          </DropdownMenu.SubContent>
                        </DropdownMenu.Portal>
                      </DropdownMenu.Sub>
                    );
                  }}
                </For>
                <HiddenServerFolderItem servers={props.hiddenServers ?? []} />
              </div>
              <Show when={props.onAdd}>
                <DropdownMenu.Item class="server-menu-add" onSelect={() => props.onAdd?.()}>
                  <span class="server-menu-add-circle" aria-hidden="true">
                    <Plus />
                  </span>
                  <span>{t(addServerLabel(props))}</span>
                </DropdownMenu.Item>
              </Show>
              <Show when={props.onCreateLocal}>
                {(onCreateLocal) => (
                  <DropdownMenu.Item class="server-menu-add" onSelect={() => onCreateLocal()()}>
                    <span class="server-menu-add-circle" aria-hidden="true">
                      <Plus />
                    </span>
                    <span>{t("server.local.createTitle")}</span>
                  </DropdownMenu.Item>
                )}
              </Show>
              <Show when={activeServer()}>
                {(server) => (
                  <>
                    <DropdownMenu.Separator />
                    <ServerActionItems
                      menu={DropdownMenu}
                      server={server()}
                      trigger={() => trigger ?? null}
                      onOpenSettings={props.onOpenSettings}
                      onLeave={props.onLeave}
                      onDelete={props.onDelete}
                      canDelete={props.canDelete}
                      onRestart={props.onRestart}
                      canRestart={props.canRestart}
                      onRemove={props.onRemove}
                      canRemove={props.canRemove}
                      onHide={props.onHide}
                      canHide={props.canHide}
                      onOpenRemoteWindow={props.onOpenRemoteWindow}
                      canOpenRemoteWindow={props.canOpenRemoteWindow}
                    />
                  </>
                )}
              </Show>
            </Show>
            <DropdownMenu.Separator />
            <ServerLayoutSubmenu menu={DropdownMenu} view={props.view} onViewChange={props.onViewChange} />
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu.Root>
      <ContextMenu.Root modal={false}>
        <ContextMenu.Trigger
          hidden
          ref={(element) => (anchor = element)}
          onContextMenu={(event) => {
            if (!activeServer()) event.preventDefault();
          }}
        />
        <ContextMenu.Portal>
          <ContextMenu.Content class="agent-context-menu" aria-label={t("server.rail.actions")}>
            <Show when={activeServer()}>
              {(server) => (
                <ServerActionItems
                  menu={ContextMenu}
                  server={server()}
                  trigger={() => trigger ?? null}
                  onSetMuted={props.onSetMuted}
                  onOpenNotificationSettings={props.onOpenNotificationSettings}
                  onOpenSettings={props.onOpenSettings}
                  onLeave={props.onLeave}
                  onDelete={props.onDelete}
                  canDelete={props.canDelete}
                  onRestart={props.onRestart}
                  canRestart={props.canRestart}
                  onRemove={props.onRemove}
                  canRemove={props.canRemove}
                  onHide={props.onHide}
                  canHide={props.canHide}
                  onOpenRemoteWindow={props.onOpenRemoteWindow}
                  canOpenRemoteWindow={props.canOpenRemoteWindow}
                />
              )}
            </Show>
          </ContextMenu.Content>
        </ContextMenu.Portal>
      </ContextMenu.Root>
    </>
  );
}
