// Spike entry. ?mode=mock (default): real App on the preview mock window.codebot.
// ?mode=bridge: real src/preload/index.ts bundled with the Tauri electron shim; calls go to Rust `ipc_invoke`.
// ?mode=explorer: the mock app, but window.codebot.explorer is the real preload group, so the Files panel lists real
// files through Tauri `ipc_invoke` -> in-process codebot-workspace. Everything else stays mocked.
// ?mode=app: the real renderer entry (src/renderer/src/index.tsx) on the real preload over the shim, with no mock.
// Every call goes to Rust `ipc_invoke`; a channel that the shell does not answer yet rejects (see
// crates/tauri-shell/tools/tauri-ipc.md).
// ?mode=compat: WKWebView probe table. All modes report to Rust `spike_report` for measurement.
import { render } from "@solidjs/web";

import { installAppSchemes } from "./app-schemes";
import { installDropPaths } from "./drop-paths";
import { installEyeDropper } from "./eye-dropper";
import { installFileSaver } from "./file-saver";
import { installLocalPeople } from "./local-people";
import { handOverFirst } from "./mock-handover";
// Overlay windows (Dynamic Island, agent dock, Picture in Picture) when the shell has them on.
import { overlayGroups, useOverlayGroups } from "./overlays/groups";
import { isOverlaySurface, startOverlaySurface } from "./overlays/surface";
import { installPageDrags } from "./page-drags";
import { installPageRule } from "./page-rule";
import { installPlayerCopies } from "./player-copies";
import { webviewLabel } from "./tauri-global";
import { useVelmGroup, velmGroup } from "./velm-group";
import { markWebKitEngine } from "./webkit-engine";
import { installImeKeyNormalization } from "./webkit-keys";
import { installScrollFloor } from "./webkit-scroll-floor";
import { installWindowControls } from "./window-controls";
import { installWindowDrag } from "./window-drag";

// requestIdleCallback is guarded in the renderer now (completion-sound.ts), so no polyfill here.
// First: what the page rule needs, and what Windows and Linux need for the picture and file addresses, before any element
// exists.
installPageRule();
installAppSchemes();
installPlayerCopies();
markWebKitEngine();
installImeKeyNormalization();
installWindowDrag();
installWindowControls();
installDropPaths();
installPageDrags();
installScrollFloor();
installEyeDropper();
installFileSaver();
installLocalPeople();

const params = new URLSearchParams(location.search);
const mode = params.get("mode") ?? "mock";
const tauri = window.__TAURI__;
const listenTarget = webviewLabel() ?? "main";
const report = (kind: string, data: unknown) =>
  tauri?.core.invoke("spike_report", { kind, data: JSON.stringify(data) });
const root = document.getElementById("root");
if (!root) throw new Error("the page has no #root element");

async function startMock(realExplorer = false) {
  const [{ WindowBackdropBubbles }, { CodeBotPlayground }, { syncAppearance }, { syncLogoColor }] = await Promise.all([
    import("../../../../src/renderer/src/features/window/backdrop-bubbles"),
    import("../../../../src/renderer/src/preview/CodeBotPlayground"),
    import("../../../../src/renderer/src/appearance-choice"),
    import("../../../../src/renderer/src/logo-color"),
    import("../../../../src/renderer/src/styles.css"),
  ]);
  // The renderer reads window.codebot during start-up; the playground takes over this same mock.
  const { App } = await import("../../../../src/renderer/src/App");
  const { readChatWindowTarget } = await import("../../../../src/renderer/src/features/window/chat-window");
  const { createMockCodeBot } = await import("../../../../src/renderer/src/preview/mock-codebot");
  // The real island, dock and Picture in Picture groups (null while the shell has them off).
  const overlays = await overlayGroups();
  const velm = await velmGroup();
  let explorer: typeof window.codebot.explorer | undefined;
  if (realExplorer) {
    await import("../../../../src/preload/index");
    explorer = window.codebot.explorer;
  }
  const createMock: typeof createMockCodeBot = (options) => {
    const mock = createMockCodeBot(options);
    if (explorer) mock.api.explorer = explorer;
    if (overlays) useOverlayGroups(mock.api, overlays);
    if (velm) useVelmGroup(mock.api, velm);
    return mock;
  };
  const mocks = handOverFirst(createMock);
  window.codebot = mocks.first.api;
  const [{ installPointerFocusGuard }, { syncWindowZoom }, { startActionSounds }, { startRendererTiming }] =
    await Promise.all([
      import("@codebot/ui/pointer-focus"),
      import("../../../../src/renderer/src/window-zoom"),
      import("../../../../src/renderer/src/action-sounds"),
      import("../../../../src/renderer/src/renderer-timing"),
      import("katex/contrib/copy-tex"),
      import("../../../../src/renderer/src/selection-copy"),
    ]);
  installPointerFocusGuard();
  syncAppearance({ windowGlass: true });
  syncLogoColor();
  syncWindowZoom();
  startActionSounds();
  startRendererTiming();
  render(
    () => (
      <WindowBackdropBubbles>
        <CodeBotPlayground
          dependencies={{
            createMock: mocks.next,
            renderApp: () => <App chatWindow={readChatWindowTarget(location.search)} />,
          }}
        />
      </WindowBackdropBubbles>
    ),
    root,
  );
  await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
  await report("first-paint", { ms: performance.now(), mode });
}

