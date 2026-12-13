# Shell features (SHELL-FEAT)

The OS features of the Electron main process (`src/main/`), ported to the Tauri 2 shell (`crates/tauri-shell`).
SHELL-FEAT's code is in `crates/tauri-shell/src/features/`. The shared files have small hooks only (see
`integration-health.md`, entries of 2026-12-09 23:50 and 2026-12-10 00:55).

Status words:
- **Done**: the behaviour is the Electron behaviour. Tests or a test-mode run show it.
- **Signed build**: the code is done, but only a signed bundle or real hardware can show it. Verify on the signed build.
- **Partial**: a part is done. The table gives the missing part and the reason.
- **Waits**: the code is ready, but it needs a service that the Tauri shell does not have yet.
- **N/A**: the Electron app does not have this feature.

## Handoff (2026-12-10 05:30)

Done in this step:
- Updater, full client side (`update.rs`, tests in `update/tests.rs`): port of `update-service.ts`, `idle-restart.ts`,
  the local part of `requested-update.ts`, `update-readiness.ts`, `update-install-guard.ts`,
  `update-sibling-instances.ts`, `routine-hold-file.ts` and `ipc/update-handlers.ts`. All 10 `update:*` channels and
  both events answer as Electron (progress is now percent 0-100, was 0-1). `native.rs` sends the channels to
  `Updates::call`; `features::start` starts it with the feed, `app-update:set-feed-url` calls `set_feed` on a change
  (`updateFeed.connect`), `lifecycle::on_exit` stops it, `lifecycle::relaunch` / `relaunch_after_update` restart.
  Tested with a fake updater on the paused clock, and the real `tauri-plugin-updater` against a local mock feed on
  127.0.0.1 with a test minisign key (`update/tests.rs` `mock_feed`; key made by `$OBC/scratch/shell-feat-sign`,
  seed of sevens, not a release key): found, downloaded, wrong signature refused, missing manifest.
- App URL schemes (`features/protocols.rs`, off unless `CODEBOT_TAURI_PROTOCOLS=1`): attachment, remote-attachment,
  avatar, remote-avatar, server-logo, remote-server-logo with Electron's headers and byte ranges.
- Workflow notices as desktop notifications (`features/workflow_notices.rs`, `forwardWorkflowNotice`; WF-B's
  `Workflows::notices()`): title, redacted body of 200 units, fallback texts, preference, sound. No click action yet.
- New service trait methods with not-ready defaults (app-services `agents.rs`, `host.rs`, `servers.rs`), see
  integration-health 04:35.

Next steps in order:
1. When CORE3 adds the `main.rs` line (`features::protocols::register`), run the app in the test mode with
   `CODEBOT_TAURI_PROTOCOLS=1` and load a `codebot-attachment://file/<id>` image.
2. `codebot-visual` and `codebot-remote-visual` once REV-BD ports `chatVisualDocument` and CORE3 exposes the preview
   store; then the explorer files (`isExplorerFileRequest`) and `codebot-video`.
3. `notifications:opened-event` and `notifications:workflow-opened-event` (the click of an agent or workflow
   notification) are still not emitted: they need the
   agent and workflow notification forwarder of `renderer-forwarders.ts` (click callbacks of `codebot_os::notify`).
4. Old items: the crash-loop test-mode run; cross clippy (Windows, Linux) of the new files; a Windows session-end
   hook; the Windows Run value rewrite.

Handed to SHELL-GREEN (integration-health 06:00): the four hidden reload functions WS needs
(`can_reload_main`, `main_page_busy`, `main_page_navigated_at`, `reload_main_in_new_process`) and anything still red
in my files.

Open problems: the sibling scan does not exclude the local server children yet (`excludedPids`, HEADLESS); the
readiness reasons wait for the owners of the new trait methods and for BROWSER-PORT's session count; Windows
`http://<scheme>.localhost` addresses in the renderer.

How to test: `$OBC/tools/heavy.sh cargo test -p codebot-tauri-shell --offline --features updater -- update::
features::protocols native:: features::lifecycle`.

## Checks

- `cargo clippy -p codebot-tauri-shell --all-targets --offline -- -D warnings` (macOS, also with `--features updater`):
  clean.
