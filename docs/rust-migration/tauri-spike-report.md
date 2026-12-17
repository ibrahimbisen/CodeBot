# Tauri 2 shell spike report (S11 early check)

Date 2026-12-08. Agent p2-tauri. macOS 26 (WKWebView), Tauri 2.13 (tauri-cli 2.10.1), Rust 2024.
Code: `crates/tauri-shell/` (Rust shell) and `crates/tauri-shell/web/` (Vite build + shim). Evidence: screenshots, now only in git history.

## Verdict: GO for the renderer on macOS (with a short fix list). Not proven yet: Windows, Linux, the embedded browser, real file drag-and-drop, real IME.

The current SolidJS renderer runs unchanged in WKWebView. The full App rendered (sidebar, chat, composer, popovers), Monaco, dockview and Kobalte work. The real preload (`src/preload/index.ts`, unmodified) runs on a 20-line `electron` shim and exposes 117 groups / 943 methods to `window.codebot`, with invoke and events going through Rust. The breaks found are small and known (below).

## What was built
- `web/vite.config.ts`: builds the renderer without electron-vite. `@codebot/*` packages are not linked in `node_modules` here, so they are aliased from each `package.json` `exports`. The `electron` import is aliased to the shim. Build takes about 6 s.
- `web/src/electron-shim.ts`: `ipcRenderer.invoke` calls the Tauri command `ipc_invoke(channel, args)`; `ipcRenderer.on` listens to one Tauri event `codebot://ipc` `{channel, value}`; `contextBridge.exposeInMainWorld` assigns on `window`; `webUtils.getPathForFile` returns a path from a map (empty for now).
- `src/main.rs`: `ipc_invoke` (answers `spike:ping`, `spike:emit`; every other channel rejects "not implemented") and `spike_report` (timing and probe results to JSON files). `SPIKE_MODE=mock|bridge|compat` picks the page.
- Modes: `mock` = real `App` on the preview mock `window.codebot` (`CodeBotPlayground`, `createMockCodeBot`). `bridge` = the real preload over Tauri invoke/events. `compat` = probe table plus manual panel.
- Not behind a runtime flag: it is a separate, unwired binary, so it cannot affect the Electron app.

Run: `node node_modules/vite/bin/vite.js build --config crates/tauri-shell/web/vite.config.ts`, then `CARGO_TARGET_DIR=... heavy-lock.sh cargo run -p codebot-tauri-shell` (`SPIKE_MODE=compat`, optional `SPIKE_REPORT_DIR=/tmp/x`). Bundle: `cd crates/tauri-shell && cargo tauri build [--debug] --bundles app`.

## Results of the compatibility sweep (55 automated probes: 43 pass, 7 warn, 5 fail at first run; after fixes 2 real fails left, both below)

| Area | Result |
| --- | --- |
| App shell | Renders fully (`app-shell-mock.jpg`, `help-menu-popover.jpg`). Fonts, tokens, colours, avatars, animations look right. |
| CSS | Pass: color-mix, oklch, light-dark, :has, backdrop-filter, text-wrap balance, field-sizing, scrollbar-gutter/width, container-type, anchor-name. `--codebot-*` tokens resolve. Tailwind 4 build output is fine. **Fail: `interpolate-size`** (used in `workflows.css`, `header-controls.css`; only affects height animation to `auto`: degrade gracefully). |
| Fonts | Inter Variable loads via @fontsource (lazy; `document.fonts.load` first). |
| Monaco 0.57 | Loads and renders in about 0.9 s (debug), TS language worker answers (module workers fine). Theme canvas colour probing works. |
| dockview 7 | Two groups, tabs render and lay out. |
| Kobalte (Solid 2 alpha) | Dialog and Select mount in portals with correct roles; the Help popover in the real app works. |
| JS APIs | Pass: structuredClone, toSorted, Object.groupBy, Promise.withResolvers, Set.union, Intl.Segmenter, startViewTransition, crypto.subtle, OffscreenCanvas, CompressionStream, CSS Highlight API, Popover, WebRTC, getUserMedia, webkit SpeechRecognition, Notification, IndexedDB, WebGL2. **Fail: `requestIdleCallback` is missing** (see fixes). |
| Chromium-only | Absent as expected: `showOpenFilePicker`, `userAgentData`, `EyeDropper`, `window.chrome`, `FileSystemObserver`. The renderer does not call the first three; `send-shortcut-preference.ts` reads `userAgentData` with a fallback (ok). |
| Clipboard | `navigator.clipboard.writeText` and `write(ClipboardItem)` and `execCommand('copy')` work **only inside a user gesture** (clicked button: pass; startup probe: NotAllowedError). `readText` is denied even in a gesture. 15 renderer files use `navigator.clipboard`; `clipboard.ts` already falls back to `execCommand`. |
| Keyboard | Real key events (typed text and Cmd+K sent through macOS) reach the page with correct `metaKey`. Default Tauri menu gives Cut/Copy/Paste/Select All shortcuts. |
| IME | Composition events and `isComposing` work synthetically. **Real IME (Japanese, Chinese) not tested** (no input source switch available). |
| Drag and drop | Synthetic DragEvent/DataTransfer works. **Real OS file drag not tested** (panel and `tauri://drag-drop` logger are in compat mode, so a person can try in 30 s). |
| File pickers | `<input type=file webkitdirectory>` is supported. No `showOpenFilePicker`; native dialogs need `tauri-plugin-dialog` in Rust. |
| storage / origin | `tauri://localhost`, secure context, localStorage ok. Not cross-origin isolated (no SharedArrayBuffer; renderer does not need it). |
| safeStorage and other main-only APIs | Not a webview issue: it lives in the main process. In Tauri it becomes Rust (`keyring` crate). The preload calls it only through IPC, so the shim needs no change. |