async function startApp() {
  await import("../../../../src/preload/index");
  await import("../../../../src/renderer/src/index");
  await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
  await report("first-paint", { ms: performance.now(), mode });
}

/** The detached browser window (`&window=browser`, crates/tauri-shell/src/browser.rs): src/renderer/browser-window.html. */
async function startBrowserWindow() {
  document.title = "CodeBot Browser";
  await import("../../../../src/preload/index");
  await import("../../../../src/renderer/src/features/browser/browser-window");
}

async function startBridge() {
  await import("../../../../src/preload/index");
  if (!tauri) throw new Error("the bridge probe needs window.__TAURI__");
  const members = Object.entries(window.codebot);
  const groups = members.map(([name]) => name);
  const methodCount = members.reduce((n, [, v]) => n + (typeof v === "object" && v ? Object.keys(v).length : 1), 0);
  const results: Record<string, string> = {};
  const probe = async (label: string, f: () => Promise<unknown>) => {
    try {
      results[label] = `ok: ${JSON.stringify(await f()).slice(0, 120)}`;
    } catch (e) {
      results[label] = `rejected: ${String(e).slice(0, 160)}`;
    }
  };
  const raw = tauri.core.invoke;
  await probe("raw ipc_invoke spike:ping", () => raw("ipc_invoke", { channel: "spike:ping", args: [{ n: 1 }] }));
  await probe("raw ipc_invoke unknown channel", () => raw("ipc_invoke", { channel: "nope", args: [] }));
  const events: unknown[] = [];
  await probe("event round trip", async () => {
    await tauri.event.listen("codebot://ipc", (e) => events.push(e), { target: listenTarget });
    await raw("ipc_invoke", { channel: "spike:emit", args: [] });
    await new Promise((r) => setTimeout(r, 200));
    return events.length;
  });
  const text =
    `window.codebot installed by real preload: ${groups.length} top-level members, ~${methodCount} methods.\n` +
    Object.entries(results)
      .map(([k, v]) => `${k} -> ${v}`)
      .join("\n");
  root.innerHTML = `<pre style="color:#ddd;background:#111;padding:16px;font:13px ui-monospace">${text.replace(/</g, "&lt;")}</pre>`;
  await report("bridge", { groups: groups.length, methodCount, results });
}

async function startCompat() {
  await import("../../../../src/renderer/src/styles.css");
  const { runProbes } = await import("./compat");
  const probes = await runProbes();
  const counts = { pass: 0, warn: 0, fail: 0 };
  for (const p of probes) counts[p.status]++;
  const color = { pass: "#4ade80", warn: "#fbbf24", fail: "#f87171" } as const;
  root.innerHTML =
    `<div style="padding:12px;background:#0b0b0d;color:#ddd;font:12px ui-monospace;min-height:100vh"><h3>WKWebView compat: ${counts.pass} pass / ${counts.warn} warn / ${counts.fail} fail</h3>` +
    probes
      .map(
        (p) =>
          `<div><span style="color:${color[p.status]}">${p.status.toUpperCase().padEnd(4)}</span> [${p.group}] ${p.name} - ${p.detail.replace(/</g, "&lt;")}</div>`,
      )
      .join("") +
    "</div>";
  await report("compat", { ua: navigator.userAgent, counts, probes });
  installManualPanel();
}