- `cargo test -p codebot-tauri-shell --offline --features updater`: 257 passed (all tests of the crate).
- Windows (`x86_64-pc-windows-msvc`) and Linux (`x86_64-unknown-linux-gnu`) cross clippy with `--no-deps
  --features updater`: no finding in `features/`, `update.rs`, `native.rs` or `main.rs`. The findings that stay are
  dead code in other agents' files (`app_info.rs`, `color_pick.rs`, `test_input.rs`, `web_data.rs`, `overlays/`), see
  `integration-health.md`. The cross check needs stub C, archiver, `pkg-config` and resource compiler scripts and a
  temporary `icon.ico` (`TAURI_CONFIG`), because this Mac has no Windows SDK and no Linux sysroot. That is a type
  check only, not a build.
- `npx vitest run --project renderer crates/tauri-shell/web/src/app-input.dom.test.ts`: 11 passed (the key and
  context menu script in a DOM).
- Test-mode runs (`CODEBOT_SHELL_TEST=1`: no Dock icon, never focused, temporary `HOME` and data folder, no network):
  - `window.__codebotAppInput` is installed.
  - `shell:app-input`, `app:get-behavior-preference`, `app-update:get-feed`, `app-update:set-feed-url` (a refused
    `http://` URL and a saved `https://` URL) and `update:get-preference` answer.
  - Events can be listened to.
  - `plugin:tray|new`, `plugin:app|version` and `plugin:menu|new` are refused (capabilities).
  - `window.open` is refused.
  - `<data>/logs/main/main.log` exists with mode 0600 and the Electron line format.
  - `codebot-update-feed-v1.json` is `{"version":1,"url":"https://mirror.test/codebot/"}`.

## Table

