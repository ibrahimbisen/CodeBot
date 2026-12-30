import type { RemoteDesktopErrorCode, RemoteDesktopSession, ServerSummary } from "@codebot/contracts/ipc";
import {
  AppWindow,
  ArrowLeft,
  Button,
  DropdownMenu,
  IconButton,
  LabelTooltip,
  LabelTooltipTrigger,
  Maximize2,
  Minimize2,
  Monitor,
  SlidersHorizontal,
  SlidingTabs,
  Volume2,
  VolumeX,
} from "@codebot/ui";
import { writeClipboardQuietly } from "@codebot/ui/clipboard";
import { AgentAvatar } from "@codebot/ui/features/agents/AgentAvatar";
import { useText } from "@codebot/ui/text";
import { type JSX, Portal } from "@solidjs/web";
import { createEffect, createMemo, createSignal, For, onSettled, Show, untrack } from "solid-js";
import { z } from "zod";
import { RemoteStreamMenuItems, type RemoteViewerCommand, type RemoteViewerInputMenu } from "./RemoteStreamMenu";
import { createRemoteFullscreen, type RemoteFullscreenBarItem, type RemoteFullscreenPort } from "./remote-fullscreen";
import { type RemoteStreamSettings, remoteStreamOverrides, remoteViewerSource } from "./remote-stream-settings";

interface RemoteDesktopWorkspaceProps {
  mount?: HTMLElement | undefined;
  testControls?: JSX.Element;
  fullscreen?: RemoteFullscreenPort | undefined;
  viewOnly?: boolean;
  onViewerState?: (state: ViewerState) => void;
  visible: boolean;
  platform: "darwin" | "win32" | "linux";
  server: ServerSummary;
  session: RemoteDesktopSession | undefined;
  connecting: boolean;
  connectionError: string | null;
  connectionErrorCode: RemoteDesktopErrorCode | null;
  onHide: () => void;
  onOpenInNewWindow?: (() => void) | undefined;
  ownWindow?: { onMoveBack: () => void; onClose: () => void } | undefined;
  onDisconnect: () => Promise<void>;
  onRetry: () => Promise<void>;
  onSelectDisplay: (serverId: string, displayId: string) => Promise<void>;
  streamSettings?: RemoteStreamSettings | undefined;
  onStreamSettingsChange?: ((settings: RemoteStreamSettings) => void) | undefined;
  /**
   * The viewer connects again by itself: the other computer restarts CodeBot to update (`update`) or only restarts
   * it (`restart`), or the connection dropped (`drop`).
   */
  reconnecting?: "update" | "restart" | "drop" | null | undefined;
}

type ViewerState = "idle" | "connecting" | "connected" | "error";
const STREAM_READY_TIMEOUT_MS = 60_000;
const viewerMessageSchema = z.object({
  source: z.literal("codebot-moonlight"),
  type: z.literal("viewer-state"),
  sessionId: z.string().min(1),
  state: z.enum(["connecting", "connected", "error"]),
  transport: z.enum(["p2p", "relay"]).optional(),
  message: z.string().optional(),
});
const viewerStatsSchema = z.object({
  source: z.literal("codebot-moonlight"),
  type: z.literal("viewer-stats"),
  sessionId: z.string().min(1),
  codec: z.string().max(16),
  fps: z.number().int().min(0).max(1000),
  kbps: z.number().int().min(0),
  width: z.number().int().min(0),
  height: z.number().int().min(0),
  path: z.enum(["p2p", "relay", ""]),
  rttMs: z.number().int().min(0).optional(),
  encoder: z.string().max(200).optional(),
});
type ViewerStats = z.infer<typeof viewerStatsSchema>;
const viewerNetworkSchema = z.object({
  source: z.literal("codebot-moonlight"),
  type: z.literal("viewer-network"),
  sessionId: z.string().min(1),
  home: z.boolean(),
});
/** The other computer shows its lock screen (`locked`), or it is unlocked again. The viewer streams again by itself. */
const viewerLockedSchema = z.object({
  source: z.literal("codebot-moonlight"),
  type: z.literal("viewer-locked"),
  sessionId: z.string().min(1),
  locked: z.boolean(),
  detail: z.string().max(300).optional(),
  /** The owner can allow the lock screen of a Mac from here. */
  allow: z.boolean().optional(),
});
const viewerLockPartSchema = z.object({
  source: z.literal("codebot-moonlight"),
  type: z.literal("viewer-lock-part"),
  sessionId: z.string().min(1),
  message: z.string().max(300).optional(),
});
const viewerCopiedSchema = z.object({
  source: z.literal("codebot-moonlight"),
  type: z.literal("viewer-copied"),
  sessionId: z.string().min(1),
  text: z.string().min(1).max(4_000_000),
});
const viewerInputSchema = z.object({
  source: z.literal("codebot-moonlight"),
  type: z.literal("viewer-input"),
  sessionId: z.string().min(1),
  known: z.boolean(),
  platform: z.string().max(32),
  relative: z.boolean(),
  locked: z.boolean(),
  armed: z.boolean(),
  secureAttention: z.boolean(),
});
type ViewerInput = z.infer<typeof viewerInputSchema>;
type ViewerOrder =
  | RemoteViewerCommand
  | { type: "allow-locked-access" }
  | { type: "input-options"; control: boolean; macShortcuts: boolean; actualSize: boolean };
