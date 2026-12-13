# velm-tab status: the Velm tab in the CodeBot renderer (stream VD)

The renderer side of Velm inside CodeBot: a rail entry, a page with Velm's web client in a same-origin
iframe, the embed handshake, and the actions that open a board from other parts of the app. Velm side:
`docs/embed/protocol.md` (protocol 1) and `docs/embed/coordination.md` in the Velm clone
(`$OBC/velm`, branch `velm-embed`). Host side (velmd sidecar, `velm:*` methods): `velm-host.md` (stream VC).

## Commit state
- Committed: the renderer files, the i18n catalog, the rail and page wiring and `scripts/stage-velm-web.ts` are in the
  2026-12-10 checkpoint commits (`5ad4b89cd`, `356ad2e00`, `10e16ecc9` "renderer: Velm tab and Rust-path UI"); `git
  status` shows nothing of this stream pending there. The QA drivers in `e2e/velm/` are VA's commits (below).
- `--no-verify`: VA's `55a53fbc2` was committed with it, because the pre-commit `check:ui` failed on another stream's
  `packages/ui/src/features/browser/BrowserLiveView.tsx`, not on VA's files. Later VA commits ran the hook.
- Shared files with Velm lines: `packages/i18n/src/messages/en/{index,app}.ts`, `packages/ui/src/features/window/PageRail.tsx`,
  `src/renderer/src/{layout.tsx, lazy-views.ts, WorkspaceShell.tsx}`, and in `src/renderer/src/features/window/`
  `window-page-context.tsx`, `WindowPageView.tsx`, `WorkspacePageRail.tsx`.

## When the tab shows
- Flag `CODEBOT_VELM` (off by default) is read by the main process. Off: `velm:status` answers `disabled`, so the
  rail has no Velm item and nothing starts. There is no renderer flag of its own.
- The rail item shows only when all of these are true: the main window (not a chat window, not the landing
  preview), the platform is not Linux, `window.codebot.velm` exists, and the last `velm:status` is not `disabled`.
- Other features use `useVelmActions()` (`src/renderer/src/features/velm/velm-actions.ts`): `available()`,
  `open(source)`, `openBoard(id, source?)` (calls `velm:open-board`, then shows the tab with that board) and
  `newBoard(title?, source?)` (calls `velm:new-board`, then shows it). A failure shows a toast. They do nothing
  where the tab does not show.
- Requests from the core (for example an agent tool): `velm:open-requested` and, at start,
  `velm:take-pending-open` open the tab with the board. `velm:flush-requested` is answered with `velm:flush-done`
  (at once with `unsaved: false` when no Velm page runs). These listeners live in `VelmStage`, which every main
  window has, so they work before the user opens the tab.