## What breaks, and the fix
1. **`requestIdleCallback` is undefined in WKWebView** (`src/renderer/src/completion-sound.ts:75`, unguarded). It threw during App start and blanked the app (the one real renderer break). The shell polyfills it in `main.tsx`; proper fix: guard it in the renderer (`globalThis.requestIdleCallback ?? setTimeout`). `perf-probes.ts` also uses it (bench only).
2. **`-webkit-app-region: drag/no-drag`** (16 CSS files, e.g. `window.css`) is Electron-only. In WKWebView it does nothing, so the custom title bar will not drag the window. Fix: `data-tauri-drag-region` on the drag areas, or one JS `mousedown` handler calling the window `startDragging()` for elements matching the existing CSS marker. Needs `core:window:allow-start-dragging` in the capability. The main window uses `titleBarStyle: hidden` plus a traffic-light inset, which maps to Tauri `titleBarStyle: "Overlay"` + `trafficLightPosition` (Tauri 2 has it); not tested.
3. **Clipboard**: keep the existing `execCommand` fallback; add `tauri-plugin-clipboard-manager` for `readText` and image/file reads. Programmatic writes outside a gesture (for example "copy" from a keyboard shortcut handled in main) must go through Rust.
4. **`webUtils.getPathForFile`**: WKWebView `File` objects carry no path. Use Tauri `onDragDropEvent` (gives absolute paths, and with `dragDropEnabled` the HTML5 file drop is replaced) and fill the shim's `droppedPaths` map by name+size. For pickers return paths from the dialog plugin. Used in `src/preload/index.ts:588` and `:1561`.
5. **`interpolate-size`**: progressive enhancement only.
6. **Security model**: Electron's `contextBridge` isolates the bridge object; Tauri has none, so the shim puts the API directly on `window` and `withGlobalTauri` exposes `__TAURI__`. Use a strict CSP, `core:default` only, and one `ipc_invoke` command with an allow-list of channels in Rust. Tauri capability scopes can then bound what the renderer may call.
7. **Windows (WebView2, Chromium) and Linux (WebKitGTK)** were not run. WebView2 should be easier than WKWebView; WebKitGTK is the risk (plan D5). Run the same compat mode there before deciding Linux support.
8. Not done: dynamic island, dock and PiP windows (transparent frameless windows, other HTML entry points), the browser webview (no CDP on WKWebView, see `browser-spike-report.md`), the other preloads (`team-webrtc.ts`, `browser-page.ts`), vibrancy/window glass. `syncAppearance({windowGlass: true})` ran without error but there is no glass effect (needs `window-vibrancy`/Tauri `windowEffects`).

## Measurements (this Mac, 8 GB, other agents running, so numbers are noisy)
| | Debug | Release (thin LTO, strip) |
| --- | --- | --- |
| .app bundle | 48 MB | **23 MB** (binary 23.8 MB, includes the 56 MB uncompressed renderer, compressed) |
| Binary only | 50.4 MB | 23.8 MB |
| Cold start to first App paint, mock data (process start to two animation frames) | 3.0 s (2 runs: 3.0, 3.0) | 2.8 to 3.4 s (3 runs) of which about 1.8 s is JS (a single 4.2 MB mock-bundle chunk, all locales split) |
| Memory 4 s after paint (app + 3 new WebKit processes: WebContent, Networking, GPU) | 430 to 580 MB | 352 to 538 MB (app 49 to 76 MB, WebKit 303 to 462 MB) |

For comparison, the installed Electron build is 539 MB on disk (it also ships the backend). I did not measure its memory or start (would disturb the running app). The Tauri start time includes the preview mock runtime, not the real Rust core, so treat 2.8 s as an upper bound for the shell cost; the renderer bundle is not optimised for this (the mock chunk is 4.2 MB).
First build of Tauri deps: 1 min 10 s debug, 2 min 36 s release.

## Go/no-go
- Go: continue S11 with the current renderer on macOS. Cost is low: one shim file plus the fixes 1 to 4.
- Before committing to the swap: (a) run compat mode on Windows and Linux; (b) real-input checks for file drag-and-drop and IME; (c) design the `ipc_invoke` dispatcher into the Rust core (the channel names come from `IPC_ENDPOINTS` in `@codebot/contracts`, 943 methods are already enumerated by the real preload); (d) the embedded browser stays the open risk (plan section B), independent of this result.
