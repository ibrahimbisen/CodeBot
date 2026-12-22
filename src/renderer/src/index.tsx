import { installPointerFocusGuard } from "@codebot/ui/pointer-focus";
import { render } from "@solidjs/web";
import "katex/contrib/copy-tex";
import "./selection-copy";
import { App } from "./App";
import { startActionSounds } from "./action-sounds";
import { syncAppearance } from "./appearance-choice";
import "./dev-worktree";
import { LivePageWindow } from "./features/live-pages/LivePageWindow";
import { readLivePageWindowTarget } from "./features/live-pages/live-page-window";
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
const livePageWindow = readLivePageWindowTarget(window.location.search);
syncAppearance({ windowGlass: livePageWindow === null });
syncLogoColor();
syncWindowZoom();
if (!livePageWindow) startActionSounds();
startRendererTiming();

render(
  () =>
    livePageWindow ? (
      <LivePageWindow target={livePageWindow} />
    ) : (
      <WindowBackdropBubbles>
        <App chatWindow={readChatWindowTarget(window.location.search)} />
      </WindowBackdropBubbles>
    ),
  root,
);