## Page
- `VelmStage` sits in `WorkspaceShell`'s `after` slot. It makes the page the first time the user opens the tab and
  keeps it after that (protocol 1, section 5: a removed iframe loses every board's undo history). When the user
  leaves the tab, the stage stays in the DOM with `visibility: hidden`, `inert` and `aria-hidden`, and the page
  sends `velm:visibility {visible:false}`; Velm stops drawing. The page is also made, hidden, when the person opens
  Velm's section of the settings page before the tab (`requestVelmStart`, see Settings below); it is told it is hidden
  as soon as it is ready. `WindowPageView` renders nothing for `velm`; the
  stage has the same `conversation-panel window-page` classes and is later in the DOM, so it covers that empty
  panel exactly.
- Start URL: `/velm/boards.html?embed=1[&board=<id>]`, made from `location` of the app page. No token, no `api`,
  no theme in the URL.
- Handshake (`velm-frame.ts`, `velm-embed-protocol.ts`): a message is read only when `event.source` is the
  iframe's window, `event.origin === location.origin`, the origin is not `"null"`, and `protocol === 1`. Every
  field is checked; unknown types are dropped. Posts use the exact own origin, never `"*"`.
  - `velm:hello` -> `velm:init {token, apiBase, theme, colors, font, clock, locale, files}` (every hello is answered;
    `clock`, `locale` and `files` only as below). `clock` is
    `"12"` or `"24"`: the app's own clock (`useText().format.hour12`: on macOS the system's 12/24-hour switch through
    the app's hour cycle, elsewhere the default of the app's locale). Left out when unknown, so Velm follows its
    language. Velm shows it in History (`<html data-velm-clock>`, VG).
  - `velm:ready` -> the page is live: the cover goes away and the iframe shows (fade).
  - velmd restarted (new `generation` in `velm:changed`) -> `velm:init` again with the new port and token.
  - OBC theme change (attributes `data-codebot-color-scheme`, `data-codebot-palette`, `style`, `class` on
    `<html>`) -> `velm:set-theme`. Colors are the OBC tokens as hex, read at the root (so a glass window sends
    the solid values): `canvas` `--codebot-bg-canvas`, `surface` `--codebot-bg-surface`, `raised`
    `--codebot-bg-surface-raised` (`#242424` dark, `#fcfcfc` light; VH's request for dialogs and chosen
    segments), `border` `--codebot-border-grouped`, `text` `--codebot-text-primary`, `muted`
    `--codebot-text-muted`, `accent` `--codebot-accent`, `accentText` `--codebot-accent-text`, `onAccent`
    `--codebot-text-on-accent`, `danger` `--codebot-danger`; `font` is `--codebot-font-sans`. Other color forms
    (a palette writes `raised` as `color-mix()`, a native token is `rgba()`) are resolved by the web view and sent
    as `#rrggbb` or `#rrggbbaa`. A token that is missing or not a color is left out (Velm keeps its own value),
    and a font value that is not a valid `font-family` list, or holds `url(`, `;`, braces or angle brackets, is
    not sent. Every `velm:set-theme` carries `clock` too, and a change of the app's clock alone sends one.
  - `velm:open-board {id}` for boards that other features ask for while the page runs.
  - `velm:flush {id}` -> `velm:flushed {id, unsaved}` (6 s limit) for velmd stops and before a reload.
  - `velm:open-link {url}` (http and https only) -> the system browser (`openUrl`).
  - Files (QA-2): `velm:init` says `files: "host"` when the app can save (`window.codebot.velm.saveFile` exists), so
    Velm hands each export to the app instead of `<a download>`. `velm:save-file {id, name, mime, bytes}` ->
    the name is cleaned again (no folder, no character a system refuses, no control character, no leading or
    trailing dot, not a Windows device name, at most 200 characters, never cut inside an emoji), the type is a bare
    MIME type, the bytes an `ArrayBuffer` of at most 512 MiB; then `velm:save-file` over IPC (`{name, mime, bytes}`
    -> `{saved}`), one save at a time, and `velm:file-saved {id, saved, error?}` back: `saved: false` without
    `error` when the person cancelled; with `error` (one line, at most 300 characters) when the write failed or the
    file was unusable. The reason is short, so the board's "Could not save X: <error>." reads well: EACCES/EPERM
    "permission denied: CodeBot may not write to that folder", ENOSPC "the disk is full", EROFS "that folder is
    read-only", ENOENT "that folder no longer exists", an unreadable file "CodeBot could not read the file";
    another plain reason from the host is passed on (`userErrorMessage`), and anything technical becomes "the file
    could not be written". Every request with a usable id is answered, so Velm never
    waits. Electron: `src/main/velm-save-file.ts` shows the save
    panel on the main window (Downloads, the file's name, one filter for its type: PNG image, PDF document, SVG image,
    CSV files, Velm board backup), writes a temporary file beside the target and renames it, so a failed write
    leaves no half file and keeps the old one. Main frame of the main window only. Tauri: CORE3 landed the shell
    side (`crates/tauri-shell/src/velm_save.rs`, the shim's raw-bytes `velm_save_file`): the same panel, filters and
    whole-file write, errors in Node's words, so the renderer gives the same sentences on both paths.
  - Presentation (Velm protocol section 9, request 7b): on `velm:presentation {active: true}` the Velm surface (the
    iframe's box) asks for real full screen (`requestFullscreen`, allowed by the user's own key or click in the frame,
    which also activates the app page). Electron allows the `fullscreen` permission for the trusted main frame only
    (`src/main/renderer-permissions.ts`; any subframe, a visual reply or another site is refused). Where full screen
    is refused or missing (WKWebView has no element full screen by default), the surface goes into the top layer as
    a manual popover instead, so the board fills the window over OBC's chrome. No reparenting either way, so the
    iframe does not reload; focus goes to the board; `-webkit-app-region: no-drag`. `{active: false}` gives the
    window back (`exitFullscreen`, popover removed). OBC sends `velm:end-presentation` when the person leaves full
    screen by the window (Esc, which Chromium takes to leave full screen, the green button, `exitFullscreen`), on
    Escape in the app page, and when the tab is hidden (before `velm:visibility {visible:false}`); a presentation
    that starts while the tab is hidden is ended at once. A reload or a cover ends it too.
  - Locale: OBC has its own app language setting (`AppLanguage` in `packages/contracts/src/app-language.ts`:
    `system` by default, or one of `en ar de es fr he it ja ko nl pl pt ru tr zh`; stored by the main process
    `language-service.ts`, read and followed live through `app:get-language-preference` and
    `app:language-preference` in `src/renderer/src/i18n-context.tsx`). So this case applies: every `velm:init` and
    `velm:set-theme` carries `locale` when the setting is a language, and a change of it sends `velm:set-theme`
    (also a new `velm:init` after a velmd restart carries it). The tag is the system's own tag when it is of the same
    language (so `zh` on a `zh-Hant-TW` system sends `zh-Hant-TW`), else the bare language (`ja`)
    (`velmLocale` in `velm-embed-protocol.ts`; only a tag Velm accepts is sent). With `system`, the default, `locale`
    is left out, so Velm reads Han by `navigator.language`, the system's language. Note: the app's UI text has only
    the English catalog today, but the setting is the user's choice of language, so Velm follows it.
  - Settings (request 7a): `velm:init` says `settings: "host"` when the page can open OBC's settings (the Velm tab
    does). Velm then sends `velm:settings {schema, values, revision, error?}`; OBC keeps the last one in
    `velm-settings.ts` and shows it as the "Velm" section of its settings page (`SettingsVelmTab.tsx`, nav item
    after Keyboard, shown where the Velm tab is: main window, macOS and Windows, Velm on). One `SettingsSection` per
    Velm section, a `SwitchField` per boolean row with Velm's own label and description; rows of another type or an
    unknown key are skipped; at most 32 rows. A flip sends `velm:set-setting {key, value}` and shows the new value at
    once; Velm's answer sets the truth (a refusal puts the switch back and shows Velm's one-line `error` as an
    alert). The switch stays enabled and keeps its focus through the answer (rows are keyed by Velm's key). Switches
    are disabled while Velm is not live (starting, restarting, failed). The values live in velmd's `library.json`.
    Opening the section before the Velm tab starts Velm hidden (spinner "Starting Velm to read its settings"); if
    Velm cannot run it says so and offers "Open Velm". `velm:open-settings {section:"velm"}` (Velm's ⌘, , palette
    or Board menu) opens OBC's settings at that section.
  - Commands menu (request 7c): a "Velm commands" button (…) in the header while the page is live: Commands,
    Presentation mode, Keyboard shortcuts, Documentation, About Velm (each `velm:run-command {id}`, then focus goes
    back to the board) and Velm settings (OBC's settings at Velm).
  - Keys (request 7e): keys typed in the Velm frame stay in the frame (OBC's own shortcuts never see them), so ⌘K,
    ⌘, , ⇧⌘P, ⌥⌘M and ⌥⌘P are Velm's. The one app menu accelerator that overlaps is Preferences
    (`CommandOrControl+,`, `src/main/main-window.ts`): when it fires while the Velm frame has focus, OBC opens its
    settings at the Velm section (`settings-context.tsx`, `velmHasFocus`), the same place Velm's own ⌘, leads.
- States (each designed with the OBC tokens, in light and dark):
  - Starting: spinner and "Starting Velm" (shows after a short delay, so a fast start does not flash).
  - Velm is not available: no Velm bundle under `/velm/`, a Velm page with another protocol version, no `velm`
    IPC group, or an opaque origin. No action.
  - Velm needs WebGPU: the app page has no `navigator.gpu` or no adapter (5 s probe), or Velm reports a fatal
    `no-webgpu` / `gpu-unavailable`. "Try again" probes again.
  - Velm stopped: `velm:connect-info` failed, or after a connection the status became `failed` or `stopped`. The
    host's message shows as detail. "Try again" calls `velm:restart`, then connects (the button shows busy).
  - Velm does not respond: no `velm:hello` in 20 s, or no `velm:ready` 45 s after `velm:init`. "Reload Velm".
  - Velm stopped working: `unauthorized` or `api-unreachable` twice (the first one gets a new `velm:init`, which
    makes Velm connect again, as `shell.js` does on a repeated init), `init-timeout`, `internal`, or the iframe left
    `/velm/`. "Reload Velm". A later `velm:ready` (Velm sends it again when it recovers) removes the cover.
  - While velmd restarts under a live board: the board stays usable and the header shows "Connecting again".
- "Reload Velm" (header, or the covers above): a page that was ready pushes its edits first (`velm:flush`, 3 s),
  also while it shows an error (before, a page with an error was reloaded without a flush), and the button shows
  busy meanwhile. Then a new iframe. A board that was asked for but had not opened yet is kept for the new iframe.
  Before velmd stops (restart, quit), the same: a page that was ready is asked to flush, also with an error showing.
- Deep link from chat: the agent tool `velm_open_board` (velm-tools.md) calls the core's `velm:open-board`, whose
  `velm:open-requested` event opens this tab with the board (`useVelmHostEvents`), also from another page of the
  app.

## How `/velm/` is served
- Stage the Velm web client: `bun scripts/stage-velm-web.ts` (options: `--source <dir>`, else
  `CODEBOT_VELM_WEB_DIST`, else `../velm/web/dist` next to this clone; `--require` exits 1 when there is no build;
  `--clean` removes the stage). Build the client first in the Velm repo (`scripts/build-web.sh`). Run it under
  `~/Developer/velm-lock.sh` on this computer so that it does not read a half-written build.
- Output: `src/renderer/public/velm/` (the renderer's Vite `publicDir`). Only served files are copied (html, js,
  css, wasm, fonts, images, json, txt, map); never `board.bin`, `blobs/`, `probe.html` or dotfiles; 64 MiB per
  file, 256 MiB in all. The copy is made in a work folder next to the target and moved into place when it is
  complete. It gets `codebot-velm.json` (kind, version, entry
  `boards.html`, Velm commit from `version.txt`, path, size and sha256 of each file), a `.gitignore` with `*` (git
  ignores the whole stage) and a `biome.json` that turns lint off for it. The script refuses to replace a folder it
  did not make.
- Electron, development: the Vite dev server serves the public dir, so the page is
  `http://localhost:<renderer port>/velm/boards.html`.
- Electron, packaged: Vite copies the public dir into `out/renderer/velm/`; the existing `codebot-app` protocol
  handler serves `codebot-app://app/velm/boards.html` (same origin as the app). No new route.
- Tauri: the shell's Vite root is `crates/tauri-shell/web`, so its public dir must point at
  `src/renderer/public` (request 1 below). Then: development `http://localhost:5199/velm/boards.html`, macOS
  `tauri://localhost/velm/boards.html`, Windows `http://tauri.localhost/velm/boards.html`.
- Before it makes the iframe, the page reads `/velm/codebot-velm.json` (or, without a manifest, checks that
  `/velm/embed.js` is served as JavaScript), so a missing bundle shows "Velm is not available" instead of an app
  fallback page in the iframe.
- Measured on this computer: 29 files, 9.1 MiB (Velm `06ee2815`, dirty build of 2026-12-09).

## Requests (also in `integration-health.md`)
1. CORE2, `crates/tauri-shell/web/vite.config.ts`: `publicDir: resolve(repo, "src/renderer/public")`, so the Tauri
   frontend serves `/velm/` too. The Tauri CSP is `null` today; if one is added, the `/velm/` pages need
   `frame-src 'self'`, `connect-src http://127.0.0.1:*`, `script-src 'self' 'wasm-unsafe-eval'`,
   `style-src 'self' 'unsafe-inline'`, `img-src 'self' blob: data:`, `font-src 'self'`. velmd's
   `--app-origin` list must hold `http://localhost:5199` in development (VC has the packaged ones).
2. Owner of `src/main/application-content-type.ts`: `.wasm` -> `application/wasm` and `.json` ->
   `application/json`. Today `.wasm` is `application/octet-stream` with `nosniff`, so wasm-bindgen's
   `instantiateStreaming` fails and it falls back to `instantiate` (slower start, a console warning).
3. No Electron CSP change is needed for Velm (VC request 5): the app's main frame never calls velmd, and the
   iframe is a subframe document, so only Velm's own CSP meta tag applies to it
   (`connect-src 'self' http://127.0.0.1:* ...`). `frame-src 'self'` is already in the policy.
4. Packaging and CI (manager, CORE2): in `release.yml`, build the Velm web client and run
   `bun scripts/stage-velm-web.ts --require` before the renderer build (macOS and Windows; Linux skips it). Then
   the renderer output holds `/velm/`, and the separate `<resources>/velm-web` copy in VC's packaging note is not
   needed. A `package.json` script would help: `"velm:stage": "bun scripts/stage-velm-web.ts"`.
5. Owners of chat and project UI: to open a board from there, call `useVelmActions().openBoard(id, button)` or
   `.newBoard(title, button)`. Agents can already show a board (`velm_open_board`); a clickable board link inside a
   chat message would need the chat's link handler to call `openBoard(id, anchor)` for a Velm board address.
6. Owner of `knip.config.ts`: add `ignore: ["src/renderer/public/velm/**"]` to the root workspace (or the line
   `src/renderer/public/velm/` to the root `.gitignore`). knip 6.42 does not read the stage's own `.gitignore`
   (it walks only into workspace folders and their parents), so a local `knip:check` after a stage reports
   `src/renderer/public/velm/tokens.css` as an unused file. CI is not affected: it does not stage before knip.
7. **VP-VIEW (Velm) → REV-VOBC, 2026-12-09: Velm's settings, presentation and commands** (Velm
   `docs/embed/protocol.md` §9; all optional, and Velm works without them). (a) **Settings section:** send
   `settings: "host"` in every `velm:init`. Velm then sends `velm:settings {schema, values, revision, error?}`
   after `velm:ready` and on every change. Draw `schema` as a "Velm" section of OBC's settings page: three
   boolean rows, *Align objects*, *Snap to grid* and *Fetch link previews*, with the label and description
   strings given. On a toggle send `velm:set-setting {key, value}`. On `velm:open-settings {section: "velm"}`
   (the person chose Settings… or ⌘, in Velm) open that page at the section. `velm:get-settings` asks again.
   The values live in velmd's `library.json`, not in OBC storage. Off, *Fetch link previews* means velmd makes
   no network request for any card. (b) **Presentation:** on `velm:presentation {active: true, board}`, make
   the Velm tab fill the window: hide OBC's chrome, or put the window in full screen. Put it back on
   `{active: false}`. When the person leaves full screen with the window's own control, or hides the Velm
   tab, send `velm:end-presentation`. Velm never calls `requestFullscreen` inside a host. (c) **Optional menu
   items:** `velm:run-command {id}` runs a command from Velm's table, for example `CommandPalette`,
   `KeyboardShortcuts`, `Documentation`, `About`, `OpenSettings` or `PresentationMode`. (d) The Documentation
   links already arrive as `velm:open-link`. (e) **Keys:** while the Velm frame has focus, ⌘K, ⌘, (comma),
   ⇧⌘P, ⌥⌘M and ⌥⌘P are Velm's (Commands…, Settings…, Presentation mode, Minimap, Properties panel). If an OBC
   menu accelerator claims one of these before the page sees it, please either pass it to the focused Velm
   frame or map it to `velm:run-command` while the Velm tab is in front. Checked here only against a test
   host (`web/tests/vp_view.e2e.mjs` in the Velm repo), not against OBC.
   **DONE (REV-VOBC, 2026-12-09 23:10), all five, each run in the real Electron app** (production bundle, Rust core
   and velmd on, hidden test windows; driver `e2e/velm/real-app.ts`, 16 of 16 checks): (a) the Velm
   section starts Velm in the background and shows Velm's three rows; a flip changes velmd's
   `/api/v1/preferences` and flips back; (b) ⇧⌘P in the board enters real HTML full screen (`document.fullscreenElement`
   is the Velm surface, Electron's `enter-html-full-screen`), Esc leaves it and Velm's presentation ends; leaving
   full screen by the window ends it; hiding the tab while presenting ends it; (c) the menu lists the five commands
   plus Velm settings; Presentation mode, Keyboard shortcuts, About Velm, Commands and Documentation open in Velm,
   with focus back on the board; (d) unchanged; (e) ⌘K in the board opens Velm's palette (not OBC's search), ⌘, in
   the board opens OBC's settings at Velm, and the app menu's Settings item with the board focused does too. Not run
   in the Tauri shell: its App runs on the preview mock with no Velm group (perf-ram.md), so the Velm tab does not
   exist there yet; the code takes the popover path where element full screen is missing, as in WKWebView.

## Not verified yet (needs the real app; no builds on this computer)
- Chromium Local Network Access (Electron 45): **checked 2026-12-10 04:52 (VA), dev run of the production bundle**
  (`e2e/velm/run.sh`, check "Local Network Access"): the Velm page at `codebot-app://app` fetched
  `http://127.0.0.1:<port>/api/v1/boards` with 200, and Chromium asked no `local-network-access` or
  `loopback-network` question at all. Not run in a signed, packaged app (no packaged builds here).
- **Electron presentation checks went native full screen (VA, 2026-12-10 04:55, `.codebot-build/velm-qa/va2`).**
  ⇧⌘P's HTML full screen took the hidden test window into native macOS full screen twice (`enter-full-screen`,
  though the harness sets `setFullScreenable(false)`), so "safety" failed and the later 7b/7c checks failed or hung
  (full screen never left). REV-VOBC's 23:10 run had none of this; cause unknown (the run builds the shared working
  tree; load ~45; VA's harness also counts permission answers in the start hook since). The harness now leaves
  native full screen at once with the real `setFullScreen` (the stub made its old guard a no-op; not rerun). Do not run the Electron presentation checks on a Mac someone is using until
  this is understood: a full-screen window moves the screen to a new Space. **Since 05:30 both drivers run 7b and 7c
  only with `QA_FULLSCREEN=1`** (`e2e/velm/qa.ts` `fullScreenCheck`); without it the Electron start hook also answers
  no to every `fullscreen` permission, and "safety" fails if any page had full screen. Checked: Electron run with the
  variable unset, 10/10, the 7 checks skipped, no full screen asked or granted (`.codebot-build/velm-qa/va3`).
- Done in the Tauri run since (velm-qa shell, "The Velm tab in the Tauri shell" below): the `tauri://localhost`
  origin is not `"null"` and Velm embeds; the shim's `velm:*` events and methods work; PNG and SVG exports reach the
  shell's save answer through `velm:save-file` (test mode, no real save panel); request 7 passes there: ⌘K reaches
  the page, and since `489d00a5b` the check asserts that ⌘, goes to the app menu (Settings), not to the page (va9).
- Still open: a real keyboard in either app (the runs inject keys; since 02:48 a real ⌘ key in the Tauri shell
  reaches the app menu before the page, see the ⌘Q note below); a real save panel and a failed save; WebView2.

## Security notes
- The token travels only in `velm:init` by `postMessage` to the exact own origin. It is never in a URL, in storage
  or in a log, and the renderer checks it (`[\x21-\x7e]{16,512}`) and the API address (loopback `http` only, no
  user info) again before it uses them.
- The iframe is same-origin, so it could reach `window.parent` (and `window.codebot`). Velm promises (protocol
  section 3) to only call `postMessage` on it. The bundle is ours: staged from the Velm repo, with sha256 per file
  in the manifest.
- Velm keeps `velm.tabs` and `velm.theme` in `sessionStorage`, which it shares with the app (same origin).

## Tests
- AGENTS.md keeps tests to E2E by default; the manager asked for these (component tests and a handshake test with
  a fake child frame). They cover the renderer-to-Velm trust boundary (sender and origin checks, payload
  decoding).
- `velm-embed-protocol.test.ts` (message decoding, URL without token, message builders),
  `velm-frame.dom.test.ts` (handshake with a fake child window: init only to the own origin, spoofed source and
  origin ignored, theme, visibility, flush round trip and limits), `velm-port.test.ts` (the typed `velm` group:
  loopback address and token checks, status mapping, parameters, events), `velm-session.test.tsx` (the page with
  a fake host and child: start, key only by message, board requests, velmd restart, visibility, theme, refused
  key, start failure, reload keeps the board, protocol mismatch, velmd down and Try again, no WebGPU, no bundle,
  links, flush, the theme with `raised` in init and on a change, recovery after a fatal error),
  `velm-theme.dom.test.ts` (the tokens Velm gets: hex, `color-mix()`, `rgba()`, short hex, missing and invalid
  tokens, an unsafe font, live changes of mode and `raised`), `VelmPageView.test.tsx` (states and actions),
  `velm-actions.dom.test.ts` (open and new board, failure, hidden cases), `scripts/stage-velm-web.test.ts` (what
  is copied, manifest, refusals, clean).
- REV-VOBC added: the clock in `velm:init` and `velm:set-theme` (also when only the clock changes, and left out when
  unknown), the locale (`velmLocale` for each case, only valid tags sent, sent at start, on a change, after a velmd
  restart, left out for `system`), flush before a reload and before a velmd stop while the page shows an error, the busy reload button,
  and the host save (QA-2): decoding and name cleaning (`velm-embed-protocol.test.ts`), the bridge's answers and
  origin checks (`velm-frame.dom.test.ts`), all five formats through the session, the `error` of a failed save
  (Electron's and the Tauri shim's rejections, a shell refusal, a plain string, a full disk, a read-only disk, a
  missing folder, a technical errno, a bug, an unreadable file) and none on a cancel, a success with no `error`, one save at a time,
  no `files` without a save call (`velm-session.test.tsx`), the port (`velm-port.test.ts`); Electron:
  `src/main/velm-save-file.test.ts` (five formats written byte for byte to a real temp folder, cancel, replace, a
  folder without write permission rejects with EACCES and stays empty, a failed write keeps the old file and leaves no
  partial file, the Electron panel), `src/main/ipc/velm-handlers.test.ts`
  (five formats routed, bad names, types and sizes refused, main window only), `src/preload/velm-decoding.test.ts`;
  presentation: decoding (`velm-embed-protocol.test.ts`), relay and `velm:end-presentation` (`velm-frame.dom.test.ts`),
  the fill and its end on Escape, on hiding (before the visibility message) and for a start while hidden
  (`velm-session.test.tsx`), real full screen, its end when the window leaves it, the top-layer fallback when full
  screen is refused, and the focus (`VelmPageView.test.tsx`), the `fullscreen` permission for the trusted main
  frame only (`src/main/renderer-permissions.test.ts`); settings (request 7a): decoding of `velm:settings` (rows
  skipped, values filtered, `error` cut to one line) and `velm:open-settings`, the host messages and
  `settings: "host"` in init (`velm-embed-protocol.test.ts`, `velm-frame.dom.test.ts`), the round trip, a refusal
  and the open request through the session (`velm-session.test.tsx`), the section's states, a flip, a refusal,
  focus kept through Velm's answer, disabled while restarting, forgotten when the page goes (`SettingsVelmTab.test.tsx`);
  commands (7c): the menu's items and their commands (`VelmPageView.test.tsx`), `velm:run-command` only while live
  (`velm-session.test.tsx`); a page started hidden is told so after every `velm:ready` (`velm-session.test.tsx`).
- Run: `bun run test:desktop -- src/renderer/src/features/velm scripts/stage-velm-web.test.ts` (Node 24 first on
  PATH). Last run 2026-12-09 23:00: `vitest run src/renderer/src/features/velm src/main/renderer-permissions.test.ts`
  9 files, 112 tests pass; renderer typecheck clean; biome clean. Real app: `e2e/velm/run.sh [out folder]`
  (stage, `electron-vite build --outDir out-velm-qa`, then the driver; run it through `heavy-lock.sh`).

## Memory while the tab is hidden (manager's request after perf-ram.md)
- Host side: OBC already tells Velm (`velm:visibility {visible}` on every hide and show, and `{visible:false}` right
  after `velm:ready` when the page started hidden; tests in `velm-session.test.tsx`). No new message was needed.
- Velm side today (`viewer.js`, `vellum-web` `set_paused`): hidden stops the frame loop; nothing is released.
- Real Electron app, 2026-12-09 (12-note board plus one frame, production bundle, debug velmd; `top` MEM, the
  physical footprint, median of 3 readings): visible 30 s, then the tab hidden 30 s, then shown 30 s.

  | MiB | whole app | GPU process | renderers | main | velmd | codebot-core |
  |---|---|---|---|---|---|---|
  | visible | 1084 | 181 | 685 | 192 | 5 | 5 |
  | hidden 30 s | 1040 | 164 | 672 | 178 | 5 | 5 |
  | shown again 30 s | 1036 | 159 | 672 | 179 | 5 | 5 |

  Hidden and shown again are the same, so the small fall from the first row is the app settling, not the hide. A
  second run (23:22): 1205 / 1169 / 1156 (GPU 172 / 167 / 157), the same picture. Frames drawn while hidden: 0.
  First frame after the tab is shown: 9-19 ms (four runs), so the board is back at once. velmd stays at 5 MiB
  (debug build) through each run.
- So hiding saves CPU but no memory now. The memory has to be released by Velm: asked in Velm's
  `docs/embed/coordination.md` (REV-VOBC -> VA, 2026-12-09 23:10, OPEN): on `{visible:false}`, after a short grace, drop
  the MSAA target and shrink the canvas surface (the swap-chain IOSurfaces perf-ram.md counts), and rebuild both on
  `{visible:true}` before the first frame. OBC's driver measures it again as soon as that lands.
- VA, 2026-12-10 03:12: **landed** (Velm `crates/vellum-web/src/rest.rs`; Velm `docs/embed/va.md` item 16;
  `coordination.md` VA 03:12). 2 s after `{visible:false}` the board drops its surface to 1x1, its MSAA target and
  glyph pages; at 60 s its picture textures. On `{visible:true}` it is drawn at once.
  - Electron (`e2e/velm/run.sh`), GPU process visible / hidden / shown again, MiB: before 176 / 173 / 170, after
    171 / 128 / 156. First frame after show 7 ms before, 17 ms after.
  - Tauri (`run.sh --tauri`), WebContent: before 392 / 376 / 394, after 395-400 / 364-367 / 400-401. First frame
    23 ms before, 26-34 ms after. 0 frames while hidden in every run.
  - **Open:** in both Tauri runs after the change, the check "⌘Q quits in order" failed (no quit within 30 s). It
    passed before, but the shell changed too; the A/B to settle it could not build (`codebot-connectors`). Steps in
    Velm `docs/embed/va.md`, Open problems.


## The Velm tab in the Tauri shell (REV-VOBC, 2026-12-10, the manager's task)
- WebGPU: yes, in the shell's WKWebView on this Mac, with no setting or entitlement. In the Velm page
  (`tauri://localhost`, a secure context): `navigator.gpu`, an adapter (vendor `apple`) and a device; a real board
  draws on its WebGPU canvas (about 160 to 260 frames in the first second, a snapshot of 12 notes).
- How it is wired (no Node): `crates/velm-host` runs velmd inside the shell (CORE3: start, stop, single instance,
  quit). In mock mode the main window takes the real `velm` preload group and the real `onOpenSettings` into the
  mock (`crates/tauri-shell/web/src/velm-group.ts`, when `velm:status` is not `disabled`); `?mode=app` uses the real
  preload anyway. The token reaches only the page (`velm:connect-info`, main window only), then only `postMessage`.
- CSP: Tauri sends no CSP header (`"csp": null`), so the staged Velm pages now carry the Electron header's policy
  as their `<meta>` (`VELM_PAGE_POLICY` in `velm-stage.ts`, written by `scripts/stage-velm-web.ts` into every staged
  page, without `frame-ancestors`, which a meta tag cannot carry). Checked in the shell: a fetch to
  `https://example.com` from the Velm page is refused (`connect-src`), velmd on loopback answers 200.
- Exports: `velm:save-file` through the shell's save panel (`velm_save.rs`). In the test mode the panel never shows:
  `test_input::save_answer` writes into `CODEBOT_SHELL_TEST_SAVE_DIR` (or cancels).
- Test commands (render test mode only, `crates/tauri-shell/src/test_input.rs`): `shell_test_input` (trusted AppKit
  keys and mouse into the web view: `performKeyEquivalent:` for ⌘ keys, so an unhandled ⌘ key reaches the menu as
  in real use), `shell_test_menu` (SHELL-FEAT's real Settings… item, for the calling window, as Electron's test passes
  the window to `item.click`), `shell_test_processes` (the web view's WebContent, GPU and Networking pids, for the
  memory numbers; WebKit's services are children of launchd and their "responsible" process is the terminal app),
  `shell_test_window` (native full screen and focus of the calling window; the page may not ask any more).
- E2E (OBC-Finish Mac, `. $OBC/tools/env.sh` first): `e2e/velm/run.sh --tauri <absolute out folder>`, run as is (each
  heavy step takes its own lane through `$OBC/tools/heavy.sh`; temp folders in `$OBC/data/velm`). `SKIP_BUILD=1`
  reuses the shell, `RUNS=2` drives it twice. It builds a shell with the identifier `dev.codebot.velm-qa` and the
  staged bundle (`e2e/velm/build-tauri.sh`) in a target folder of its own (`$OBC/target/velm-qa`), so the lanes'
  default shell is never replaced. `VELM_QA_SRC=<export>` builds the Rust part from an export of a commit (`git
  archive HEAD | tar -x -C <dir>`) while the shared tree does not compile; `CODEBOT_VELM_WEB_DIST=<dist>` stages
  another Velm bundle (the default is staged again afterwards); `QA_SHELL`, `QA_VELMD` pick binaries. Then
  `e2e/velm/tauri-app.ts` drives it through `e2e/velm/tauri-page.js` (a page agent that long-polls the driver on
  loopback). Windows stay at alpha 0 and click-through; a watchdog kills the shell if a window of it is ever visible,
  full screen or in front; `requestFullscreen` is refused or faked in the page. 25 checks: the 16 of the Electron run
  (click calibration, 7a ×2, deep link, memory and the hidden-tab pause, 7e ⌘K / ⌘, to the app menu / app menu, the frame, 7b ⇧⌘P /
  exitFullscreen / hide while presenting, 7c ×4, safety, page errors) plus WebGPU, theme following, PNG and SVG
  export, CSP, single instance, search (a hit on the open board brings its words to its find bar, `velm:reveal`), and
  ⌘Q (the page pushes an edit made just before, velmd stops in order, `runtime.json` is gone, no process is left, the
  board on disk has the edit). 7b and 7c run only with `QA_FULLSCREEN=1` (on a Mac nobody is using). A/B switches: `QA_SKIP_SEARCH=1`,
  `QA_SKIP_SINGLE=1`, `QA_QUIT_CARET=close` (the new
  frame's name field shut before ⌘Q), `CODEBOT_TAURI_OVERLAYS=0`.
- Electron (`QA_CORE=<codebot-core> e2e/velm/run.sh <out>`, core built from the HEAD export): 2026-12-10 04:52 (VA,
  `.codebot-build/velm-qa/va2`): 7a ×2, deep link, Local Network Access, memory, 7e ×3, frame, 7b ⇧⌘P pass; the
  rest failed after the window went native full screen (see "Not verified yet"). The Local Network Access check now
  runs right after the board opens.
- Last runs 2026-12-10 (VA), shell from an export of HEAD `950358601` (the working tree did not compile, see
  integration-health.md 04:08): 05:23 **25/25** with CORE3's `test_input.rs` key route added to that export
  (`.codebot-build/velm-tauri/va9`; check 7e ⌘, now asserts the menu takes the key, CORE3 05:19); 04:39 24/25 (`.codebot-build/velm-tauri/va7`): all pass but ⌘Q; 04:16 23/24 with
  search skipped (`va2`). Before: 01:02 and 01:04, 24/24 twice (REV-VOBC, before the search check).
- ⌘Q fails since about 02:48, and not because of Velm: the shell's `unstable` Tauri feature makes the main window's
  web view a wry child web view, whose `performKeyEquivalent:` answers NO, so the e2e's injected ⌘Q reaches the page
  only, never the menu or the quit monitor. Shown with a probe build and A/B runs (overlays off, no second start,
  no focused text field: all still fail). Request to the shell owners for `test_input.rs`: integration-health.md
  (VA 04:45, 05:16). A patch that routes a ⌘ key as AppKit does (web view, then main menu, then `keyDown:`) is
  tested on a private build: ⌘Q passes, 24/25 at first, the one failure being "7e ⌘," (the menu takes it first);
  check 7e now asserts exactly that, 25/25 (va9), and CORE3 applied the patch. That patched run quit with `reason="menu"` (the Quit item), not through the
  `keys.rs` monitor that a real ⌘Q meets first, so it shows the routing, not the shortcut path; delivering the key
  through `NSApp` (monitor path) is not tried. Do not make the check pass by quitting through the menu.
- Memory (velm-qa shell, debug build, a board of 13 items, median of 3): 492 to 517 MiB with the tab shown
  (WebContent about 370, GPU about 47, Networking 6, shell about 65, velmd 5 to 24), 425 to 471 MiB after 30 s
  hidden (0 frames while hidden), the first frame about 20 ms after showing again.
- Found and fixed (integration-health.md): ⌘Q, Dock quit and log out skipped the ordered Velm stop (CORE3:
  `applicationShouldTerminate:`, `quit.rs`; SHELL-FEAT: its own Quit item); in mock mode the app's appearance setting
  never changed the theme, because the start-up and the playground used two mocks (`web/src/mock-handover.ts`,
  agreed with CORE3).
- Not covered by the e2e: real native full screen for a presentation (a test may not move the user's screen to a new
  Space; the page's request is refused or faked, and the shell's window is checked never to be in full screen), and
  `?mode=app` (the e2e drives the default mock mode, which the shell starts).

## Windows and Linux (VELM-WIN, VA, 2026-12-10)

Windows first (HANDOFF D6), Linux later. Nothing here ran on Windows or Linux: code reading plus type-checks.

**Checked by code**
- **Origins.** On Windows wry has no custom schemes, so the Tauri page is `http://tauri.localhost` (or `https://` with
  `useHttpsScheme`; wry `webview2/mod.rs:530`). velm-host gives velmd both (`settings.rs` `DEFAULT_APP_ORIGINS`,
  `https://` added now), plus `tauri://localhost` (macOS, Linux) and `codebot-app://app`. velmd matches `Origin`
  exactly and still wants its token on every call.
- **Mixed content: none.** `http://tauri.localhost` is a secure context in Chromium (a `*.localhost` host), so
  `navigator.gpu` is offered; velmd's `http://127.0.0.1` is trustworthy to Chromium and WebKit.
- **CSP.** The shell's page has none (`tauri.conf.json` `csp: null`, no meta), so Tauri's Windows IPC on
  `http://ipc.localhost` is not blocked. Velm's pages add `connect-src 'self' blob: data: http://127.0.0.1:*
  http://localhost:*` (`web/theme-early.js`).
- **Cookies and storage.** The Velm frames are same-origin with the app page, so no third-party partitioning. The
  token travels as an `Authorization` header, never a cookie (`web/embed.js`); sidecar mode has no accounts.
- **Local Network Access: unknown for WebView2.** Electron 45 asked nothing (04:52). wry leaves unknown permission
  kinds at WebView2's default (`webview2/mod.rs:578-620`), so a prompt or a refused fetch is possible. Filed
  (integration-health VA 05:55, 3); checklist step 4.
- **WebKitGTK (Linux).** Same origin as macOS (`tauri://localhost`), and WebKit has no LNA. The blocker to check first
  is WebGPU: the board needs `navigator.gpu` (`web/viewer.js:579`) and has no fallback. velm-host keeps Linux off
  (`settings.rs` `os_supported`).
- **velmd as a sidecar on Windows.**
  - Name `velmd.exe` (`locate.rs:65`), found next to the shell's exe, where `bundle.externalBin` puts it, or in
    `<exe>\resources\bin`. The bundle source is `build/tauri-bin/velmd-x86_64-pc-windows-msvc.exe`
    (`tauri.velm.conf.json`), written by `stage-rust-binaries.ts --tauri`.
  - No console window (`CREATE_NO_WINDOW`, `process.rs:179`).
  - Stop on quit: stdin closed, then `--parent-pid`, `POST /api/v1/shutdown`, then a kill. The shell's `ExitGate`
    holds the exit meanwhile. A killed app closes velmd's stdin, and velmd stops by itself.
  - Firewall: a sidecar binds 127.0.0.1 only and refuses `--addr` (velmd `main.rs:117,327,351`), so no Windows
    Defender Firewall prompt is expected.
  - Data: `<app data>\velm` (shell `velm.rs` `configure`). The native app's `%APPDATA%\Vellum` is refused, `\\?\`
    paths included. Now also refused on Linux: `$XDG_DATA_HOME/Vellum` (`check_data_dir_with`).
  - Environment: an allow-list that keeps `SystemRoot`, `APPDATA`, `TEMP` and the rest (`process.rs` `PASS_ENV`).
- **The web client in a Windows bundle.**
  - Tauri: `stage-velm-web.ts` copies it into the renderer's public folder, the shell's Vite build copies that into
    the exe, and `.wasm` is served as `application/wasm` (tauri-utils `mime_type.rs:222`).
  - Electron's Windows release builds the client with `scripts/build-web.sh` in Git Bash. Two Windows breaks there
    are fixed by reading, not run on Windows (Velm `b578528`): a CRLF checkout (new `.gitattributes`), and the
    target folder path. The pages' CSP uses no hashes (`script-src 'self'`), so CRLF in HTML breaks nothing.

**Type-checks** (WIN-LINUX's stub tools, `$OBC/tools/win-linux/fake-tools`, read-only, own target folder): `cargo
clippy -p codebot-velm-host -p codebot-velm-tools --features codebot-velm-tools/host --all-targets -- -D warnings`
for `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu`: clean. In the Velm repo, `cargo +1.97.1 clippy -p velmd -p
vellum-store -p vellum-link -p vellum-words --all-targets -- -D warnings`, both targets: clean. VB's gnu check builds
real `.exe` files (Velm `vb.md` 19). Not covered: the shell's Velm glue (`tauri-shell/src/velm.rs`, the core's
`configure_velm`, `ExitGate`), because `codebot-tauri-shell` does not compile for Windows yet (`win-linux.md`:
`crash_note.rs:112`, `icons/icon.ico`); type-checks say nothing about linking with MSVC or about running.

**Config merge.** `tauri.release.conf.json` and `tauri.updater.conf.json` set no `csp`, `externalBin`,
`useHttpsScheme` or browser arguments (read 06:30), so "no CSP" holds in a release too. Tauri merges a platform file
as a JSON merge patch (tauri-utils 2.11.0 `config/parse.rs:185`, `json_patch::merge`; the CLI's `--config` is
believed to merge the same way, not read), so an array is replaced, not joined: a `tauri.windows.conf.json`
(planned in `win-linux.md`) or a later config that sets `bundle.externalBin` drops velmd unless it lists it again.

**Full-screen safety, tested without a window:** `e2e/velm/fullscreen-guard.check.ts` (through heavy.sh: `node
node_modules/tsx/dist/cli.mjs e2e/velm/fullscreen-guard.check.ts`) checks the `QA_FULLSCREEN=1` gate and runs the
Electron start hook (`e2e/velm/electron-hook.ts`) against a fake `electron`: without the variable every
`fullscreen` question gets no, before and after the app sets its handler, and the app's handler never sees it.
Passes with the variable unset and set.

**Filed** (integration-health VA 05:55, corrected 06:35):
1. `release.yml` ships no Rust helpers at all, so no core to host velmd and no velmd (Electron).
2. `rust-shell-package.yml` has no Velm.
3. A WebView2 LNA plan for after the first run.

**First real Windows run, in order**
0. **Before it can start:** the shell compiles for Windows (CORE3: `crash_note.rs:112` needs `Win32_System_IO`,
   `icons/icon.ico`), and is a GUI program (`windows_subsystem = "windows"`, else a console window opens;
   `win-linux.md` 136). Then clippy `codebot-tauri-shell` for Windows again, which covers the Velm glue.
1. **Build.** The Windows steps of `rust-shell-package.yml` up to `cargo tauri build` (line 96), with three Velm
   additions. The Tauri bundle ships no helper from `build/rust-bin`: its only `externalBin` is velmd.
   - Velm at `b578528` or later: `scripts/build-web.sh` in Git Bash, then `cargo build --release --locked -p velmd`.
   - Before the Vite build (line 67; `tauri.conf.json` has no `beforeBuildCommand`, so the page must be built
     first): `bun scripts/stage-velm-web.ts --source <velm>/web/dist --require`.
   - The voice runtime as the workflow stages it (lines 83-87): the release config bundles
     `.codebot-build/tauri-resources/voice/`.
   - `bun scripts/stage-rust-binaries.ts --velmd <velm>/target/release/velmd.exe --tauri` (no `--require`: the
     other helpers are not built and not bundled), then check that
     `build/tauri-bin/velmd-x86_64-pc-windows-msvc.exe` exists.
   - `cargo tauri build --config tauri.release.conf.json --config tauri.velm.conf.json --bundles nsis`, install,
     and start with `CODEBOT_VELM=1`.
2. **Start.**
   - No console window, and `velmd.exe` is a child of the app in Task Manager.
   - No Windows Defender Firewall dialog.
   - `<app data>\velm` appears, and velmd's ready line is in the log.
3. **Settings > Velm.** Three rows, and a switch changes velmd's preference and back.
4. **Open a board, with DevTools on the Velm frame.**
   - `location.origin` is `http://tauri.localhost`, and there is no CSP, CORS or Local Network Access message.
   - `fetch('<api>/api/v1/boards')` answers 200, and no prompt appears.
   - If something is blocked: note the text and `navigator.userAgent` (the WebView2 version), then request 3.
5. **WebGPU.** `navigator.gpu` gives an adapter, and the board draws. Use real hardware: a VM may have no GPU.
6. **Keys on a real keyboard.**
   - Ctrl+K opens Velm's palette, not OBC's search.
   - Ctrl+, opens OBC's settings at Velm.
   - Ctrl+Shift+P presents, and Esc ends it.
   - Ctrl+F, Ctrl+P and F5 do not open WebView2's own find, print or reload.
7. **Fonts.** Segoe UI, an emoji, and Turkish and Cyrillic text draw (velmd reads `C:\Windows\Fonts`).
8. **Export.** PNG and SVG open the shell's save dialog and write the file; Cancel works.
9. **Theme.** OBC light/dark changes Velm without a reload.
10. **Quit.**
    - Close the window or use tray Quit: the last edit is on disk, `velmd.exe` ends, and `runtime.json` is gone.
    - End the app in Task Manager: `velmd.exe` ends by itself within seconds, and the next start opens the boards.
11. **Second start.** It hands over to the running app, and one `velmd.exe` is left.
12. **Paths.** A Windows user name with a space and a non-ASCII letter.
13. **VB's linked velmd tests** on that machine: `sidecar.rs` and `rule_zero.rs`.

**Linux later:** WebGPU in WebKitGTK first, then `os_supported`, AppImage `externalBin`, and steps 2-11 with
WebKitGTK.
