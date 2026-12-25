import { installPointerFocusGuard } from "@codebot/ui/pointer-focus";
import { installAnimationRelease } from "@codebot/ui/release-animations";
import { render } from "@solidjs/web";
import "katex/contrib/copy-tex";
import "./clipboard";
import "./selection-copy";
import "./selection-keeper";
import { App } from "./App";
import { startActionSounds } from "./action-sounds";
import { syncAppearance } from "./appearance-choice";
import "./dev-worktree";
import { LivePageWindow } from "./features/live-pages/LivePageWindow";
import { readLivePageWindowTarget } from "./features/live-pages/live-page-window";
import { RemoteWindowApp } from "./features/remote-desktop/RemoteWindowApp";
import { readRemoteWindowTarget } from "./features/remote-desktop/remote-window-target";
import { WindowBackdropBubbles } from "./features/window/backdrop-bubbles";
import { readChatWindowTarget } from "./features/window/chat-window";
import { syncLogoColor } from "./logo-color";
import { startRendererTiming } from "./renderer-timing";
import { syncWindowZoom } from "./window-zoom";
import "./styles.css";

const root = document.getElementById("root");

if (!root) {
  throw new Error("Renderer root element was not found.");
}

performance.mark("codebot:renderer-start");
if (__CODEBOT_PERF_PROBES__) {
  const { installRendererPerfProbes } = await import("./perf-probes");
  installRendererPerfProbes();
}
installPointerFocusGuard();
installAnimationRelease();
const livePageWindow = readLivePageWindowTarget(window.location.search);
const remoteWindow = readRemoteWindowTarget(window.location.search);
syncAppearance({ windowGlass: livePageWindow === null && remoteWindow === null });
syncLogoColor();
syncWindowZoom();
if (!livePageWindow && !remoteWindow) startActionSounds();
startRendererTiming();

render(
  () =>
    livePageWindow ? (
      <LivePageWindow target={livePageWindow} />
    ) : remoteWindow ? (
      <RemoteWindowApp target={remoteWindow} />
    ) : (
      <WindowBackdropBubbles>
        <App chatWindow={readChatWindowTarget(window.location.search)} />
      </WindowBackdropBubbles>
    ),
  root,
);
