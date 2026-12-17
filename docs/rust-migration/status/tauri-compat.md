# TAURI-COMPAT: the renderer on WebKit (Tauri shell, macOS)

Owner: TAURI-COMPAT. Scope: renderer fixes in `src/renderer` and `packages/ui`, which keep Electron's behaviour the
same, plus the shim gaps on the renderer side (`crates/tauri-shell/web/src`). Shell-side needs go to CORE3 through
`integration-health.md`. The island, the dock and Picture in Picture belong to ISLAND-DOCK.

## Result

Every screen that the preview mock can reach renders and works in WKWebView (macOS 27, WebKit.framework
22625.1.29). Each screen is compared with an Electron 45 (Chromium) twin of the same bundle and the same steps. Screens
differ by 0.05 to 1.16 % of their pixels: text anti-aliasing, the WebKit date format, KaTeX box metrics, and agent
avatar faces, which change at random moments. No control is missing in WebKit, and no step throws in WebKit only.

Eleven problems were found and fixed, all on the renderer and shim side:

- a WebKit custom-property bug that pushed the side panel off screen
- the chat jumping up when part of a message is drawn again (a WebKit layout pass for container queries)
- clipped glows and focus rings
- Enter-to-send firing during IME composition
- a crash on animated avatars
- avatars saved with the wrong type
- start-up hooks missing from the shim's mock mode
- no drop overlay while files hover
- drops landing at half the position on Retina screens
- dropped folders read as files (with CORE3's folder answer)
- no eyedropper in the colour picker (with CORE3's colour sampler)

The four shell requests are served by CORE3 (see the last section). The shim now uses the folder answer and the
colour sampler; in-page drag and drop still needs one drag by hand in a dev build.

Session of 2026-12-10 (new Mac, macOS 27, Retina screen). Two more problems were found and fixed:

- **Native file drops never reached the page in the shell.** The shim listened for Tauri's `tauri://drag-*` events
  with a bare label as the target. Tauri 2.13 sends drag events with `emit_to_window` / `emit_to_webview`, which match
  only `Window`, `Webview` or `WebviewWindow` targets, so no drop overlay showed and no drop arrived. The stand-in
  Tauri global of the WebKit host delivered to any target, so the WebKit-host check passed. Fixed: the shim listens
  with a `WebviewWindow` target, and the stand-in delivers drag events as Tauri does. `check-shell-drop` covers it
  in the real shell.
- **`test_compat` `a_missing_appearance_is_an_error`** (now `the_light_and_dark_appearances_are_found_by_name`)
  failed: AppKit of macOS 27 answers `+[NSAppearance appearanceNamed:]` for any name, with that name. The shell now
  asks only for the two system appearances (aqua, dark aqua).

## Run it

```sh
e2e/webkit/run.sh                         # all checks on .codebot-build/e2e/webkit/web-dist (built once if missing)
e2e/webkit/run.sh --build                 # rebuild the Tauri web bundle first (one heavy-lock call)
e2e/webkit/run.sh --dist <dir>            # use a bundle that is already built
e2e/webkit/run.sh --checks walk --walk chat,check-   # some checks; walk steps whose names start with these
e2e/webkit/run.sh --run-id R              # output to .codebot-build/e2e/webkit/R/
```

This is macOS only; on other systems it says so and exits 0. It needs Node 24 and the Electron cache of
`e2e/harness` (`~/Developer/.codebot-e2e-cache`).

On the OBC-Finish Mac, source the stream's environment first and run through the lock:
`. $OBC/data/tauri-compat/env.sh && $OBC/tools/heavy.sh e2e/webkit/run.sh ...`. It points the harness at folders inside
`$OBC`: the cache (`CODEBOT_E2E_CACHE`), the lock (`CODEBOT_E2E_HEAVY_LOCK`), the Electron of `node_modules`
(`CODEBOT_E2E_ELECTRON`, no download), and `TMPDIR` (the shell runs' temp homes and profiles) in
`$OBC/data/tauri-compat/`. The shell binary: `--shell $OBC/data/tauri-compat/shell-bin/codebot-tauri-shell` (a copy
kept by `$OBC/data/tauri-compat/build-retry.sh`, as the slot binaries are overwritten by other streams).

The Chromium twin renders at the scale of the WebKit side's screenshots (2 on a Retina screen, 1 otherwise), so the
screenshots have the same size on any Mac. The run writes `summary.md` and `result.json`, and exits 1 on any
failure. It opens no visible window and never takes the focus:

- The WebKit host (`wk-runner.swift`, compiled on demand) is a borderless window with alpha 0 that ignores the mouse.
  It sits behind all other windows, with WebKit's occlusion detection off so that `requestAnimationFrame` keeps running.
- The Chromium twin (`electron-host.cjs`) renders offscreen.

Both hosts load the bundle from `tauri://localhost`, as in the shell, with a non-persistent profile.

| Check | What it does | Fails when |
| --- | --- | --- |
| `source` | Scans `src/renderer/src`, `packages/{ui,i18n,contracts}/src` and `crates/tauri-shell/web/src` for 22 Chromium-only APIs (requestIdleCallback, File System Access, EyeDropper, keyboard map, SpeechRecognition, desktopCapturer, CloseWatcher, moveBefore, ImageDecoder, Temporal, scheduler, setSinkId, captureStream, popover=hint, …). | A hit is not listed in `expected.json` with a reason. |
| `css` | Lists every declaration, selector, `@media` and `@supports` in the source CSS and the built CSS. Asks both engines with `CSS.supports`. | WebKit drops something that Chromium keeps and `expected.json` does not explain it. |
| `api` | Builds a table of about 120 web APIs and their behaviours (Intl, media types, MediaRecorder, observers, clipboard, …) in both engines. | A difference is not listed in `expected.json`. |
| `media` | Records an oscillator with MediaRecorder (the default type and webm/opus, in 250 ms slices) and decodes the partial and the final blobs. | WebKit cannot decode the result (voice input would break). |
| `walk` | Runs the real app on the preview mock and walks every screen and dialog (`walk-screens.js`). It takes a screenshot plus layout and control lists, then compares WebKit with Chromium. It also runs functional `check-*` steps (below). | A step fails in WebKit only; a `check-*` step fails in either engine; WebKit logs a page error that Chromium does not; more than 1.5 % of the pixels differ; a control shows only in Chromium. |

The functional checks are:

- `check-engine-flag`
- `check-ime-enter`
- `check-side-panel-reveal`
- `check-chat-scroll-floor`: replaces a message row and a paragraph with copies, then opens agent settings, with the
  chat at its end; the chat must not move.
- `check-eye-dropper`: `EyeDropper` exists in both engines; in WebKit it asks the shell for the colour.
- `check-eye-dropper-button` (last, as it changes the chat colour): the chat colour picker in Settings > Appearance shows its
  eyedropper button in both engines; in WebKit a click puts the shell's colour into the hex field.
- `check-file-drag`: drives the shim's drag replay with a stand-in `window.__TAURI__` (`fake-tauri.js`, which is
  injected at document start in both hosts).
- `explorer-monaco-typing`: real key events through AppKit and Electron's `sendInputEvent`.

Known, explained differences are listed in `e2e/webkit/expected.json`, each with its reason.

## Inside the real shell

Since CORE3's M3, the walk also runs inside the real Tauri shell (`codebot-tauri-shell`, debug build), on the page
that the shell embeds (`crates/tauri-shell/web/dist`), in the rendering test mode (`e2e/webkit/shell-host.ts`):

- The windows render at alpha 0, ignore the mouse and stay behind every other window. A watcher fails the run if a
  shell window is ever visible or in front.
- Input goes through `shell_test_input` (AppKit events to the web view) and screenshots through `shell_test_snapshot`.
- Each run gets a temp home, data folder and profile. WebKit's store is removed when the shell quits, and the run
  checks that it is gone.
- Network goes only to 127.0.0.1, through the harness's egress proxy.
- The shell's effects are held back by its test mode and counted:
  - links open nothing;
  - the clipboard stays inside the app;
  - the open dialog answers a temp folder (`CODEBOT_SHELL_TEST_OPEN_PATHS`);
  - the save dialog answers a temp folder (`CODEBOT_SHELL_TEST_SAVE_DIR`).
- At the end the run stops the shell and kills anything left over.

```sh
e2e/webkit/run.sh --checks shell                     # the full walk in the shell (mock mode) and its Chromium twin
e2e/webkit/run.sh --checks shell --shell-mode app    # the real preload over electron-shim.ts (no twin)
e2e/webkit/run.sh --checks shell --shell-velm --walk velm,settings-velm   # with CODEBOT_VELM=1 and a copy of velmd
e2e/webkit/run.sh --checks walk --variant projects --walk projects          # harness-only bundles, see below
e2e/webkit/run.sh --checks walk --variant people --walk people
```

The shell embeds the page it was built with, so rebuild both first: `vite build` of `crates/tauri-shell/web`, then
`cargo build -p codebot-tauri-shell`. The summary warns when `web/dist` is newer than the shell. The shell runs only
once per user, so the check reports "blocked" while another shell is running.

The Chromium twin runs the same walk on the same `web/dist`, with the stand-in Tauri global. The shell is judged by the
same rules as the WebKit host (the `walk` row above). In `app` mode there is no twin: a step must not fail, and a page
error fails the run unless it comes from a channel that the Rust shell does not implement yet. Those channels are
listed in a note.

### Runs

| Run | What | Steps | Compared with Chromium | Result |
| --- | --- | --- | --- | --- |
| `shell-2` | full walk, mock mode, shell built 01:15 with the page of 01:15 | 90 | 78 screens, 0.05 to 1.16 % | pass; 8 steps skipped (two drags, the colour, three dark screens, the eyedropper button), waiting for the test hooks |
| `shell-velm-3` | `--shell-velm --walk velm,settings` | 15 | the settings screens | pass |
| `shell-app-2` | `--shell-mode app` | 17 | no twin, 16 shots | pass: no renderer error |
| `variant-projects-1` | WebKit host and Chromium, project shell on | 4 | 3 screens, 0.15 to 0.32 % | pass |
| `variant-people-1` | WebKit host and Chromium, People on | 16 | People screens 0.26 to 0.65 %, all screens at most 0.69 % | pass |
| `rowdrag-5` | `check-sidebar-row-drag` | 1 | 1 screen, 0.42 % | pass in both hosts |
| `compat-7` | all checks, WebKit host, new Mac (Retina), page of 2026-12-10 03:35 | 96 | 82 screens | source, css, api, media ok; walk failed only on screenshot sizes (Chromium 1x, WebKit 2x): fixed in `run.ts` |
| `compat-7b` | `--checks walk` after the scale fix | 96 | 82 screens, 0.02 to 0.92 % | pass; every `check-*` step ok in both hosts |
| `variant-projects-2` | `--variant projects --walk projects` | 3 | 3 screens, 0.04 to 0.08 % | pass |
| `shell-app-4` | `--shell-mode app`, real app (first run done), shell of 05:22 | 52 | no twin, 46 shots | pass: 51 ok, 1 skipped, no page error |
| `shell-first-run-1` | `--shell-mode app --shell-first-run` | 2 | no twin, 2 shots | screens ok; failed only on "the WebKit store was still there after the quit" (CORE3's `web_data.rs`, QA-E2E item) |
| `variant-people-2` | `--variant people --walk people` | 3 | 3 screens, 0.23 to 0.26 % | pass |

Not run yet: `shell-3`, the full walk with the test hooks in `test_compat.rs`. The hooks compile and pass clippy, but
the shell has not been rebuilt with them (see the handoff).

### The three hand checks

| Hand check | Now scripted as | Hosts |
| --- | --- | --- |
| Drag a sidebar row | `check-sidebar-row-drag` drags the first chat row onto the last one with page drag events (`dragstart`, `dragover`, `drop`, `dragend`). It checks that the row's drag carries `codebot-chat:<id>`, that the row is marked as dragging, and that the sidebar accepts the drag. After the drop it expects exactly one `move-agent` layout call, the "Moved … in …" announcement, and no drag marks left. `check-shell-page-drag` then sends a text drag through the shell's native drag destination: wry hands it to WebKit, and the page must get `dragenter`, `dragover` and `drop` with `text/plain`. | Chromium, WebKit host, shell |
| Drop a folder | `check-shell-drop`: a test drag with a folder and a file over the chat, through wry, `tauri://drag-*`, the shim and `shell_drop_path_kinds`. The drop overlay must show and then go, and the drop must carry the names with folders `true,false`. | shell |
| Pick a colour | `check-eye-dropper` and `check-eye-dropper-button`: the shell answers `#336699` (`CODEBOT_SHELL_TEST_PICK_COLOR`), and the button in Settings > Appearance > Chat color must put it into the hex field. | shell (the WebKit host uses the stand-in) |

One thing is still not covered: WebKit starting its own drag session from a real mouse drag in the page. That is
WebKit's code, the same as in Safari, and a test would need the shell to intercept the drag session (request 4 below,
optional).

### Screens added

| Screen | How | Result |
| --- | --- | --- |
| `projects-home`, `projects-create-dialog`, `projects-dock` | `--variant projects`: the project shell, which holds the dockview layout, is turned on in a harness-only bundle (`vite.variant.config.ts` changes `const projectShell = false` in `WorkspaceShell.tsx`). The walk creates a project from a folder and opens its dock view. | ok, 0.15 to 0.32 % |
| `people-sidebar`, `people-direct-unread`, `people-direct-online` | `--variant people`: `<App peopleEnabled />`. Electron's entry never turns People on either. The walk opens a direct chat with unread messages and one with an online person. | ok, 0.26 to 0.65 % |
| `velm-page`, `settings-velm` | in the shell with `--shell-velm`: the Velm rail button, the Velm iframe once loaded, and Velm's settings tab once velmd answers. There is no Chromium twin (the mock has no Velm group). | ok |
| `sidebar-row-drag` | the sidebar during the drag of `check-sidebar-row-drag`: the "Drag here to pin" zone and the drag card | ok, 0.42 % |
| `app-*` (16) | the real preload in the shell (`--shell-mode app`) | ok (see below) |

The project shell and People both replace the workspace sidebar, so each needs its own variant. The variant bundles
are built only by the harness (`.codebot-build/e2e/webkit/web-<variant>`); the app and the shell are unchanged.

### App mode (the real preload)

`shell-app-4` (2026-12-10, shell built 05:22): the real app now opens its workspace in the shell (the Rust core
answers most channels). The walk (`walk-app.js`) covers 52 steps: the boot screen, the shim checks
(`app-check-engine-flag`, `app-check-ime-enter`, `app-check-eye-dropper`), the sidebar search, filter and new menus,
the rail pages (Workflows, Threads, Usage, Library, Live Pages, Browsers, My computers), the help menu and its two
dialogs, the server menu and "Add a server", all 13 Settings tabs, all 14 server settings tabs, and the dark boot and
Settings screens. 51 passed, 1 skipped (CRM has no rail button in the real app; it is on only in the preview mock).
The page logged no error. Channels still missing: `agent:channels:list`, `host:get-analytics`,
`storage:get-library-folders`, `storage:get-usage`; failures with an answer: `auth:list-*` (signed out),
`projects:get`, `remote-desktop:check-setup`, `workflows:github-catalog` (not ready).

The shell host now writes a finished first run (`codebot-setup-v2.json`, as Electron's `writeSetupState`) into the
run's data folder in app mode, so the app opens its workspace. `--shell-first-run` leaves it out: the app then opens
its first run, and the walk shoots `app-first-run-choice` (as `app-boot`) and `app-first-run-subscription`
(`shell-first-run-1`). Screens checked by eye: no WebKit layout problem.

Earlier, `shell-app-2`: every step passed and the renderer threw nothing of its own. Its page errors (`browser:set-visible`,
`app:list-external-link-browsers`, `replies:get-rule`) all come from channels the Rust shell does not implement yet,
which are M4 work. The other channels it called and did not have: `agent:get-runtime-snapshot`, `agent:list`,
`agent:list-models`, `app:get-approval-automation`, `app:get-remote-network-route`, `app:list-installed-fonts`,
`auth:get-mobile-connect-link`, `auth:get-service-settings`, `auth:get-state`, `auth:list-account-sessions`,
`auth:list-mobile-connected-devices`, `auth:list-owner-transfers`, `bitwarden-connector:status`, `cloud-sync:status`,
`custom-agents:list`, `custom-providers:list`, `github-connector:status`, `host:get-analytics`, `host:get-status`,
`onepassword-connector:status`, `password-managers:list`, `projects:get`, `projects:list`, `projects:list-activity`,
`provider-runtimes:get-status`, `remote-desktop:list`, `servers:list`, `voice:get-model-statuses`,
`voice:get-server`, `voice:get-settings`, `voice:get-speech-model-status`, `voice:get-speech-settings`.

The app copes: the sidebar says "Connecting…", every Settings tab draws, and a toast says " needs your attention"
with an empty server name, because `servers:list` is missing.

The screenshots of these runs are removed from the repository. Git history has them in
`docs/rust-migration/status/shots/tauri-compat/`.

## Audit: Chromium-only APIs and behaviours

| Area | Where | WebKit | Status |
| --- | --- | --- | --- |
| `requestIdleCallback` | `src/renderer/src/completion-sound.ts:84`, `src/renderer/src/perf-probes.ts:142-169` (bench only) | missing | guarded before this work |
| `navigator.keyboard.getLayoutMap` | `src/renderer/src/features/conversation/voice-talk-key.ts:56-60` | missing | guarded; the talk key falls back to key codes |
| `ImageDecoder` (animated avatars) | `packages/ui/src/avatar-image.ts:23,64` | missing; the old code threw on GIF and animated WebP | **fixed**: guarded; WebKit keeps the first frame |
| `canvas.toBlob("image/webp")` | `packages/ui/src/avatar-image.ts:33` | WebKit cannot encode WebP and returns PNG; the avatar was saved as PNG bytes labelled `image/webp` | **fixed**: the type comes from the blob (`isAvatarMimeType`); Chromium still gives WebP |
| `EyeDropper` | `packages/ui/src/color-picker.tsx:184,390-398` | missing | guarded (the button hides); **now provided** in the shell on macOS by the shim (`eye-dropper.ts`, through CORE3's `shell_pick_color`). `check-eye-dropper` guards it. |
| File System Access, Web Speech, `desktopCapturer`, CloseWatcher, `moveBefore`, `userAgentData`, Temporal, `scheduler`, `setSinkId`, `captureStream`, MediaStreamTrackProcessor | none in the renderer | n/a | the `source` check keeps it that way (the only hits are the probe table in `crates/tauri-shell/web/src/compat.tsx`) |
| `structuredClone`, `Promise.withResolvers`, `Array.fromAsync`, `Set` methods, iterator helpers, `ResizeObserver`, `IntersectionObserver`, `ReadableStream` iteration, `AbortSignal.any`/`timeout`, `navigator.mediaDevices`, `MediaRecorder` | everywhere | present | `api` check: same as Chromium |
| `-webkit-app-region` | 40+ rules (for example `app-shell.css:893`, `header-layout.css:32`) | ignored by WebKit | handled by the shell: the Vite build mirrors it into `--codebot-app-region` and `window-drag.ts` starts the window drag |
| `user-select` | many | needs `-webkit-` | the Tauri build (lightningcss, target safari16) adds the prefix; verified in the built CSS |
| `overflow-clip-margin` | `agent-steps.css:4`, `messages.css:670`, `routine-schedule.css:81`, `app-shell.css:2080` | missing: glows and focus rings were cut at the box edge | **fixed**: `@supports not (overflow-clip-margin: 1px)` fallbacks (`agent-steps.css:11`, `messages.css:698`, `routine-schedule.css:84`, `app-shell.css:2083`) |
| `interpolate-size: allow-keywords` | `header-controls.css:205`, `workflows.css:104` | missing | accepted: the model picker and the workflow world snap to their new width instead of animating |
| `calc-size()` | `side-panel.css:236-238` | missing | already inside `@supports`; WebKit keeps the plain `min-width` |
| Registered custom property with `inherits: false`, changed by a transition | `side-panel.css` (`--side-panel-reveal`) | **WebKit bug**: children that set `--side-panel-reveal: inherit` keep a stale value. The side panel header stayed 360 px off to the side, and a `scrollIntoView` then scrolled `.app-frame-panes` by 252 px. | **fixed**: on WebKit only (`:root[data-codebot-engine="webkit"]`), the value passes through an unregistered, inherited helper property (end of `side-panel.css`). `check-side-panel-reveal` guards it. |
| Scroll position while a container-query container lays out | every scroller inside `.app-frame` (`container-type: inline-size`, `app-shell.css:7`) | **WebKit behaviour**: when new elements are inserted under a query container, WebKit first lays out without them, then styles them and lays out again. A scroller in between clamps its position to the shorter first layout and keeps it. In the chat, opening agent settings after a file preview moved the chat up by 52 px, and replacing a message row moved it to the top. Chromium keeps the position. Removing `container-type` from `.app-frame` makes it go away; `overflow-anchor`, `contain` and other containers do not. | **fixed** for the chat lists in the shim (`webkit-scroll-floor.ts`, below). `check-chat-scroll-floor` guards it. Other scrollers keep the WebKit behaviour; it shows only when content above the view is drawn again. |
| `:has()`, container queries, `backdrop-filter`, `color-mix()`, nesting, `@layer`, `@property`, view transitions, `text-wrap` | many | supported | `css` check: same as Chromium |
| IME: the Enter key that commits a composition | composer and every Enter-to-send field | WebKit sends `keyCode 229`, `key: "Enter"` and `isComposing: false`, so Enter-to-send fired mid-composition (Japanese, Chinese, Korean) | **fixed** in the shim: `webkit-keys.ts` reports such keys as `key: "Process"`, `isComposing: true`, before any page handler. `check-ime-enter` guards it. |
| `Intl.DateTimeFormat` with `dateStyle` and `timeStyle` | chat action markers, file previews | `Aug 19, 2026 at 4:44 AM`, where Chromium writes `Aug 19, 2026, 4:44 AM` (ICU locale data) | accepted (it moves the action marker text by about 6 px) |
| `Intl.supportedValuesOf("timeZone")` | time zone pickers | canonical names only (`Asia/Kolkata`, no `Asia/Calcutta`) | ok: `crates/core` `zone.rs` accepts both |
| MediaRecorder | voice input | default `audio/mp4; codecs=mp4a.40.2`, also webm/opus | ok: partial and final blobs decode (`media` check) |
| `navigator.clipboard.write` without user activation | Monaco (`BrowserClipboardService.installWebKitWriteTextWorkaround`) | refused; Monaco logs `ERR write` and an unhandled `Canceled` | accepted: only scripted clicks lack activation; real clicks have it. The app's own `writeClipboardText` falls back to `execCommand("copy")`. Not run against the real clipboard (it would overwrite the user's). |
| Monaco text input | explorer editor | WebKit has no EditContext, so Monaco uses its classic `textarea.inputarea` | ok: typing with real key events works (`explorer-monaco-typing`) |
| Kobalte listbox options | `@`-mention and `/` command pickers | Kobalte leaves out `aria-label` on macOS WebKit on purpose (a VoiceOver workaround for WebKit bug 209279); VoiceOver reads the text | accepted; the walk reports these as "named differently" |
| Scrollbars, fonts, `-webkit-font-smoothing`, focus rings | all screens | same look | screenshots compared |
| HTML5 drag and drop in the page | sidebar reorder (`createSidebarDragEngine.ts`), `QueuePanel.tsx`, `ServerRail.tsx`, explorer, library | Tauri's native drag handler took every drag | **served** by CORE3 (patched tauri-runtime-wry: drags without file paths go to WebKit). `check-sidebar-row-drag` covers the sidebar's drag code in every host, and `check-shell-page-drag` covers a drag through the shell's native drag destination. |
| Dropping files and folders | conversation drop overlay, composer, agent folders (`AgentFolders.tsx:66-76`), side thread (`ConversationSideThread.tsx:356-364`) | Tauri sends native drag events; the shim used to replay only the drop, at half the position on Retina screens. Its items had no folder entry: WebKit called every item a file (the side thread took a folder as an attachment, and agent folders refused it), Chromium gave none. | **fixed** in the shim (below), with CORE3's `shell_drop_path_kinds` for folders. `check-file-drag` guards it. |
| `ResizeObserver loop` warnings, `scrollIntoView`, `content-visibility` | lists and chat | same in both, apart from the side panel bug above | the walk sees no WebKit-only page errors |

## Screens

Tested on 2026-12-09 on the bundle built from this tree: run `compat-6` (all checks, 81 screens), and run
`compat-6c` for the `check-*` steps after the last change to the walk. Each screen was checked in both hosts with the
same steps. The pixel column shows the share of pixels that differ (pixelmatch, threshold 0.15). "Boxes moved" counts
elements whose box differs by more than 8 px, apart from the chat action marker (the date format).

The new checks were also run on the bundle from before the shim changes (`compat-6neg`, `compat-6neg2`):
`check-file-drag`, `check-eye-dropper` and `check-eye-dropper-button` fail there in WebKit, as they should.

The side-by-side screenshots of these screens are removed from the repository; git history has them.

| Screen | WebKit | Pixels differing | Notes |
| --- | --- | --- | --- |
| `check-engine-flag` | ok | check |  |
| `check-ime-enter` | ok | check |  |
| `check-side-panel-reveal` | ok | check |  |
| `check-file-drag` | ok | check |  |
| `check-eye-dropper` | ok | check |  |
| `check-chat-scroll-floor` | ok | check |  |
| `chat-home` | ok | 0.53 % | 2 boxes moved > 8 px |
| `chat-message-actions` | ok | 0.57 % | 4 boxes moved > 8 px |
| `chat-more-actions-menu` | ok | 0.49 % | 4 boxes moved > 8 px |
| `chat-model-picker` | ok | 0.63 % | 1 options named by text (Kobalte), 9 boxes moved > 8 px |
| `chat-pinned-messages` | ok | 0.53 % | 2 boxes moved > 8 px |
| `chat-add-to-prompt-menu` | ok | 0.48 % | 2 boxes moved > 8 px |
| `chat-composer-mention` | ok | 0.79 % | 3 options named by text (Kobalte), 2 boxes moved > 8 px |
| `chat-composer-slash` | ok | 0.84 % | 26 options named by text (Kobalte), 2 boxes moved > 8 px |
| `chat-tasks-expanded` | ok | 0.42 % | 2 boxes moved > 8 px |
| `chat-file-preview-markdown` | ok | 0.48 % | 4 boxes moved > 8 px |
| `chat-file-preview-code` | ok | 0.47 % | 4 boxes moved > 8 px |
| `chat-side-panel` | ok | 0.46 % | 2 boxes moved > 8 px |
| `chat-agent-settings` | ok | 0.49 % | 11 boxes moved > 8 px |
| `chat-new-thread` | ok | 0.23 % | 1 boxes moved > 8 px |
| `sidebar-search` | ok | 0.45 % | 3 boxes moved > 8 px |
| `sidebar-filter-menu` | ok | 0.44 % | 3 boxes moved > 8 px |
| `sidebar-new-menu` | ok | 0.44 % | 3 boxes moved > 8 px |
| `sidebar-edit-tabs` | ok | 0.43 % | 3 boxes moved > 8 px |
| `sidebar-agent-context-menu` | ok | 0.47 % | 3 boxes moved > 8 px |
| `page-workflows` | ok | 0.37 % | 5 boxes moved > 8 px |
| `page-threads` | ok | 0.28 % |  |
| `page-usage` | ok | 0.24 % |  |
| `page-library` | ok | 0.62 % |  |
| `page-live-pages` | ok | 0.05 % |  |
| `page-browsers-u` | ok | 0.15 % |  |
| `page-my-computers` | ok | 0.19 % |  |
| `page-crm` | ok | 0.07 % |  |
| `rail-more-menu` | ok | 0.46 % |  |
| `page-providers` | ok | 0.46 % |  |
| `rail-help-menu` | ok | 0.45 % |  |
| `help-report-problem` | ok | 0.43 % |  |
| `help-send-feedback` | ok | 0.42 % |  |
| `rail-server-menu` | ok | 0.45 % |  |
| `server-add` | ok | 0.53 % |  |
| `settings-general` | ok | 0.70 % |  |
| `settings-appearance` | ok | 0.54 % |  |
| `settings-notifications` | ok | 0.42 % |  |
| `settings-voice` | ok | 0.39 % |  |
| `settings-keyboard` | ok | 0.36 % |  |
| `settings-profile` | ok | 0.54 % |  |
| `settings-cloud-sync` | ok | 0.34 % |  |
| `settings-mobile-connect` | ok | 0.33 % |  |
| `settings-app-behavior` | ok | 0.39 % |  |
| `settings-dynamic-island` | ok | 0.41 % |  |
| `settings-agent-dock` | ok | 0.40 % |  |
| `settings-updates` | ok | 0.46 % |  |
| `settings-advanced-features` | ok | 0.39 % |  |
| `server-settings-general` | ok | 0.41 % |  |
| `server-settings-providers` | ok | 0.37 % |  |
| `server-settings-personality` | ok | 0.32 % |  |
| `server-settings-agent-defaults` | ok | 0.39 % |  |
| `server-settings-memory` | ok | 0.35 % |  |
| `server-settings-vault` | ok | 0.32 % |  |
| `server-settings-browser-profiles` | ok | 0.33 % |  |
| `server-settings-members` | ok | 0.42 % |  |
| `server-settings-sharing` | ok | 0.41 % |  |
| `server-settings-permissions` | ok | 0.31 % |  |
| `server-settings-audit-log` | ok | 0.56 % | 52 boxes moved > 8 px |
| `server-settings-storage` | ok | 0.91 % |  |
| `server-settings-remote-desktop` | ok | 0.42 % |  |
| `server-settings-import` | ok | 0.34 % |  |
| `server-settings-transfer` | ok | 0.52 % |  |
| `server-settings-local-servers` | ok | 0.60 % |  |
| `server-settings-experimental` | ok | 0.33 % |  |
| `explorer-tree` | ok | 0.61 % |  |
| `explorer-markdown-preview` | ok | 1.16 % | 59 boxes moved > 8 px |
| `explorer-markdown-source-monaco` | ok | 1.06 % | 34 boxes moved > 8 px, only in Chromium: textarea: |
| `explorer-monaco-tsx` | ok | 0.92 % | 20 boxes moved > 8 px, only in Chromium: textarea: |
| `explorer-monaco-typing` | ok | 0.58 % | 7 boxes moved > 8 px, only in Chromium: textarea: |
| `explorer-changes-diff` | ok | 0.66 % | only in Chromium: textarea: |
| `chat-markdown-math-table-code` | ok | 0.60 % | 16 boxes moved > 8 px |
| `agent-settings-skills` | ok | 0.31 % | 29 boxes moved > 8 px |
| `advanced-settings-all-on` | ok | 0.41 % |  |
| `advanced-page-schedule` | ok | 0.18 % |  |
| `advanced-page-marketplace` | ok | 0.57 % |  |
| `advanced-new-channel` | ok | 0.19 % | 40 boxes moved > 8 px |
| `advanced-chat-app-connections` | ok | 0.14 % |  |
| `advanced-agent-routines` | ok | 0.61 % | 31 boxes moved > 8 px |
| `dark-chat-home` | ok | 0.58 % | 23 boxes moved > 8 px |
| `dark-model-picker` | ok | 0.69 % | 1 options named by text (Kobalte), 31 boxes moved > 8 px |
| `dark-page-usage` | ok | 0.24 % |  |
| `check-eye-dropper-button` | ok | check | run `compat-6c` |

Walked later (see "Inside the real shell"):

- dockview layouts, in a harness-only bundle with the project shell on. It is off in the app itself, in Electron too
  (`WorkspaceShell.tsx:66`, `const projectShell = false`).
- the Velm tab, in the shell with `CODEBOT_VELM` and velmd. The preview mock in the WebKit host has no Velm group.
- People and direct messages, in a harness-only bundle with `peopleEnabled`. The Electron entry never turns it on
  either (`src/renderer/src/index.tsx:37`).

Not walked: pricing (no path in the UI).

The island, the dock and Picture in Picture belong to ISLAND-DOCK. The `advanced-*` screens first turn on every switch in
Settings > Advanced features, so that the schedule, marketplace, new channel, chat app connections and routines screens
can be walked.

## Fixes

Renderer (Electron unchanged):

- `packages/ui/src/features/conversation/styles/side-panel.css`: the WebKit-only pass-through for
  `--side-panel-reveal`. It is active only under `data-codebot-engine="webkit"`, which only the shim sets.
- `packages/ui/src/features/conversation/styles/agent-steps.css`, `messages.css`, `routine-schedule.css`,
  `src/renderer/src/styles/app-shell.css`: `@supports not (overflow-clip-margin: 1px)` fallbacks. Chromium supports
  the property, so these rules never apply there.
- `packages/ui/src/avatar-image.ts`: `ImageDecoder` is used only when it exists, and the stored type comes from the
  encoded blob.

Shim (`crates/tauri-shell/web/src`):

- `webkit-engine.ts`: sets `data-codebot-engine="webkit"` on `<html>` in WebKit (WKWebView, WebKitGTK).
- `webkit-keys.ts`: the IME Enter fix.
- `main.tsx`: the mock start runs the same start-up hooks as the Electron renderer:
  - `installPointerFocusGuard`
  - `syncAppearance({ windowGlass })`
  - `syncLogoColor`
  - `syncWindowZoom`
  - `startActionSounds`
  - `startRendererTiming`
  - KaTeX `copy-tex`
  - `selection-copy`
- `webkit-scroll-floor.ts` (WebKit only): keeps each chat list (`.virtual-chat-list` in `.conversation-scroll` and
  `.direct-message-list`) at least as tall as its rows were at the last finished layout, through an inline
  `min-height`. The first, shorter layout pass can then no longer clamp the scroll position. A `ResizeObserver` on the
  list and its rows, and a `MutationObserver` on its children, update the height after every real change, so that
  real shrinking still clamps at once, as in Chromium. Lists with a fixed height (virtualized chats) are left alone.
- `drop-paths.ts`:
  - Replays Tauri's `tauri://drag-enter/-over/-leave/-drop` as HTML5 `dragenter`, `dragover`, `dragleave` and `drop`,
    with `relatedTarget` set as browsers set it. Drop overlays now show while files hover, and the drop lands where
    they show.
  - Fixes the drop position on Retina screens: WKWebView and WebKitGTK give CSS pixels, and only WebView2 gives device
    pixels (wry 0.58.2 `wkwebview/drag_drop.rs` and `webview2/drag_drop.rs`).
  - Asks the shell which dropped paths are folders (`shell_drop_path_kinds`) before the drop, and makes
    `webkitGetAsEntry()` of those items answer `isDirectory` as Electron does. Folders can be dropped on the agent
    folders list again, and the side thread no longer takes a folder as a file attachment.
  - Listens with a `WebviewWindow` target (`{ kind: "WebviewWindow", label }`): Tauri's drag events match no bare
    label (2026-12-10; before, the shell got no drop at all).
  - `drop-paths.dom.test.ts` covers the payload parsing, the units, the folder answer and the listener target.
- `eye-dropper.ts` (macOS shell only): `window.EyeDropper` on top of `shell_pick_color`; a cancel is an `AbortError`,
  as in Chromium (`eye-dropper.dom.test.ts`).

Harness (`e2e/webkit/`):

- `run.ts` and `run.sh`: the checks above.
- `wk-runner.swift`: the WebKit host. It adds `--appearance`, `--init`, and the trusted `click` and `type` commands
  through AppKit. After a trusted click, the pointer is parked in the bottom-left corner (`leave`), so that hover
  styles do not carry over to later screens.
- `electron-host.cjs` and `electron-preload.cjs`: the twin, with the same commands.
- Drivers: `walk-lib.js`, `walk-screens.js`, `css-audit.ts`, `api-surface.js` and `media-probe.js`.
- `walk-lib.js` records the scroll positions of the chat, the panes and the trees with each layout, so that a moved
  scroll position can be traced to the step that moved it.
- `compare.ts`: aligns layouts, ignoring generated ids and clock times, and matches controls whose names differ by
  their position.
- `fake-tauri.js`: the stand-in Tauri global. It answers `shell_drop_path_kinds` (a path without an extension is a
  folder) and `shell_pick_color`.
- `expected.json`: the accepted differences.

## Shell requests (CORE3, in `integration-health.md`)

The four requests of 2026-12-09 are served by CORE3:

1. **A test mode that renders, plus `shell_test_snapshot`** (`test_render.rs`). The shell check uses it.
2. **In-page drag and drop**: tauri-runtime-wry is patched so that a drag without file paths goes to WebKit.
   `check-shell-page-drag` checks it through the shell's drag destination.
3. **Folder drops**: `shell_drop_path_kinds`, used by `drop-paths.ts`. The shell answers only for the paths of the
   last native drop; when it refuses, the shim leaves `webkitGetAsEntry()` to WebKit, as before. `check-shell-drop`
   checks it.
4. **Eyedropper**: `shell_pick_color`, used by `eye-dropper.ts`.

The request of 2026-12-10 01:20 asked for test hooks for the walk inside the shell. CORE3 agreed and had TAURI-COMPAT
write them in its own file, `crates/tauri-shell/src/test_compat.rs`. They work only in the rendering test mode, with one
handler line each in `main.rs`:

1. `shell_test_drag {phase, x, y, paths?, text?}`: a drag from outside the app is given to the calling web view's
   drag destination methods (`draggingEntered:`, `draggingUpdated:`, `draggingExited:`, `prepareForDragOperation:`,
   `performDragOperation:`, `concludeDragOperation:`). It uses a test `NSDraggingInfo` (`CodebotTestDraggingInfo`,
   every method of the protocol) on a private pasteboard (`pasteboardWithUniqueName`, never the clipboard) and
   releases the pasteboard 5 s after the drop. No drag session starts, and the pointer is not used.
2. `shell_pick_color` in the test mode answers `CODEBOT_SHELL_TEST_PICK_COLOR` (`#rrggbb`, or `cancel` for null).
   This is one line in `color_pick.rs`, approved by the manager for SHELL-FEAT. When the variable is unset, it gives
   the same refusal as before.
3. `shell_test_appearance {dark}`: sets `NSApp.appearance` (dark aqua, aqua, or the system's for null) and answers the
   effective appearance of the app and of the calling window.
4. Optional, not done: an in-page drag source. The shell would intercept the drag session that WebKit starts on a
   mouse drag, so that a real in-page drag could be tested. See the open request.

Unit tests: `cargo test -p codebot-tauri-shell test_compat` (the drag data and points, the test colour, the phases,
the private pasteboard and the appearance names).

## Follow-ups

- Rerun `e2e/webkit/run.sh --checks shell --shell-mode app` as IPC groups land. The note lists the channels that the
  shell does not implement yet, and any other page error fails the run.
- Optional: the in-page drag source in the shell (request 4 above). Until then, WebKit starting its own drag from a
  real mouse drag is the only part of the three hand checks that is not scripted.

## Handoff (2026-12-10, work paused by the manager)

Done:

- The walk inside the real shell runs: `e2e/webkit/shell-host.ts`, `shell-runner.js`, the `shell` check in `run.ts`
  (with `--shell-mode app` and `--shell-velm`), and `walk-app.js`.
- Harness-only variants: `vite.variant.config.ts`.
- New walk sections: projects, People and Velm. `check-sidebar-row-drag` in every host, `check-shell-drop`,
  `check-shell-page-drag`, and the colour and dark steps in the shell.
- A walk that dies before its first step is recorded as a failed step.
- The page errors keep their messages.

In progress:

- `crates/tauri-shell/src/test_compat.rs` (new, staged): `shell_test_drag`, `shell_test_appearance` and
  `pick_answer`, wired with `mod test_compat;` and two handler lines in `main.rs`, plus one line in
  `color_pick.rs::shell_pick_color`. It compiles and clippy is clean.
- After the last fix (`named_appearance` compares the appearance's own name), its unit tests were not rerun.
- `shell-host.ts` now also sets `CODEBOT_SHELL_TEST_SAVE_DIR`, sets `CODEBOT_SHELL_TEST_OPEN_PATHS` and counts the
  `[shell-effect]` lines.
- The walk waits for `prefers-color-scheme: dark` before the dark screens.

Next, in order:

1. `cargo test -p codebot-tauri-shell --offline test_compat`.
2. Rebuild `crates/tauri-shell/web/dist` and the shell. The steps are in the script
   `/private/tmp/claude-501/s/091829126090/scratchpad/pipeline.sh`, which may be gone after a reboot.
3. `e2e/webkit/run.sh --checks shell --run-id shell-3`. The 8 skipped steps must now run and pass. If they fail,
   debug `check-shell-drop`, `check-shell-page-drag`, the dark screens, and the two eyedropper checks.
4. `--shell-mode app` and `--shell-velm --walk velm,settings-velm`. `settings-velm` now waits until Velm's settings
   load.
5. Save the side-by-side shots of `shell-3` to `shots/tauri-compat/shell/`, fill in the runs table, and move request
   1 to 3 in `integration-health.md` to Served.

Open requests: request 4 of 2026-12-10 01:20 in `integration-health.md`, the in-page drag source, which is optional.