const viewerAudioMessageSchema = z.object({
  source: z.literal("codebot-moonlight"),
  type: z.literal("viewer-audio"),
  sessionId: z.string().min(1),
  available: z.literal(true),
});
const [soundMuted, setSoundMuted] = createSignal(false);

export function RemoteDesktopWorkspace(props: RemoteDesktopWorkspaceProps) {
  const { t, errorMessage } = useText();
  const [viewerState, setViewerState] = createSignal<ViewerState>("idle");
  const [viewerError, setViewerError] = createSignal<string | null>(null);
  const [actionBusy, setActionBusy] = createSignal<"retry" | "disconnect" | "display" | null>(null);
  const [hostLocked, setHostLocked] = createSignal(false);
  const [lockedDetail, setLockedDetail] = createSignal<string | null>(null);
  const [lockPartNotice, setLockPartNotice] = createSignal<string | null>(null);
  const [lockedOffer, setLockedOffer] = createSignal(false);
  const [lockedConfirm, setLockedConfirm] = createSignal(false);
  const [soundAvailable, setSoundAvailable] = createSignal(false);
  const [viewerStats, setViewerStats] = createSignal<ViewerStats | null>(null);
  const [viewerInput, setViewerInput] = createSignal<ViewerInput | null>(null);
  const [homeNetwork, setHomeNetwork] = createSignal(false);
  let workspaceElement: HTMLElement | undefined;
  let viewerFrame: HTMLIFrameElement | undefined;
  let activeSessionId = "";

  const viewerSource = createMemo(() => {
    const session = props.session;
    if (!session) return undefined;
    const settings = untrack(() => props.streamSettings);
    if (!settings) return `${session.viewerUrl}#${session.viewerGrant}`;
    const display = session.displays.find((item) => item.id === session.selectedDisplayId) ?? session.displays[0];
    return remoteViewerSource(session.viewerUrl, session.viewerGrant, remoteStreamOverrides(settings, display));
  });
  const effectiveState = createMemo<ViewerState>(() => {
    if (props.connectionError) return "error";
    if (props.connecting) return "connecting";
    return viewerState();
  });
  const failureCode = createMemo<RemoteDesktopErrorCode | null>(
    () => props.connectionErrorCode ?? props.session?.errorCode ?? null,
  );
  const displays = createMemo(() => props.session?.displays ?? []);
  createEffect(
    () => props.visible,
    (visible) => {
      if (!workspaceElement) return;
      workspaceElement.inert = !visible;
      if (visible) requestAnimationFrame(() => workspaceElement?.focus());
    },
  );

  createEffect(
    () => ({ session: props.session, connecting: props.connecting, connectionError: props.connectionError }),
    ({ session, connecting, connectionError }) => {
      if (!session) {
        if (!connecting) {
          activeSessionId = "";
          setViewerState(connectionError ? "error" : "idle");
        }
        return;
      }
      if (session.id !== activeSessionId) {
        activeSessionId = session.id;
        setSoundAvailable(false);
        setViewerStats(null);
        setViewerInput(null);
        setLockPartNotice(null);
        setHomeNetwork(false);
        setHostLocked(false);
        setLockedOffer(false);
        setLockedConfirm(false);
        setViewerError(null);
        setViewerState(
          session.phase === "connected" ? "connected" : session.phase === "error" ? "error" : "connecting",
        );
      } else if (session.phase === "connected" || session.phase === "error") {
        setViewerState(session.phase);
      }
    },
  );

  createEffect(
    () =>
      props.session && !props.connecting && viewerState() === "connecting" && !hostLocked() ? props.session.id : null,
    (sessionId) => {
      if (!sessionId) return;
      const timer = setTimeout(() => {
        setViewerState("error");
        setViewerError(t("remoteDesktop.streamNotReady"));
        props.onViewerState?.("error");
      }, STREAM_READY_TIMEOUT_MS);
      return () => clearTimeout(timer);
    },
  );

  const [streamMenu, setStreamMenu] = createSignal<"header" | "native" | null>(null);
  let headerElement: HTMLElement | undefined;
  const fullscreen = createRemoteFullscreen({
    get port() {
      return props.fullscreen;
    },
    alive: () =>
      props.visible &&
      !props.testControls &&
      (Boolean(props.reconnecting) ||
        (props.server.state === "online" &&
          effectiveState() !== "error" &&
          !props.session?.errorCode &&
          (Boolean(props.session) || props.connecting))),
    barBottom: () => headerElement?.getBoundingClientRect().bottom ?? 0,
    focusViewer: () =>
      requestAnimationFrame(() => (viewerFrame?.isConnected ? viewerFrame : workspaceElement)?.focus()),
    onAction: (id) => {
      if (id === "stream") return changeStreamMenu(untrack(streamMenu) ? null : "native");
      if (id === "exit") return fullscreen.exit();
      if (id === "back") return leaveView();
      if (id === "window") return props.onOpenInNewWindow?.();
      if (id === "disconnect") return void disconnect();
      if (id === "sound") return toggleSound();
      if (id.startsWith("display:")) void selectDisplay(id.slice("display:".length));
    },
  });
  const leaveView = () => (props.ownWindow ? props.ownWindow.onMoveBack() : props.onHide());
  const backLabel = () => t(props.ownWindow ? "remoteDesktop.window.moveBack" : "remoteDesktop.backToCodeBot");
  const changeStreamMenu = (menu: "header" | "native" | null) => {
    if (menu === null && untrack(streamMenu) === "native") fullscreen.focusViewer();
    setStreamMenu(menu);
    fullscreen.menuOpenChange(menu !== null);
  };

  const barItems = createMemo<RemoteFullscreenBarItem[] | null>(
    () => {
      if (!fullscreen.native || !fullscreen.on() || props.testControls) return null;
      const item = (id: string, label: string, symbol: string, extra?: Partial<RemoteFullscreenBarItem>) => ({
        id,
        label,
        symbol,
        iconOnly: false,
        selected: false,
        enabled: true,
        ...extra,
      });
      const items: RemoteFullscreenBarItem[] = [];
      if (displays().length > 1)
        for (const display of displays())
          items.push(
            item(`display:${display.id}`, display.label, "display", {
              selected: display.id === props.session?.selectedDisplayId,
              enabled: actionBusy() === null,
            }),
          );
      if (props.streamSettings && props.onStreamSettingsChange)
        items.push(item("stream", t("remoteDesktop.stream.button"), "slider.horizontal.3", { iconOnly: true }));
      if (soundAvailable())
        items.push(
          item(
            "sound",
            soundMuted() ? t("remoteDesktop.unmuteSound") : t("remoteDesktop.muteSound"),
            soundMuted() ? "speaker.slash" : "speaker.wave.2",
            { iconOnly: true },
          ),
        );
      if (props.onOpenInNewWindow)
        items.push(item("window", t("remoteDesktop.window.open"), "macwindow.on.rectangle", { iconOnly: true }));
      items.push(
        item("exit", t("remoteDesktop.fullscreen.exit"), "arrow.down.right.and.arrow.up.left"),
        item("back", backLabel(), "arrow.left"),
        item("disconnect", t("remoteDesktop.disconnect"), "", { enabled: actionBusy() === null }),
      );
      return items;
    },
    { equals: (before, after) => JSON.stringify(before) === JSON.stringify(after) },
  );
  createEffect(barItems, (items) => {
    if (items) fullscreen.setBar(items);
  });

  const sendSoundState = () => {
    const session = props.session;
    if (!session) return;
    viewerFrame?.contentWindow?.postMessage(
      { source: "codebot-remote-desktop", type: "audio", muted: soundMuted() },
      viewerTargetOrigin(session.viewerUrl),
    );
  };

  /** The one notice that covers the stage. Only one shows at a time, and it hides the viewer page under it, so
   *  that the page's own status text (an older host draws its own "locked" text) never shows through. */
  const notice = createMemo(() => {
    if (props.reconnecting) return "reconnecting";
    if (props.server.state !== "online") return "offline";
    if (effectiveState() === "error" || props.session?.errorCode) return "error";
    if (hostLocked()) return "locked";
    if (effectiveState() === "connecting") return "connecting";
    return null;
  });

  const sendToViewer = (message: ViewerOrder) => {
    const session = props.session;
    if (!session) return;
    viewerFrame?.contentWindow?.postMessage(
      { source: "codebot-remote-desktop", ...message },
      viewerTargetOrigin(session.viewerUrl),
    );
  };
  const sendInputOptions = () =>
    sendToViewer({
      type: "input-options",
      control: !props.viewOnly,
      macShortcuts: props.streamSettings?.macShortcuts ?? true,
      actualSize: props.streamSettings?.actualSize ?? false,
    });
  createEffect(
    () => [props.viewOnly, props.streamSettings?.macShortcuts, props.streamSettings?.actualSize, viewerInput()],
    () => sendInputOptions(),
  );
  const sendViewerCommand = (command: RemoteViewerCommand) => {
    if (!props.viewOnly) sendToViewer(command);
  };
  const inputMenu = createMemo<RemoteViewerInputMenu | undefined>(() => {
    const input = viewerInput();
    if (!input) return undefined;
    const control = !props.viewOnly;
    const otherSystem = input.known && input.platform !== "darwin";
    return {
      macShortcuts: control && otherSystem && props.platform === "darwin",
      relativeMouse: control && input.relative,
      relativeMouseOn: input.locked || input.armed,
      keys: control && otherSystem,
      secureAttention: input.secureAttention,
    };
  });

  const toggleSound = () => {
    setSoundMuted((muted) => !muted);
    sendSoundState();
  };

  const keepViewerCopy = async (text: string, session: RemoteDesktopSession) => {
    if (props.viewOnly || document.activeElement !== viewerFrame) return;
    if (!(await writeClipboardQuietly(text))) return;
    viewerFrame?.contentWindow?.postMessage(
      { source: "codebot-remote-desktop", type: "copy-written", text },
      viewerTargetOrigin(session.viewerUrl),
    );
  };

  const receiveViewerState = (event: MessageEvent) => {
    const session = props.session;
    if (!session || event.source !== viewerFrame?.contentWindow || event.origin !== new URL(session.viewerUrl).origin) {
      return;
    }
    const stats = viewerStatsSchema.safeParse(event.data);
    if (stats.success) {
      if (stats.data.sessionId === session.id) setViewerStats(stats.data);
      return;
    }
    const network = viewerNetworkSchema.safeParse(event.data);
    if (network.success) {
      if (network.data.sessionId === session.id) setHomeNetwork(network.data.home);
      return;
    }
    const lock = viewerLockedSchema.safeParse(event.data);
    if (lock.success) {
      if (lock.data.sessionId === session.id) {
        setLockedDetail(lock.data.locked ? (lock.data.detail ?? null) : null);
        setHostLocked(lock.data.locked);
        const offer = lock.data.locked && lock.data.allow === true;
        setLockedOffer(offer);
        if (!offer) setLockedConfirm(false);
      }
      return;
    }
    const lockPart = viewerLockPartSchema.safeParse(event.data);
    if (lockPart.success) {
      if (lockPart.data.sessionId === session.id) setLockPartNotice(lockPart.data.message ?? null);
      return;
    }
    const copied = viewerCopiedSchema.safeParse(event.data);
    if (copied.success) {
      if (copied.data.sessionId === session.id) void keepViewerCopy(copied.data.text, session);
      return;
    }
    const input = viewerInputSchema.safeParse(event.data);
    if (input.success) {
      if (input.data.sessionId === session.id) setViewerInput(input.data);
      return;
    }
    const audio = viewerAudioMessageSchema.safeParse(event.data);
    if (audio.success) {
      if (audio.data.sessionId !== session.id) return;
      setSoundAvailable(true);
      sendSoundState();
      return;
    }
    const parsed = viewerMessageSchema.safeParse(event.data);
    if (!parsed.success || parsed.data.sessionId !== session.id) return;
    sendSoundState();
    sendInputOptions();
    setViewerState(parsed.data.state);
    props.onViewerState?.(parsed.data.state);
    setViewerError(
      parsed.data.state === "error" ? errorMessage(parsed.data.message, t("remoteDesktop.controlFailed")) : null,
    );
  };
  onSettled(() => {
    window.addEventListener("message", receiveViewerState);
    return () => window.removeEventListener("message", receiveViewerState);
  });

  const directPathText = () => {
    if (props.server.connectionPath === "tailscale") return "remoteDesktop.stats.tailscale";
    return homeNetwork() ? "remoteDesktop.stats.directHome" : "remoteDesktop.stats.direct";
  };
  const statsLine = (stats: ViewerStats) =>
    stats.encoder ? `${statsBase(stats)} · ${stats.encoder}` : statsBase(stats);
  const statsBase = (stats: ViewerStats) =>
    t("remoteDesktop.stats.line", {
      codec: stats.codec,
      fps: String(stats.fps),
      width: String(stats.width),
      height: String(stats.height),
      bitrate: (stats.kbps / 1000).toFixed(1),
      rtt:
        stats.rttMs === undefined
          ? t("remoteDesktop.stats.roundTripUnknown")
          : t("remoteDesktop.stats.roundTrip", { ms: String(stats.rttMs) }),
      path:
        stats.path === "p2p"
          ? t(directPathText())
          : stats.path === "relay"
            ? t("remoteDesktop.stats.relay")
            : t("remoteDesktop.stats.pathUnknown"),
    });

  async function retry() {
    if (actionBusy()) return;
    setActionBusy("retry");
    setViewerError(null);
    setViewerState("connecting");
    try {
      await props.onRetry();
    } catch (error) {
      setViewerState("error");
      setViewerError(errorMessage(error, t("remoteDesktop.startFailed")));
    } finally {
      setActionBusy(null);
    }
  }

  async function disconnect() {
    if (actionBusy()) return;
    setActionBusy("disconnect");
    setViewerError(null);
    try {
      await props.onDisconnect();
    } catch (error) {
      setViewerState("error");
      setViewerError(errorMessage(error, t("remoteDesktop.disconnectFailed")));
      setActionBusy(null);
    }
  }

  async function selectDisplay(displayId: string) {
    if (actionBusy() || displayId === props.session?.selectedDisplayId) return;
    setActionBusy("display");
    setViewerError(null);
    try {
      await props.onSelectDisplay(props.server.id, displayId);
    } catch (error) {
      setViewerState("error");
      setViewerError(errorMessage(error, t("remoteDesktop.switchDisplayFailed")));
    } finally {
      setActionBusy(null);
    }
  }

  return (
    <Portal mount={props.mount ?? document.body}>
      <main
        ref={(element) => (workspaceElement = element)}
        class={[
          "remote-desktop-workspace",
          `remote-desktop-workspace-${props.platform}`,
          { "remote-desktop-workspace-visible": props.visible },
          { "remote-desktop-workspace-fullscreen": fullscreen.on() },
        ]}
        style={{ "--remote-desktop-covered": `${fullscreen.covered()}px` }}
        aria-hidden={props.visible ? undefined : "true"}
        aria-label={t("remoteDesktop.workspaceLabel")}
        tabindex={-1}
      >
        <header
          ref={(element) => (headerElement = element)}
          class={[
            "remote-desktop-header",
            {
              "window-drag": !fullscreen.on(),
              "remote-desktop-header-revealed": fullscreen.on() && fullscreen.barShown(),
              "remote-desktop-header-under-native": fullscreen.on() && streamMenu() === "native",
            },
          ]}
        >
          <Show when={props.ownWindow && !fullscreen.on()}>
            <span class="remote-desktop-window-title">{props.server.name}</span>
          </Show>
          <Show when={!props.testControls}>
            <Show when={displays().length > 1}>
              <div
                class="no-drag remote-desktop-display-controls"
                aria-busy={actionBusy() === "display" ? "true" : undefined}
              >
                <SlidingTabs.Root
                  value={props.session?.selectedDisplayId ?? undefined}
                  activationMode="manual"
                  onChange={(displayId: string) => void selectDisplay(displayId)}
                >
                  <SlidingTabs.List class="remote-desktop-display-tabs" aria-label={t("remoteDesktop.displayLabel")}>
                    <For each={displays()}>
                      {(display) => (
                        <LabelTooltip
                          placement="bottom"
                          content={t("remoteDesktop.displayDetails", {
                            name: display.label,
                            width: display.width,
                            height: display.height,
                          })}
                        >
                          <LabelTooltipTrigger
                            as={SlidingTabs.Trigger}
                            value={display.id}
                            class="remote-desktop-display-tab"
                            disabled={actionBusy() !== null}
                          >
                            <Monitor size={13} aria-hidden="true" />
                            <span class="remote-desktop-display-tab-label">{display.label}</span>
                          </LabelTooltipTrigger>
                        </LabelTooltip>
                      )}
                    </For>
                  </SlidingTabs.List>
                </SlidingTabs.Root>
              </div>
            </Show>
            <div class="no-drag remote-desktop-actions">
              <Show when={props.streamSettings && props.onStreamSettingsChange ? props.streamSettings : undefined}>
                {(settings) => (
                  <DropdownMenu.Root
                    placement="bottom-end"
                    gutter={4}
                    open={streamMenu() !== null}
                    onOpenChange={(open) => changeStreamMenu(open ? "header" : null)}
                  >
                    <DropdownMenu.Trigger
                      as={IconButton}
                      type="button"
                      variant="ghost"
                      class="remote-desktop-stream-button"
                      label={t("remoteDesktop.stream.button")}
                    >
                      <SlidersHorizontal size={14} aria-hidden="true" />
                    </DropdownMenu.Trigger>
                    <DropdownMenu.Portal mount={workspaceElement ?? props.mount ?? document.body}>
                      <DropdownMenu.Content aria-label={t("remoteDesktop.stream.button")}>
                        <RemoteStreamMenuItems
                          settings={settings()}
                          onChange={(next) => props.onStreamSettingsChange?.(next)}
                          input={inputMenu()}
                          onViewerCommand={sendViewerCommand}
                          mount={workspaceElement ?? props.mount}
                        />
                      </DropdownMenu.Content>
                    </DropdownMenu.Portal>
                  </DropdownMenu.Root>
                )}
              </Show>
              <Show when={fullscreen.available() && !fullscreen.on()}>
                <IconButton
                  type="button"
                  variant="ghost"
                  class="remote-desktop-fullscreen-button"
                  label={t("remoteDesktop.fullscreen.enter")}
                  onClick={fullscreen.toggle}
                >
                  <Maximize2 size={14} aria-hidden="true" />
                </IconButton>
              </Show>
              <Show when={props.onOpenInNewWindow && !fullscreen.on()}>
                <LabelTooltip placement="bottom" content={t("remoteDesktop.window.open")}>
                  <LabelTooltipTrigger
                    as={IconButton}
                    type="button"
                    variant="ghost"
                    class="remote-desktop-new-window-button"
                    label={t("remoteDesktop.window.open")}
                    onClick={() => props.onOpenInNewWindow?.()}
                  >
                    <AppWindow size={14} aria-hidden="true" />
                  </LabelTooltipTrigger>
                </LabelTooltip>
              </Show>
              <Show when={soundAvailable()}>
                <IconButton
                  type="button"
                  variant="ghost"
                  class="remote-desktop-sound-button"
                  label={soundMuted() ? t("remoteDesktop.unmuteSound") : t("remoteDesktop.muteSound")}
                  aria-pressed={soundMuted() ? "true" : "false"}
                  onClick={toggleSound}
                >
                  {soundMuted() ? <VolumeX size={14} aria-hidden="true" /> : <Volume2 size={14} aria-hidden="true" />}
                </IconButton>
              </Show>
              <Show when={fullscreen.on()}>
                <Button
                  type="button"
                  class="remote-desktop-exit-fullscreen"
                  size="sm"
                  variant="ghost"
                  onClick={fullscreen.exit}
                >
                  <Minimize2 size={14} aria-hidden="true" />
                  {t("remoteDesktop.fullscreen.exit")}
                </Button>
              </Show>
              <Button
                type="button"
                class="remote-desktop-back-button"
                size="sm"
                variant="ghost"
                data-cuelume-tap="navigate"
                aria-label={backLabel()}
                onClick={leaveView}
              >
                <ArrowLeft size={14} aria-hidden="true" />
                <span class={props.ownWindow ? "remote-desktop-move-back-label" : undefined}>{backLabel()}</span>
              </Button>
              <Button
                type="button"
                class="remote-desktop-disconnect-button"
                size="sm"
                variant="ghost"
                disabled={actionBusy() !== null}
                loading={actionBusy() === "disconnect"}
                onClick={() => void disconnect()}
              >
                {t("remoteDesktop.disconnect")}
              </Button>
            </div>
          </Show>
          <Show when={props.testControls}>
            <div class="no-drag remote-desktop-actions">{props.testControls}</div>
          </Show>
        </header>
        <div class="remote-desktop-stage">
          <Show when={fullscreen.hintShown()}>
            <div class="remote-desktop-fullscreen-hint" role="status">
              {t("remoteDesktop.fullscreen.hint", { shortcut: fullscreen.shortcut })}
            </div>
          </Show>
          <Show when={viewerSource()}>
            {(source) => (
              <iframe
                ref={(element) => (viewerFrame = element)}
                class={["remote-desktop-viewer", { "remote-desktop-viewer-covered": notice() !== null }]}
                aria-hidden={notice() !== null ? "true" : undefined}
                title={t("remoteDesktop.viewerTitle")}
                scrolling="no"
                inert={props.viewOnly}
                tabindex={props.viewOnly ? -1 : undefined}
                src={source()}
                sandbox="allow-scripts allow-forms allow-same-origin allow-pointer-lock"
                allow="fullscreen; keyboard-map; clipboard-write"
                onLoad={() => setViewerState("connecting")}
                onError={() => {
                  setViewerState("error");
                  setViewerError(t("remoteDesktop.viewerLoadFailed"));
                  props.onViewerState?.("error");
                }}
              />
            )}
          </Show>
          <Show when={notice() === null ? lockPartNotice() : null}>
            {(message) => (
              <div class="remote-desktop-part-notice" role="status">
                {message()}
              </div>
            )}
          </Show>
          <Show when={props.streamSettings?.stats && effectiveState() === "connected" ? viewerStats() : null}>
            {(stats) => (
              <div class="remote-desktop-stats" role="status">
                {statsLine(stats())}
              </div>
            )}
          </Show>
          <Show when={props.reconnecting}>
            {(reason) => (
              <div class="remote-desktop-overlay" role="status" aria-live="polite">
                <AgentAvatar
                  seed={`${props.server.id}:remote-desktop-connecting`}
                  hue={215}
                  mood="connecting"
                  class="remote-desktop-connecting-avatar"
                />
                <strong>
                  {reason() === "update"
                    ? t("remoteDesktop.restartingTitle", { name: props.server.name })
                    : reason() === "restart"
                      ? t("remoteDesktop.restartingPlainTitle", { name: props.server.name })
                      : t("remoteDesktop.reconnectingTitle", { name: props.server.name })}
                </strong>
                <span>{t("remoteDesktop.reconnectingMessage", { name: props.server.name })}</span>
                <Show when={props.ownWindow}>
                  {(own) => (
                    <Button type="button" variant="ghost" onClick={() => own().onClose()}>
                      {t("common.close")}
                    </Button>
                  )}
                </Show>
              </div>
            )}
          </Show>
          <Show when={notice() === "offline"}>
            <DesktopEmptyState
              title={t("remoteDesktop.hostOfflineTitle")}
              message={t("remoteDesktop.hostOfflineMessage")}
              onClose={props.ownWindow?.onClose}
            />
          </Show>
          <Show when={notice() === "locked"}>
            <div class="remote-desktop-overlay" role="status" aria-live="polite">
              <strong>
                {lockedDetail() === null
                  ? t("remoteDesktop.lockedTitle", { name: props.server.name })
                  : props.server.name}
              </strong>
              <span>{lockedDetail() ?? t("remoteDesktop.lockedMessage")}</span>
              <Show when={lockedOffer() && !props.viewOnly}>
                <Show
                  when={lockedConfirm()}
                  fallback={
                    <Button type="button" size="sm" onClick={() => setLockedConfirm(true)}>
                      {t("remoteDesktop.lockedAllow")}
                    </Button>
                  }
                >
                  <span>{t("remoteDesktop.lockedAllowConfirm", { name: props.server.name })}</span>
                  <Button
                    type="button"
                    size="sm"
                    onClick={() => {
                      setLockedOffer(false);
                      setLockedConfirm(false);
                      sendToViewer({ type: "allow-locked-access" });
                    }}
                  >
                    {t("remoteDesktop.lockedAllowYes")}
                  </Button>
                  <Button type="button" size="sm" variant="outline" onClick={() => setLockedConfirm(false)}>
                    {t("common.cancel")}
                  </Button>
                </Show>
              </Show>
            </div>
          </Show>
          <Show when={notice() === "connecting"}>
            <div class="remote-desktop-overlay" role="status">
              <AgentAvatar
                seed={`${props.server.id}:remote-desktop-connecting`}
                hue={215}
                mood="connecting"
                class="remote-desktop-connecting-avatar"
              />
              <strong>{t("common.connecting")}</strong>
            </div>
          </Show>
          <Show when={notice() === "error"}>
            <div class="remote-desktop-overlay remote-desktop-error" role="alert">
              <Show
                when={failureCode() === "host_permissions_required"}
                fallback={
                  <>
                    <strong>{t("remoteDesktop.openFailed")}</strong>
                    <span>
                      {errorMessage(
                        props.connectionError ?? viewerError() ?? props.session?.message,
                        t("remoteDesktop.controlFailed"),
                      )}
                    </span>
                  </>
                }
              >
                <strong>{t("remoteDesktop.notSharingTitle", { name: props.server.name })}</strong>
                <span>{t("remoteDesktop.notSharingDescription")}</span>
              </Show>
              <div class="remote-desktop-overlay-actions">
                <Button variant="outline" type="button" loading={actionBusy() === "retry"} onClick={() => void retry()}>
                  {t("common.tryAgain")}
                </Button>
                <Show when={props.ownWindow}>
                  {(own) => (
                    <Button variant="ghost" type="button" onClick={() => own().onClose()}>
                      {t("common.close")}
                    </Button>
                  )}
                </Show>
              </div>
            </div>
          </Show>
        </div>
      </main>
    </Portal>
  );
}

function viewerTargetOrigin(viewerUrl: string): string {
  const origin = new URL(viewerUrl).origin;
  return origin === "null" ? "*" : origin;
}

function DesktopEmptyState(props: { title: string; message: string; onClose?: (() => void) | undefined }) {
  const { t } = useText();
  return (
    <div class="remote-desktop-overlay" role="status">
      <span class="remote-desktop-empty-mark">
        <Monitor aria-hidden="true" />
      </span>
      <strong>{props.title}</strong>
      <span>{props.message}</span>
      <Show when={props.onClose}>
        {(close) => (
          <Button variant="outline" type="button" onClick={() => close()()}>
            {t("common.close")}
          </Button>
        )}
      </Show>
    </div>
  );
}