const starters = {
  mock: () => startMock(),
  explorer: () => startMock(true),
  app: startApp,
  bridge: startBridge,
  compat: startCompat,
} as const;
// `?surface=` pages are overlay windows; `&window=browser` is the detached browser window.
const surface = params.get("surface");
const start = isOverlaySurface(surface)
  ? () => startOverlaySurface(surface, root, mode === "app")
  : params.get("window") === "browser"
    ? startBrowserWindow
    : (Object.entries(starters).find(([name]) => name === mode)?.[1] ?? startMock);
start().catch((e) => {
  root.innerHTML = `<pre style="color:#f88">${String(e?.stack ?? e)}</pre>`;
  void report("error", { message: String(e?.stack ?? e) });
});

// Manual / gesture probes: clipboard needs a user gesture; drag-drop and IME need real OS input.
function installManualPanel() {
  const panel = document.createElement("div");
  panel.style.cssText =
    "position:fixed;right:12px;top:12px;width:360px;padding:12px;background:#1b1b22;color:#ddd;font:12px ui-monospace;border:1px solid #444;border-radius:8px";
  panel.innerHTML = `<button id="clip" style="padding:6px 10px">Run clipboard probes (user gesture)</button>
    <div id="clipout" style="margin:6px 0;white-space:pre-wrap"></div>
    <div id="drop" style="height:70px;border:2px dashed #888;display:grid;place-items:center">drop files here</div>
    <div id="dropout" style="white-space:pre-wrap;margin:6px 0"></div>
    <input id="ime" placeholder="type / IME here" style="width:100%;padding:4px" />
    <div id="imeout" style="white-space:pre-wrap;margin:6px 0"></div>
    <div id="keys" style="white-space:pre-wrap"></div>`;
  document.body.append(panel);
  const $ = (id: string) => {
    const element = panel.querySelector<HTMLElement>(`#${id}`);
    if (!element) throw new Error(`the manual panel has no #${id} element`);
    return element;
  };
  $("clip").addEventListener("click", async () => {
    const { clipboardChecks } = await import("./compat");
    const out: import("./compat").Probe[] = [];
    await clipboardChecks(out);
    $("clipout").textContent = out.map((p) => `${p.status} ${p.name}: ${p.detail.slice(0, 80)}`).join("\n");
    await report("clipboard-gesture", out);
  });
  const log: unknown[] = [];
  const drop = $("drop");
  drop.addEventListener("dragover", (e) => e.preventDefault());
  drop.addEventListener("drop", (e) => {
    e.preventDefault();
    const files = [...(e.dataTransfer?.files ?? [])].map((f) => f.name);
    log.push({ html5: files, text: e.dataTransfer?.getData("text/plain") });
    $("dropout").textContent = JSON.stringify(log);
    void report("dnd", log);
  });
  void tauri?.event.listen(
    "tauri://drag-drop",
    (e) => {
      log.push({ tauri: e.payload });
      $("dropout").textContent = JSON.stringify(log);
      void report("dnd", log);
    },
    { target: { kind: "WebviewWindow", label: listenTarget } },
  );
  const imeLog: string[] = [];
  const ime = $("ime");
  for (const t of ["compositionstart", "compositionupdate", "compositionend"])
    ime.addEventListener(t, (e) => {
      imeLog.push(`${t}:${e instanceof CompositionEvent ? e.data : ""}`);
      $("imeout").textContent = imeLog.join(" ");
      void report("ime", imeLog);
    });
  const keys: string[] = [];
  window.addEventListener("keydown", (e) => {
    keys.push(`${e.metaKey ? "Cmd+" : ""}${e.ctrlKey ? "Ctrl+" : ""}${e.shiftKey ? "Shift+" : ""}${e.key}`);
    $("keys").textContent = `keydown: ${keys.slice(-8).join(" ")}`;
    void report("keys", keys);
  });
}