| Feature | Electron source | Rust | Status | Verified by |
| --- | --- | --- | --- | --- |
| App menu: the macOS menu bar (app, Edit with Speech, View, Window). Windows and Linux hide the menu but keep its keys. Same items, accelerators, roles and enabled states. Quit is a plain item with the quit guard. | `main-window.ts` `configureApplicationMenu` | `features/app_menu.rs` | Done. "Stop all agents" waits for the agent service. "Check for Updates…" opens the update settings and starts a check. | Unit tests (items, accelerators, the TS source); test-mode run |
| Context menu of the app pages: Copy Link, Copy Image, spelling guesses (at most 5), Undo to Select All with the editor's enabled states, Paste and Match Style. | `main-window.ts` `attachAppInput`, `chatContextMenuItems` | `features/app_input.rs`, `features/app_input.js` | Done on macOS (a native `NSMenu`: WebKit's own edit actions and `NSSpellChecker`). Windows and Linux: a Tauri menu; the edit items use `SendInput` (Windows) and the WebKitGTK editing commands (Linux). Partial: there are no spelling guesses off macOS (WebView2 and WebKitGTK give no guesses to the app). Linux shows Undo and Redo as enabled always. Shift+right-click shows WebKit's own menu with Inspect Element. | Unit tests (items, params, macOS spell checker); DOM tests (11) |
| App keys: F12 and Cmd/Ctrl+Alt+I (developer tools), interface size keys, Select All (input, canvas, contentEditable), Shift tracking. | `main-window.ts` `attachAppInput`, `interface-size-service.ts` | `features/app_input.js`, `features/app_input.rs`, `features/mod.rs` `interface_size_step` | Done. Waits: the interface size needs the `app:*-interface-size-preference` channels (CORE3 port). Cmd/Ctrl+W (close the browser tab) waits for the browser service. | DOM tests; unit tests |
| Quit key: hold Cmd+Q, or press it two times, with the hint event. | `quit-shortcut.ts` | `features/keys.rs` | Done (macOS, as Electron). | Unit tests against the TS constants and events |
| Quit guard: Cmd+Q asks while it is on. Close the main window while agents work: Keep Running, Quit or Cancel. | `main-window.ts`, `index.ts` | `features/lifecycle.rs` | Done. The count of working agents waits for the agent service (it is 0 now). | Unit tests (`close_action`, the second launch) |
| Tray (macOS menu bar icon): shown only while the app keeps running in the background, while hidden with working agents, or while remote control is on. Open and Quit. | `background-tray.ts` | `features/tray.rs` | Done. The "remote control" lines wait for the remote desktop host. | Unit tests (menu, visibility rule) |
| Notifications: the test and welcome notifications. The app is the sender (name, icon, a click opens the app). | `desktop-notifications.ts`, `ipc/notification-handlers.ts`, `index.ts` `setAppUserModelId` | `routes.rs` (CORE3; the core shows them), `features/notifications.rs` | Partial. Done: macOS packaged bundles post as the app (`set_application` with the bundle identifier; else macOS shows them as Finder's). Windows: the process has the AppUserModelId `app.codebot.desktop` (`.dev` when not packaged), and every toast of the core names it (`codebot_os::notify::set_windows_app_id`, set once by `notifications::setup`; notify-rust shows a toast as Windows PowerShell without it). The installer's shortcut must have the same id. Waits: the click targets (`notifications:opened-event`, `notifications:workflow-opened-event`, machine alerts) and the retained set of 50 need the agent, workflow and machine services. | Unit tests (`set_windows_app_id`, the ids); Signed build (the bundle identity, the Windows toast sender) |
| Deep links: `codebot://` and https app links (invite, plugin, agent template, Marketplace), MCP sign-in codes, Slack and Discord install grants. One slot, newest link wins; sent when the main page is ready. | `deep-link-router.ts`, `index.ts` | `features/deep_links.rs`, `features/mod.rs` | Done. A page load, a stopped web content process and a closed main window make the receiver not ready again. | Unit tests (parsers, router) |
| Scheme registration and the Linux AppImage launcher entry. | `index.ts` `setAsDefaultProtocolClient`, `linux-desktop-entry.ts` | `main.rs` (`register_all`), `features/linux_desktop.rs`, `tauri.conf.json` `plugins.deep-link` | Done. As Electron: Linux always, Windows only when packaged (a debug run must not take the installed app's links), macOS from the bundle; never in the test mode. A Linux AppImage writes Electron's `$XDG_DATA_HOME/applications/codebot.desktop` (same text: `Exec="<AppImage>" %U`, `StartupWMClass=codebot`, `MimeType=x-scheme-handler/codebot;`), copies the icon to `icons/codebot.png` (the packaged icon name when that fails), hides the entry (`NoDisplay=true`) when another visible launcher starts the same AppImage and the GNOME dock does not pin `codebot.desktop` (`gsettings`, 2 s), writes each file only when it changed (0644), logs Electron's lines, then gives the scheme to `codebot.desktop` (`xdg-settings`, else `xdg-mime`) in place of the plugin's `<binary>-handler.desktop`. The GTK program name is `codebot` before GTK starts, so the WM class (X11) and app id (Wayland) are `codebot` as in Electron. | Unit tests (entry text against the TS source, launcher rules, install in a temp home: once, hidden, pinned, KDE, `XDG_DATA_HOME`, icon fallback, unwritable folder; slow `gsettings` stopped); Linux cross clippy; Verify on Linux (an AppImage on GNOME) |
| Open-file event, global shortcuts, Dock badge and bounce, About panel. | (none) | - | N/A: the Electron app does not use them. | Search of `src/main` |
| Single instance per data folder: a second start gives its arguments to the running app (link first, then the main window; during the quit, a start after the exit) and stops. | `index.ts` `requestSingleInstanceLock`, `second-instance`, `single-instance-owner.ts` | `features/single_instance.rs` (first plugin in `main.rs`), `features/lifecycle.rs` `on_second_instance`, `migration.rs` (`holds`) | Done. The lock is REV-MIG's app lock `<data>/migration/app.lock` (`hold_app_lock`), taken at every start; the migration keeps it. The lock file names the process id and the way in: a Unix socket (macOS: temporary folder; Linux: `$XDG_RUNTIME_DIR`; 0600, peer of the same user) or the local named pipe `\\.\pipe\codebot-<hash of the data folder>` (Windows, remote clients refused). The second start sends `{argv, cwd}`, waits for `ok`, logs Electron's "Another CodeBot (process N) uses this data folder. This start sends its request to that CodeBot and stops." and exits 0. `tauri-plugin-single-instance` is removed. Two data folders run side by side; a test-mode run starts beside a debug app. | Unit tests (two folders, forwarding, pid, a holder that does not answer, the texts against the TS source); test-mode run: two shells with folders A and B side by side, a third start on A exited 0 at once with the warning, A logged the request; socket removed at exit |
| Window state: position, size, the display (multi-monitor), clamped into the work area. Maximized, full screen and minimized bounds are not saved (as Electron). | `main-window-state.ts` | `features/window_state.rs` | Done. The same file as Electron (`codebot-main-window-state-v1.json`). | Unit tests (placement, writes) |
| Main window life: close hides (macOS, or "keep running in the background"), quit with the last window (Windows, Linux), Dock click shows it again, quit hides all windows first. | `main-window.ts`, `index.ts` | `features/lifecycle.rs` | Done. | Unit tests |
| Stopped web content process: the main window loads again with `?restarted=1`, at most 3 times in 60 s, then asks Reload or Quit (when it is shown). A chat window closes. | `main-window.ts` (`render-process-gone`) | `features/renderer_recovery.rs` | Done. macOS: WebKit gives no reason (a crash). Windows: WebView2 `ProcessFailed` with its reason. Linux: WebKitGTK `web-process-terminated`. | Unit tests (rule, reasons, URL, TS constants); a real crash is not run |
| New windows from a page are refused. | `main-window.ts` `setWindowOpenHandler` | `features/mod.rs` `app_window_builder` | Done. | Test-mode run (`window.open` is refused) |
| Navigation guard of the main and chat windows (`will-navigate` to a URL that is not the app). | `main-window.ts` (`if (!isTrustedRendererUrl(targetUrl)) event.preventDefault();`) | `features/navigation.rs`, `features::app_window_builder` (Windows) | Done, main frame only (iframes are not checked, as in Electron). macOS: wry's `decidePolicyForNavigationAction` is wrapped for the guarded web views, and a main-frame navigation (`targetFrame.isMainFrame`, no download) to a URL that is not the app (`permissions::trusted_app_url`) is cancelled. Windows: `on_navigation` (WebView2 `NavigationStarting` is main frame only). Linux: WebKitGTK gives no frame in its navigation policy, so a main-frame load that starts or is redirected away from the app is stopped (`load-changed`, `stop_loading`; the first request can reach the server). As Electron, the refused page is not opened in the system browser (Electron only calls `preventDefault`). | Unit test (allowed and refused URLs, the TS line); test-mode run on macOS: a loopback Velm-like iframe (`127.0.0.1`), a remote desktop-like iframe (`[::1]`, sandboxed), `srcdoc`, `blob:` and `data:` previews loaded, an iframe navigated on, and `location.href = "http://[::1]:port/top.html"` was refused (the page stayed, the server never got `/top.html`); Windows and Linux: cross clippy, Verify on hardware |
| Native dialogs (open, save, message box). | `ipc/*-handlers.ts`, `folder-dialog.ts` | `dialogs.rs`, `native.rs` (CORE3) | CORE3's rows. SHELL-FEAT's own dialogs (close while working, quit, renderer stopped) use the same parts. | (CORE3) |
| Open external links, show an item in its folder. | `shell.openExternal`, `shell.showItemInFolder` in services | `native.rs` `app:open-url` (CORE3); the service channels | CORE3 and service rows. | (CORE3) |
| Clipboard: text, and images (Copy Image) with PNG and TIFF (macOS), DIB and PNG (Windows), GTK pixbuf (Linux). | `webContents.copyImageAt`, `clipboard` | `features/clipboard.rs` | Done. | Unit tests (macOS private pasteboard, not the user's; DIB; data URL) |
| Keep this computer awake (also on battery when set). | `keep-awake.ts` | `features/power.rs` | Done on macOS (IOKit assertion) and Windows (power request). Not on Linux (as Electron: the switch does not exist there). | Unit tests (rule, start and stop of the assertion) |
| Sleep and wake: routines stop before the sleep and start again when the network is back (at most 120 s). | `routine-wake.ts`, `index.ts` `powerMonitor` | `features/power.rs` | Done: macOS (NSWorkspace sleep and wake), Windows (`PowerRegisterSuspendResumeNotification`), Linux (logind `PrepareForSleep`). Waits: the other wake work of `index.ts` (messaging, remote servers, island and dock) belongs to those services. | Unit tests (wake rule, deadline); Signed build (real sleep) |
| Launch at login. | `login-item.ts` | `features/login_item.rs` | Done: macOS `SMAppService`, Windows `Run` value, Linux autostart file. Development runs have no login item (as Electron). | Unit tests (Windows and Linux rules); Signed build (macOS) |
| App behaviour settings (launch at login, background, keep awake, quit guard). | `app-behavior-service.ts`, `ipc/app-inputs.ts` | `features/app_behavior.rs` | Done. The same file as Electron. | Unit tests; test-mode run |
| Web permissions of the app pages (microphone, location, full screen; refuse the rest). | `renderer-permissions.ts` | `features/permissions.rs` | Done. | Unit tests |
| System permission prompts: the texts of the microphone, screen, audio, Automation, calendar, reminder and location prompts; the entitlements. | `electron-builder.yml` `mac.extendInfo`, `build/entitlements.mac.plist` | `Info.plist`, `entitlements.plist` | Done: the same texts and entitlements, less the two JIT entitlements of V8. The screen recording status belongs to the screen capture service. | Unit test (compares the files); Signed build (the prompts) |
| macOS activation policy. | `index.ts` `ensureMacApplicationPresence`, `app.dock.hide` | `main.rs` | Done: a regular app; the test mode is an accessory app with no Dock icon. | Test-mode runs |
| Main log file: `<data>/logs/main/main.log`, 1 MiB then `.1`, mode 0600, redacted, `ISO LEVEL [main] message`. Rust panics go to it. | `provider-log.ts` `startMainLog` | `features/logs.rs`, `main.rs` `init_logging` | Done. | Unit tests; test-mode run |
| Run marker, start attempts, start recovery and crash note. | `run-marker.ts`, `start-attempts.ts`, `start-recovery-window.ts`, `start-recovery-release.ts`, `released-schema-versions.ts`, `download-url.ts`, `installer-download.ts`, `maintenance-service.ts` (`exportStartDiagnostics`), `trace-file.ts` (`summarize`), `index.ts` (`crashReporter.start`, `recordExit`, `forceExitAfterShutdownDeadline`, `recoverFromStartLoop`) | `features/run_marker.rs`, `start_attempts.rs`, `start_recovery.rs`, `crash_note.rs`; hooks in `features/mod.rs` (`setup`, `on_page_load`), `lifecycle.rs`, `power.rs`, `logs.rs`, `quit.rs`, `update.rs`, `main.rs` (`tracked_start`, `start_recovery::gate`) | Done. The run marker (`codebot-run-marker-v1.json`: same record, 0600 writes through `.tmp`, heartbeat 60 s, sleep and wake, OS shut down (macOS `NSWorkspaceWillPowerOffNotification`, Linux logind `PrepareForShutdown`), the first quit reason (`update` from the updater, `signal`, `main_window_closed`, menu, tray, shortcut), the 30 s quit deadline (`quit_timeout`, then exit) and `clean` at exit) and Electron's warning about an unclean previous run. The start attempts (`codebot-start-attempts-v1.json`: same record and `classify`; `failed("error")` when `start` fails, `failed("exception")` from the panic hook, `finished` at the main page's first load, macOS `ApplePersistenceIgnoreState` after a failure) and Electron's warning. At 3 failures the start waits for the recovery window (`data:` page with Electron's HTML and CSS, links through the navigation handler: Try again goes on with the start, Quit and the close quit, Download previous version (when `compatiblePreviousRelease` allows it, with the released schema table and a read-only `codebot.db` read) or latest, Export diagnostics (save dialog, JSON with the trace summary), Open data folder); a second start shows it again; after 15 s without a load or when its web process stops, a native dialog with the same buttons (macOS `NSAlert`, Linux GTK; Windows: the dialog plugin's three: Try again, the download, Quit). The crash note: a fatal signal (macOS, Linux) or unhandled exception (Windows) writes one `.dmp` note to `<data>/Crashpad/completed/` (Electron's crash dump folder), then the crash goes on; so the next start counts a crash as Electron does. Differences: no plush picture (npm assets not bundled; Electron's own no-plush page); the latest-version link opens the update folder (no `latest*.yml` read); the diagnostics name Tauri and the web view in place of Electron, Chromium and Node; in the test mode the window stays hidden and the dialog is not shown (its place quits); a panic in any thread during the start counts as a failed start; Windows has no session-end hook yet (`query-session-end`, `session-end`). | Unit tests (records against the TS shapes and constants, heartbeat, warnings, classify, loop, versions compare, previous release, schema read, page HTML and CSS against the TS source, links, installer URLs, trace summary, texts against the catalog, a real crash and an abort in a child process leave one note); test-mode run (see Checks) |
| Update server URL (Settings > Updates): the saved URL, then `CODEBOT_UPDATE_URL`, then the build's GitHub releases. https, or http on the own network only. | `app-update/update-feed.ts`, `update-feed-service.ts`, `ipc/app-update-handlers.ts` | `features/update_feed.rs` | Done: `app-update:get-feed`, `app-update:set-feed-url`, the same file and log lines as Electron. | Unit tests (URL rules, order, file, catalog texts); test-mode run |
| Updater: check, download (signature checked), install, restart; the restart when idle; the automatic install; the restart readiness; the install refusals; `update.log`. | `update-service.ts`, `idle-restart.ts`, `requested-update.ts` (local part), `update-readiness.ts`, `update-install-guard.ts`, `update-sibling-instances.ts`, `routine-hold-file.ts`, `ipc/update-handlers.ts` | `update.rs` (+ `update/tests.rs`), `native.rs` (the 10 channels go to `Updates::call`), `features/mod.rs` (start, feed change), `lifecycle.rs` (stop, relaunch) | Done for the client side: all 10 `update:*` channels and both events with Electron's phases, progress in percent, codes, catalog texts, times (12 s, 1 h, 90/120/300 s, poll 5 s, grace 1 s, spread 30 min), superseding check, install record (macOS), routine hold, sibling refusal (packaged macOS), read-only bundle and AppImage refusals, `<data>/logs/update/update.log`. On in a packaged app with a public key of the build; `CODEBOT_TAURI_UPDATER` turns it on or off. No signing key or feed exists yet. Not ported: host-managed updates, minimum version, staged rollout, member requests (SRV2 calls `change_settings`). Readiness inputs wait for owners (integration-health 04:35). | Unit tests with a fake updater and app on the paused clock; TS source checks |
| Update preference: `codebot-update-preference-v1.json` in the data folder, `{version: 1, ...}`, defaults as Electron. | `update-preference-store.ts` | `update.rs` | Done (it was `update-preference.json` in the shell's own folder, with another default). Strict read for the channels as Electron; only a server admin's change sends `update:preference-event`. | Unit tests |
| App URL schemes: `codebot-attachment`, `codebot-remote-attachment`, `codebot-avatar`, `codebot-remote-avatar`, `codebot-server-logo`, `codebot-remote-server-logo`. | `session-configuration.ts`, `file-response.ts`, `content-disposition.ts`, `chat-visual-protocol.ts` (headers) | `features/protocols.rs` | Written, off unless `CODEBOT_TAURI_PROTOCOLS=1`; needs CORE3's `main.rs` line and the services' new methods (integration-health 04:35). Not yet: `codebot-visual`, `codebot-remote-visual` (need `chatVisualDocument` and the preview store accessor), explorer files, `codebot-video`. Windows `http://<scheme>.localhost` is mapped back in the shell; the renderer side is open. | Unit tests (ranges, headers, names, address parsing, TS source checks) |
| Tauri capabilities (least privilege). | - | `capabilities/default.json`, `capabilities/overlays.json` | Done: only event listen and unlisten, window start dragging, and toggle maximize (main and chat). | Test-mode run (refused calls) |

## Release steps for the Tauri updater (not done here)

No key is made and no workflow is changed here.

1. Make the updater key pair one time: `cargo tauri signer generate`. Keep the private key and its password as
   repository secrets (`TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`).
2. Put the public key in `crates/tauri-shell/tauri.updater.conf.json` (`plugins.updater.pubkey`). Alternatively, set
   `CODEBOT_UPDATER_PUBKEY` when you build.
3. Build with `--config tauri.release.conf.json --config tauri.updater.conf.json`. This makes the signed updater
   files (`createUpdaterArtifacts`).
4. Make `tauri-latest.json` from the `.sig` files and the file URLs, and upload it with the files to the GitHub
   release. The app reads
   `https://github.com/ibrahimbisen/CodeBot/releases/latest/download/tauri-latest.json`.
5. `dangerousInsecureTransportProtocol` is on so that an http server on the own network works (as in Electron).
   `features/update_feed.rs` refuses all other http URLs.
6. Recommended when all releases are signed by this Tauri CLI: set `requireSignedVersion` (it stops a downgrade
   through an old signed file).
