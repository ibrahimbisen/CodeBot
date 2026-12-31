import { Badge, Button, Columns2, Eraser, IconButton, Plus, SquareTerminal, Trash2, X } from "@codebot/ui";
import { PanelResizer } from "@codebot/ui/components/PanelResizer";
import { onCloseTab } from "@codebot/ui/features/window/close-tab";
import { useText } from "@codebot/ui/text";
import { createEffect, createSignal, For, onSettled, Show } from "solid-js";
import { readPanelWidth, savePanelWidth } from "../../components/panel-width-storage";
import { setRemoteTerminalTexts } from "./remote-terminal-port";
import {
  activateTerminalPane,
  activateTerminalTab,
  clearTerminalPane,
  closeTerminalPane,
  closeTerminalTab,
  focusTerminalPane,
  hideTerminalPanel,
  MAX_SPLIT_PANES,
  mountTerminalPane,
  openTerminalTab,
  setTerminalTexts,
  splitTerminal,
  type TerminalTabState,
  terminalPane,
  terminalScope,
} from "./terminal-sessions";

const HEIGHT_KEY = "codebot:project-terminal-height";
const HEIGHT_DEFAULT = 280;
const HEIGHT_MIN = 120;
const HEIGHT_MAX = 900;

export function TerminalPanel(props: { scope: string; cwd: string | null }) {
  const { t } = useText();
  setTerminalTexts({
    exited: (code) => t("panel.terminal.exited", { code: code === null ? "?" : String(code) }),
    failed: (reason) => `${t("panel.terminal.failed")} ${reason}`,
  });
  setRemoteTerminalTexts({
    gap: t("panel.terminal.outputDropped"),
    refused: t("panel.terminal.inputRefused"),
    closed: t("panel.terminal.endedOnServer"),
    forbidden: t("panel.terminal.accessEnded"),
  });
  const [height, setHeight] = createSignal(readPanelWidth(HEIGHT_KEY, HEIGHT_DEFAULT, HEIGHT_MIN, HEIGHT_MAX));
  const state = () => terminalScope(props.scope);
  const activeTab = () => state()?.tabs.find((tab) => tab.key === state()?.activeTab);
  const activePane = () => state()?.activePane ?? null;
  const tabName = (tab: TerminalTabState) => {
    const first = terminalPane(tab.panes[0] ?? "");
    return t("panel.terminal.tabName", {
      shell: first?.shell || t("panel.terminal.label"),
      number: String(first?.number ?? ""),
    });
  };
  let panel: HTMLElement | undefined;
  onSettled(() =>
    onCloseTab("zone", (target) => {
      const tab = activeTab();
      if (!tab || !panel?.contains(target)) return false;
      closeTerminalTab(props.scope, tab.key);
      const next = terminalScope(props.scope)?.activePane;
      if (next) queueMicrotask(() => focusTerminalPane(next));
      return true;
    }),
  );
  let tabList: HTMLElement | undefined;
  createEffect(
    () => (state()?.open ? state()?.activeTab : undefined),
    () => {
      const frame = requestAnimationFrame(() =>
        tabList?.querySelector("[data-active]")?.scrollIntoView({ block: "nearest", inline: "nearest" }),
      );
      return () => cancelAnimationFrame(frame);
    },
  );
  const maxHeight = () => Math.max(HEIGHT_MIN, Math.min(HEIGHT_MAX, window.innerHeight - 160));

  return (
    <Show when={state()?.open}>
      <section
        ref={panel}
        class="terminal-panel"
        id="terminal-panel"
        aria-label={t("panel.terminal.label")}
        style={{ height: `${height()}px` }}
      >
        <PanelResizer
          class="terminal-panel-resizer"
          label={t("panel.terminal.resize")}
          controls="terminal-panel"
          direction="bottom"
          value={height()}
          defaultValue={HEIGHT_DEFAULT}
          min={HEIGHT_MIN}
          max={maxHeight}
          onResize={setHeight}
          onResizeEnd={(value) => savePanelWidth(HEIGHT_KEY, value)}
        />
        <header class="terminal-panel-bar">
          <nav ref={tabList} class="terminal-panel-tabs" aria-label={t("panel.terminal.tabs")}>
            <For each={state()?.tabs ?? []}>
              {(tab) => (
                /* biome-ignore lint/a11y/noStaticElementInteractions: Middle click is a mouse shortcut. The X button is the keyboard way to close. */
                <div
                  class="terminal-panel-tab"
                  data-active={tab.key === state()?.activeTab ? "" : undefined}
                  onMouseDown={(event: MouseEvent) => {
                    if (event.button === 1) event.preventDefault();
                  }}
                  onAuxClick={(event: MouseEvent) => {
                    if (event.button !== 1) return;
                    event.preventDefault();
                    closeTerminalTab(props.scope, tab.key);
                  }}
                >
                  <Button
                    variant="ghost"
                    size="sm"
                    aria-pressed={tab.key === state()?.activeTab ? "true" : "false"}
                    class="terminal-panel-tab-button"
                    onClick={() => {
                      activateTerminalTab(props.scope, tab.key);
                      const pane = terminalScope(props.scope)?.activePane;
                      if (pane) queueMicrotask(() => focusTerminalPane(pane));
                    }}
                  >
                    <SquareTerminal aria-hidden="true" />
                    {tabName(tab)}
                  </Button>
                  <IconButton
                    label={t("panel.terminal.closeTab")}
                    class="terminal-panel-tab-close"
                    size="icon-xs"
                    variant="ghost"
                    onClick={() => closeTerminalTab(props.scope, tab.key)}
                  >
                    <X />
                  </IconButton>
                </div>
              )}
            </For>
          </nav>
          <div class="terminal-panel-new-slot">
            <IconButton
              label={t("panel.terminal.new")}
              class="terminal-panel-new"
              size="icon-sm"
              variant="ghost"
              onClick={() => openTerminalTab(props.scope, props.cwd)}
            >
              <Plus />
            </IconButton>
          </div>
          <div class="terminal-panel-spacer" />
          <div class="terminal-panel-actions">
            <IconButton
              label={t("panel.terminal.split")}
              size="icon-sm"
              variant="ghost"
              disabled={(activeTab()?.panes.length ?? 0) >= MAX_SPLIT_PANES}
              onClick={() => splitTerminal(props.scope, props.cwd)}
            >
              <Columns2 />
            </IconButton>
            <IconButton
              label={t("panel.terminal.clear")}
              size="icon-sm"
              variant="ghost"
              disabled={activePane() === null}
              onClick={() => {
                const pane = activePane();
                if (pane) clearTerminalPane(pane);
              }}
            >
              <Eraser />
            </IconButton>
            <IconButton
              label={t("panel.terminal.kill")}
              class="terminal-panel-kill"
              size="icon-sm"
              variant="ghost"
              disabled={activePane() === null}
              onClick={() => {
                const pane = activePane();
                if (pane) closeTerminalPane(props.scope, pane);
              }}
            >
              <Trash2 />
            </IconButton>
            <span class="terminal-panel-divider" aria-hidden="true" />
            <IconButton
              label={t("panel.terminal.hide")}
              size="icon-sm"
              variant="ghost"
              onClick={() => hideTerminalPanel(props.scope)}
            >
              <X />
            </IconButton>
          </div>
        </header>
        <div class="terminal-panel-body">
          <Show when={activeTab()} keyed fallback={<p class="terminal-panel-empty">{t("panel.terminal.empty")}</p>}>
            {(tab) => (
              <div class="terminal-panel-split">
                <For each={tab.panes}>
                  {(pane) => (
                    <TerminalPaneView
                      pane={pane}
                      active={pane === activePane()}
                      onActivate={() => activateTerminalPane(props.scope, pane)}
                    />
                  )}
                </For>
              </div>
            )}
          </Show>
        </div>
      </section>
    </Show>
  );
}

function TerminalPaneView(props: { pane: string; active: boolean; onActivate: () => void }) {
  const { t } = useText();
  let container: HTMLDivElement | undefined;
  onSettled(() => {
    if (!container) return;
    const unmount = mountTerminalPane(props.pane, container);
    if (props.active) focusTerminalPane(props.pane);
    return unmount;
  });
  return (
    <section
      class="terminal-pane"
      data-active={props.active ? "" : undefined}
      aria-busy={terminalPane(props.pane)?.status === "starting" ? "true" : "false"}
      aria-label={t("panel.terminal.label")}
      onFocusIn={props.onActivate}
      onPointerDown={props.onActivate}
    >
      <div class="terminal-pane-body" ref={container} />
      <div class="terminal-pane-link" role="status">
        <Show when={terminalPane(props.pane)?.lost}>
          <Badge variant="secondary">{t("panel.terminal.reconnecting")}</Badge>
        </Show>
      </div>
    </section>
  );
}
