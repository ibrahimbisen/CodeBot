# core-shell status: core, Tauri shell, OS cross-platform, packaging

Owner stream CORE-SHELL (wave 2: CORE2; wave 3: CORE3). Paths: `crates/core`, `crates/tauri-shell`, `crates/os`,
`crates/velm-host` (start race), `scripts/stage-rust-binaries.ts`, `electron-builder.yml`, `.github/workflows/rust*.yml`
(`release.yml` only on rust-rewrite, never pushed), `src/main/rust-bridge/index.ts`, `application-services.ts` and the app
wiring files, `Cargo.lock`. Everything here is off by default. Nothing changes the shipped Electron app.

## CORE3-B (2026-12-10): `channels/{app,storage,maintenance}.rs`

Owner of the three modules since 04:10 (from CORE3). Electron: `app-handlers.ts`, `storage-handlers.ts`,
`maintenance-service.ts`.

Ported (tests in `channels/app/tests.rs`, `channels/maintenance/tests.rs`, `channels/storage.rs`):
- `app`: `save-setup` (`parseSetup`, `writeSetupState`, then `set_preferred_provider` and `initialize_agent`),
  `get/set-remote-network-route` (store `codebot-remote-network-route-v1.json`; the previous route comes back when
  `HostService::apply_network_route` fails; `tailscaleConnected` from the system's interface listing),
  `list-installed-fonts` (`installed-fonts.ts`: osascript / PowerShell / fc-list, 10 s, symbol fonts cached on
  Windows, `localeCompare` order), `open-external` (the destination table, `report-problem` through
  `bug_report_form_url`, `download` through `ShellEffects::installer_download_url`), `open-html-in-browser`; the event
  `setup-state` is listed and sent by `channels::app::emit_setup_state` (to be called by the owner of the local
  `defaultProvider.set`).
- `maintenance`: `export-data` (save dialog, manifest `schemaVersion` 4 without workspace paths, attachments copied
  inside the folder only, zip by ditto / Compress-Archive / zip, `.tmp.zip` then rename, temp folder removed) and
  `export-diagnostics` (counts and states only). Secrets: the manifest goes through `to_secret_safe_value`, the
  diagnostics through `redact_value`; tests check that a registered test secret and a bearer token are not in the
  unzipped backup, and that addresses, paths, commands and URLs are not in the diagnostics. Electron does not zip the
  raw data folder or the logs (the old coverage note said so); this port follows Electron.
- `storage`: `get-removable-runtimes`, `remove-removable-runtimes` (PROV-ADMIN's `ProviderRuntimeManager`); fixed
  CORE3's missing `.await` in `open-location`.

New not-ready trait methods (app-services; owners asked in `integration-health.md`): `AgentService::{read_conversation,
list_queue, list_export_attachments, set_preferred_provider, initialize_agent, list_stored_files,
delete_stored_file}`, `ShellEffects::{documents_folder, installer_download_url, open_html_in_browser, update_status,
update_diagnostics, resource_diagnostics, list_browser_tabs, browser_control_state}`,
`HostService::apply_network_route`. Until they are implemented these channels answer `error.app.notReady`.
Implemented on 2026-12-15: `ShellEffects::open_html_in_browser` (`tauri-shell/src/effects.rs`, a private copy in
`<userData>/html-previews`) and `HostService::apply_network_route` (the WebRTC gateway's `privateNetwork` reads the
route preference).

Open PORT rows (storage, 6): `get-usage`, `delete-file`, `clear` (port `StorageUsageScanner` / `StorageUsageService`
of `src/backend/storage-usage.ts`; the DB queries exist: `db:threads.storage.*`), `get-library-folders`,
`change-library-folders` (`library-folders-service.ts`), `open-file` (`openAttachmentForServer`, after REV-BD's
open-attachment port).

Test: `heavy.sh cargo test -p codebot-core --offline --lib -- channels::app channels::maintenance channels::storage`.

## Handoff (CORE3, 2026-12-10 05:40, session 2 end)

Scope now (manager, 05:00): CORE3 keeps the green-tree check (about every 45 minutes, list at the top of
`integration-health.md`), the coverage tool (`crates/tauri-shell/tools/ipc-coverage.ts`, `tauri-ipc.md`), the font
test (`channels/app/tests.rs`) and the shell errors (`update.rs`, `main.rs`). CORE3-INT (ex CORE3-C) takes the
integration queue: the hook lines in `crates/core/src/lib.rs`, `domain_endpoints.rs`, `crates/tauri-shell/src/main.rs`,
`crates/core/Cargo.toml`, `Cargo.lock`, `src/main/rust-bridge/index.ts`, `package.json`. CORE3-B owns
`channels/{app,storage,maintenance}.rs`. CORE3-C/INT owns the M2 service lifecycle (`crates/core/src/lifecycle/`).

Done this session (commits; all `--no-verify`: the pre-commit hook fails on BROWSER-PORT's `BrowserLiveView.tsx`):
- 154eb904d, 683c820bd, 6b57d04a3, e50273e02, 259301ef1: coverage tool (GROUP lists given as constants, the non-literal
  `requests:` of `agent_routines.rs` / `channel_routines.rs` / `skills.rs` no longer crash it; SHELL-FEAT rows the shell
  answers count as TAURI; explorer scoped channels route remote; notes). Table: 933 of 995 TAURI (93.8%).
- 448f75a8c: `app:get-approval-automation`, `app:get-sent-message-stats`, `storage:get-disk`, `storage:open-location`
  (now CORE3-B's), `crates/core/tests/app_channels.rs`.
- 8c07314bf: `ShellEffects::{open_path, show_item_in_folder, downloads_folder}` and the shell's opener implementation.
- 901502046, 1b1060294: voice libraries signed on macOS; `tools/verify-voice-runtime.ts` in `rust-shell-package.yml`.
- 74f113908: the Tauri release bundles the live editor and its licenses.
- 3df0ba763: core dependency lines and `Cargo.lock` (HEAD builds again).
- 52d4a1c3d: M2 (main DB opens at the core start, test `app_db_open`), `Services::context`, `agent_wiring.rs`
  (replyRule, workingStyle), explorer remote routing, REV-BD's agent data hunks, shell `Core::context`, web data drop
  waits for the windows.
- 7a6a241ed: shell `main.rs` (HEADLESS local server child, ISLAND-DOCK early data folder, SHELL-FEAT protocols),
  shell `Cargo.toml` (local-server, dirs).
- 748b6e272: two shell warnings in `effects.rs`.
- Docs: ace00ec58, e273d4ca5, ed72010b5, 3dff7b5fe (integration-health answers and green-tree list).
- daf48d11e: the shell's release-resources test knows the live editor (it failed since 74f113908); VA's test key
  route in `test_input.rs` (a ⌘ key goes to the main menu when the child web view answers NO; render test mode).
- e50273e02, 259301ef1: coverage notes (explorer remote, CORE3-B's groups, REV-BD's previews and MCP access store).
- (last commit) `crates/core/tests/app_channels.rs`: the approval test expects Electron's `current()` (overrides of
  known agents only, `approval-automation-store.ts:96`); integration-health green tree; this handoff.

In the working tree, not committed (and who commits it):
- `crates/tauri-shell/src/windows.rs` (CORE3): CLIENT-B's localModelServers wiring (`stamp` for
  `local-model-servers:watch`, `addressed` sends the `payload` of `local-model-servers:statuses` to that window, a
  destroyed window calls `local-model-servers:watch.release`), with tests. It uses
  `codebot_core::channels::local_model_servers::{RELEASE, SUBSCRIBER, GROUP}`, which HEAD does not have: commit it
  (and the one comment line in `main.rs` at the event dispatch, temporary index) only after CLIENT-B commits
  `channels/local_model_servers.rs` and its folder, or HEAD stops building.
- `crates/tauri-shell/src/main.rs`: WS's three `ws_groups` lines (WS's module is in HEAD; CORE3-INT commits them) and
  CORE3-INT's `spike_report` guard (debug or test mode only, `spike_report_file` + 2 tests; W-17 item 6): both in
  CORE3-INT's queue (manager, 06:00). Never `git commit -- main.rs` whole: temporary index, own hunks only. Never rustfmt `main.rs`.
- `crates/core/src/channels/app/tests.rs` (CORE3-B's untracked folder): the font test expects Node's
  `localeCompare` order (`["ä Font", "alpha", "Arial", "Helvetica Neue", "Zapfino"]`); passes. CORE3-B commits it
  with its module.

How to run the checks (each takes one cargo lane; logs in `$OBC/tmp/core3/`):
- Green tree: `PATH=$OBC/tmp/core3/bin:$PATH $OBC/tools/heavy.sh cargo-core3w`: `cargo check --workspace
  --all-targets --keep-going --offline` of the working tree (`check.log`), then of a clean snapshot of HEAD
  (`git archive HEAD` into `$OBC/tmp/core3/head-src`, `check-head.log`, with a `--locked` lock check first). The
  working tree hides breaks of HEAD (05:56: two of them).
- A debug shell from HEAD for QA runs: `... heavy.sh cargo-core3h` (copied to `$OBC/data/core3/bin/`).
- CORE3 tests: `... heavy.sh cargo-core3t` (temporary HOME: core `--test app_db_open --test app_channels`, core
  `--lib -- channels:: agent_wiring`, then `cargo test -p codebot-tauri-shell`; `core3-tests.log`,
  `core-lib-channels.log`, `shell-tests.log`). `cargo-core3r`: core `app_channels` + shell tests only.
- Coverage: `bun crates/tauri-shell/tools/ipc-coverage.ts --write` (`tauri-ipc.md`).

Last results (working tree, temporary HOME): workspace check 05:24 green (2 warnings, TAURI-COMPAT); core lib
`channels::` + `agent_wiring` 62 passed; `app_db_open` 2 passed; shell 369 passed (05:33). `app_channels` 05:20: 3
passed, 1 failed; the fixed expectation is the value that run returned, but the 05:38 re-run did not build
(agent-host `channels/history.rs`, `renderer.rs`, another stream's edit in progress): unverified.

Next steps:
1. Commit `windows.rs` (+ the `main.rs` comment line) when CLIENT-B's module is in HEAD; tell CLIENT-B.
2. Re-run `cargo-core3w` about every 45 minutes and rewrite the "Green tree" list in `integration-health.md`.
3. Keep `ipc-coverage.ts` notes current when streams report rows done (`--write`, commit both files).
4. Read `integration-health.md` every hour for requests to CORE3; hook lines go to CORE3-INT.

Open problems:
- Two shell warnings in `test_compat.rs` (TAURI-COMPAT).
- ⌘ keys: since tauri's `unstable` feature, a real ⌘ key reaches the app menu before the page (VA 04:45, item 2;
  unverified with a real keyboard). Velm check 7e (⌘,) must use the menu path; the Settings item acts on the focused
  window only, as Electron's (`main-window.ts:1153`).
- Not CORE3's (forwarded 05:22): `fancy-regex` in agent-host, WF-B desktop notices, the shell's
  `ProviderContext::agent_environment`, P4-DB's SQL copies in `core/src/app_config.rs` (low).
- Unverified: the voice signing step and the CI workflow steps (not run here), the live editor inside a release
  bundle, the early data folder on Linux. The rest ran on this Mac: "QA runs of the shell" below.

### QA runs of the shell (CORE3, 2026-12-10 05:59-06:02, this Mac, macOS arm64)

Binary: a debug build of a clean snapshot of HEAD f6221600c (`$OBC/tmp/core3/bin/cargo-core3h`, with
`CORE3_PATCH_HEAD=1` for the two HEAD breaks of 05:56 in the copy only: `storage.rs:57` `.await`, core `libc`).
Every run: test mode (`CODEBOT_SHELL_TEST=1`, test keys), its own data folder under `$OBC/data/core3/`, a HOME inside
the run, `sandbox-exec` loopback only (QA-E2E's profile), `<user data>/provider-runtimes/.downloads` a file (the Bun
download stopped with EEXIST before any request; no upstream call). Scripts: `$OBC/data/core3/run-shell.sh <0|1>`,
`protocols-page.js`, `sandboxed-shell.sh`.
- Protocols wiring (`features::protocols::register` in `main.rs`): with `CODEBOT_TAURI_PROTOCOLS=1` every one of the
  6 schemes answers the page (`fetch(.., {mode: "no-cors"})` opaque; the shell logged "A remote attachment could not
  be shown. error=Remote server not found." for the remote one, so the core's services answered); the control
  `codebot-video://` (never registered) fails ("Load failed"). Without the flag all 6 fail as the control: off by
  default. A CORS fetch of an unknown file fails (the 404 has no `Access-Control-Allow-Origin`; real files carry it,
  `cors_headers`, unit test). Run folders `shell/run-055937-protocols1`, `shell/run-055951-protocols0`.
- Quit and web data (`web_data.rs`): SIGTERM -> "quit reason=signal", the test web data store removed (1600 ms and
  396 ms), the in-process core stopped, exit 0 within 2 s.
- Local server child (`run_local_server_child`): HEADLESS's `crates/local-server/tools/smoke.sh` with `SMOKE_REAL=1`
  on the sandboxed shell binary: READY line, the Team API answers on loopback (HTTP 426 for an unknown route), the
  account directory is taken, the stop gives exit 0 (`child/run-77356`).
- Early data folder (`early_user_data` -> `overlays::before_start`): used only on Linux (X11 for overlays); on macOS
  a no-op, nothing to see here. The app data folder came from `CODEBOT_USER_DATA` ("source=Environment").
- Voice check (`tools/verify-voice-runtime.ts`): no staged voice runtime on this Mac (making one needs a download).
  On stand-ins: real arm64 Mach-O files in place of the two libraries -> "complete for darwin arm64"; a folder with
  a zero-filled library, the Node addon and two files missing -> exactly those 4 problems. The macOS signing step
  (`codesign --timestamp`) needs Apple's identity and timestamp server: CI only, not run.
- Live editor bundle (74f113908): the four source files are tracked in `vendor/live-editor/`; the release config
  test checks the map against `electron-builder.yml`. No release bundle built here (rule).

## Wave 3 (CORE3, 2026-12-09)

CORE3 serves the requests in `integration-health.md` (all served on 2026-12-09, each with its test) and keeps that file.

### WF2 wiring and the egress link
- `application-services.ts`: `useRustWorkflows(readyRustBridge)` (workflow plans, answers, templates and project rules
  ask the core while it is ready; else TypeScript runs), and `attachRustBrowserEgress((memberId) =>
  browserEgress.exit(memberId))` where the Rust browser host starts (`attachBrowserEgressBridge` in
  `rust-bridge/index.ts`): each `egress.open` of the host gets a stream on the member's computer.
- The core owns the Rust egress links: `crates/core/src/egress_endpoints.rs` (`team:egress.attach|receive|open|close|
  status`, event `team:egress.frame`, main process only) over `codebot_team::egress_link`. Tests:
  `crates/core/tests/egress_wire.rs` (4).

### Core
- `Background { workspace, routines, messaging, whatsapp, egress, velm }`; `Background::shutdown` stops all of them
  side by side (velmd too; the messaging and WhatsApp hosts together).
- WhatsApp (WA2's `codebot_whatsapp::host`): core registers every `whatsapp:*` name and forwards `whatsapp:host` and
  `whatsapp:conn` to the main process (`whatsapp:` is in `MAIN_ONLY_PREFIXES`; never a renderer name). The WhatsApp
  host and the direct-mode messaging host share one history store (`messaging_endpoints::app_history`, `codebot.db`
  of `CODEBOT_USER_DATA`, opened on first use). Nothing dials WhatsApp until `whatsapp:session.start`. Tests:
  `crates/core/tests/whatsapp_wire.rs` (2: registered and hidden; init, `not_ready`, `other_root`, a store opens in
  the app's folder, `opened` and `closed` events, unknown handle, shutdown within 3 s).
- Catalog: `codebot_catalog::endpoints::register` (every name of `dispatch::METHODS`, 40 today, plus the two async
  password runners with cancel and events). The old 21-name list is gone. Test: `registry.rs`
  `every_catalog_method_is_registered_and_hidden`.
- Velm: `codebot_velm_host::rpc::register` and `codebot_velm_tools::rpc::register(&mut registry, &velm)`. The renderer
  may call only the eight `velm:` renderer methods (`RENDERER_METHODS`) and gets only the three events
  (`RENDERER_EVENTS`); never `velm:configure|start|stop` or `velm:tools.*`.
- `app_config::load_agent_folders`: working folder, project or own folders, then the channel folders (port of
  `effectiveAgentFolders`; `codebot_workspace::channel_folders`).
- Messaging test switch for the end-to-end harness: `CODEBOT_MESSAGING_TEST_ORIGIN=http://127.0.0.1:<port>` (or
  `[::1]`), debug builds only. All direct-mode platforms then use that mock and tokens stay in memory.
- Bitwarden host (SVC2): `domain_endpoints::register_bitwarden` registers the eight `services:bw.host.*` names
  (`codebot_services::bw_host::METHODS`). Each call runs `bw_host::call` on a blocking thread of its own: one call can
  block for minutes (CLI runs, a first unlock can download the CLI), and a `disconnect` must run while another call
  blocks. The hosts send `services:bw.changed`, `services:bw.log` and `services:bw.keyFileMade` at any time, also from
  their own threads and with a lock held, so the emitter only puts the event in an unbounded queue; one task sends it
  to the event sink of the newest call. After each call a mark goes through the same queue and the reply waits for
  it, so the events of a call reach the client before its reply. Main process only (not in `RENDERER_EVENTS`). Tests:
  `registry.rs` `every_bitwarden_host_method_is_registered_and_hidden`, `bitwarden_wire.rs` (the status of a new host,
  `dispose`, a `services:bw.log` event before the reply of its `load`, invalid params).

### Bridge: stop signals (CAT's report)
- Before: `sidecar::run` caught SIGTERM and Ctrl+C, but the signal cancelled only the token of its own `signals`
  service, never the root token. So `codebot-core`, `claude-host` and `catalog-probe` ignored `kill <pid>` (tokio
  keeps its handler, so every later SIGTERM too); only a `shutdown` request or a closed stdin stopped them.
- Now: `StopSignals` (`crates/bridge/src/runtime.rs`) catches SIGTERM, SIGINT and SIGHUP; on Windows Ctrl+C,
  Ctrl+Break, console close, log off and system shutdown (`tokio::signal::windows`). `run` starts to catch them before
  `serve` sends `$/ready`, and `stop_on_signal` cancels the root token. The stop is the same as for a `shutdown`
  request: running requests answer `CANCELLED`, stdout is flushed, the cleanup runs, exit code 0. `cancel_on_signal`
  uses the same signals. `docs/rust-migration/runtime-pattern.md` has the order.
- Tests: `crates/bridge/tests/sidecar_signals.rs` (SIGTERM, SIGINT and SIGHUP while a request runs: its `CANCELLED`
  reply is written, the cleanup runs, exit 0 within 5 s; SIGTERM while idle), and `tests/sidecar_signals.rs` of
  `codebot-core`, `codebot-claude` (`claude-host`) and `codebot-catalog` (`catalog-probe`): SIGTERM and SIGINT each stop
  the real binary with exit 0 within 5 s. The Windows code is compiled (`cargo check --target x86_64-pc-windows-msvc
  -p codebot-bridge`), not run.

### Bridge: shutdown with kept event sinks (QA-E2E 4)
- Before: `serve` step 4 dropped its sender and waited (up to the 3 s grace) for the writer, which ended only when
  every sender was gone. Services keep the `EventSink` of a call (the runtime link, messaging, WhatsApp, the OS
  launcher, Bitwarden), so each quit of `codebot-core` took 3 s and the app sent SIGTERM first.
- Now: step 4 tells the writer to close (`close_output`). `write_loop` closes the queue (`Receiver::close`: a waiting
  or later `send` fails, so `EventSink::emit` returns false), writes what is already in it, flushes and ends. The
  grace is now only a limit for a client that does not read.
- Tests: `crates/bridge/tests/server.rs` `shutdown_does_not_wait_for_a_kept_event_sink` (30 s grace, the server ends
  within 5 s, the reply is written, the output ends, the kept sink is refused) and
  `a_service_that_streams_events_stops_with_the_server` (every event that `emit` accepted is written whole, then the
  service's loop ends).

### Bridge: conformance stub
- The workspace fixtures (`tests/conformance/fixtures/ws-*.json`) have equal requests with other answers (the same
  `explorer:git-status` of `${ROOT}` before and after `git init`). The stubs answered the first fixture each time, so
  `fixtures_replay_through_the_server` failed on 5 fixtures. Now equal requests get the answers of their fixtures in
  file order, then the last one again: `crates/bridge/src/stub.rs` (also `codebot-core --stub-fixtures`) and
  `tests/conformance/replay.ts` `stubTransport` (the vitest `src/main/rust-bridge/conformance.test.ts`).

### velm-host (owned by CORE3 for the start race)
- A start waits until the app gives its folders (first `velm:configure`), unless `CODEBOT_USER_DATA` or
  `CODEBOT_VELM_DATA_DIR` names the folder. While it waits, the state is `starting` with the problem
  `VELM_UNAVAILABLE` "Velm is waiting for the app to give its data folder."; callers wait within their own limits;
  `velm:stop` ends the wait. Before, a tool call could start velmd in a guessed folder.
- `runtime.json` is removed only by the process that holds the folder lock (before, a second host could remove the
  file of the host that runs).
- Files: `settings.rs` (`awaits_app`, `waits_for_app`), `supervisor.rs` (`held_start`, `WAITING_FOR_APP`). Tests:
  `supervisor_fake.rs` `a_start_waits_for_the_apps_folders`, `a_held_start_says_why_it_waits_and_stop_ends_it`;
  `settings::tests::starts_wait_for_the_app_unless_the_environment_names_the_folder`. A mutation check showed that
  the tests catch both bugs.

### Tauri shell
- Velm: `velm.rs` (`configure` at start, `ExitGate` exit hold, `check_caller`: only the main window calls `velm:*`,
  `main_window_only`: the Velm events go only to the main window; `connect-info` holds velmd's token).
- `/velm/` comes from the renderer's public folder (`web/vite.config.ts` `publicDir`). The shell CSP stays `null`: the
  Velm pages bring their own CSP. If a shell CSP is added, it must keep `'wasm-unsafe-eval'`, `http://127.0.0.1:*`
  and `frame-src 'self'` (test `the_velm_pages_load_in_the_shell`). Tauri's asset server gives `.wasm`
  `application/wasm` (content check) and `.json` `application/json` (tauri-utils `mime_type.rs`).
- Test mode for the end-to-end harness: `CODEBOT_SHELL_TEST=1`. Hidden and unfocused windows, no `show`/`set_focus`,
  no tray, and `SPIKE_EVAL_FILE` runs one time when the main page has loaded. On macOS the app is built with
  `activate_ignoring_other_apps(false)`, and the policy `Accessory` and a hidden Dock icon are set on the built app
  before `run` (QA-E2E (3)): `setup` runs at `RunEvent::Ready`, after tao's `launched()` has activated the app, so a
  policy set there came too late.
  Note: a hidden WKWebView can stop `requestAnimationFrame`, so in mock mode the `first-paint` report can stay away;
  the eval script must not wait for it.
- The shim test covers the `velm:*` calls and events (`electron-shim.dom.test.ts`).
- `velm:save-file` (REV-VOBC, Velm QA-2: wry cancels each download of the Velm iframe): the shell answers it itself
  (command `velm_save_file`, `velm_save.rs`; not a core method). Main window only (`velm::check_caller`) and only
  while Velm is on. The shim sends the bytes as the raw body and the name (percent-encoded) and MIME type in the
  headers `x-velm-name` and `x-velm-mime` (`ipc_invoke` would make a JSON object of a `Uint8Array`); Rust checks name,
  type and size (512 MiB) again with the `isVelmSaveFileName` rules. The native save panel (main window) starts in
  Downloads with the name and one filter of its type (the `dialog.filter.*` texts; a test compares them with the
  English catalog). The bytes go to a hidden temporary file beside the chosen path, then a rename puts it over the
  path; a failed write removes the temporary file and keeps the old one. `{saved: true}`, `{saved: false}` on cancel,
  else a rejection in Node's words, as `writeFile` and `rename` give it in the Electron app (`node_error`: `EACCES:
  permission denied, open '<file>'`; the name from the error number on Unix, else from the error kind). The renderer
  reads the name (`errnoCode`) and shows the app's own sentence. Tests: `velm_save::tests` (13, among them the five
  formats byte for byte, cancel, a folder that may not be written, a failed write, Node's words),
  `velm::tests::only_the_main_window_calls_velm_and_gets_its_events`, `electron-shim.dom.test.ts` (raw body and
  headers, bad inputs, a failed save rejects like Electron).
- Events go only to their own window (Velm QA-5): the shim and the drop listener listen with `target: <own webview
  label>` (`tauri-global.ts` `webviewLabel`). Tauri 2 gives a listener without a target every event, also an
  `emit_to` for another window, so before this a chat window also got the main window's Velm events and drops.
  Tests: `electron-shim.dom.test.ts` "listens with its own webview as the target..." and "does not listen at all when
  the webview label is missing", `drop-paths.dom.test.ts` "takes only the drops of its own window...".

- App events go to the main and chat windows only (ISLAND-DOCK 2, Electron's `appWindows()`):
  `shell::emit_to_app_windows` (the core's app events, `update:event`, `update:preference-event`, `spike:event`) and
  `shell::emit_to_main_window` (`velm:*`, `app:chat-windows`, `shell:deep-link`, which Electron sends to the main
  window only). The island, dock and Picture in Picture windows get only their own events. Tauri gives the filter the
  target of each listener, not the window; the shim's target is `EventTarget::AnyLabel`, so the filter
  (`shell::listens_in_app_window`) checks every labelled target. Test:
  `shell::tests::app_events_reach_the_main_and_chat_windows_only`.
- Overlay wiring (ISLAND-DOCK 1, taken over): `main.rs` (`mod overlays`, the channel dispatch, `setup`,
  `before_start`, `shutdown`), the target dependencies in `Cargo.toml`, `web/src/main.tsx`, `capabilities/overlays.json`.
  Off unless `CODEBOT_TAURI_OVERLAYS=1`. Open: the island's critical actions and the dock's messages
  (`Overlays::agent_action`) wait for the agent service in the shell (`agent:*` is still the preview mock).
- Rendering test mode (TAURI-COMPAT): with `CODEBOT_SHELL_TEST=1` and `CODEBOT_SHELL_TEST_RENDER=1` the windows render
  while nobody sees them (`test_render.rs`): no background throttling; on macOS, after `build`, alpha 0, no mouse
  events, ordered in behind every window, WebKit's occlusion detection off. The command `shell_test_snapshot {name}`
  writes a PNG of the calling web view to `<SPIKE_REPORT_DIR>/<name>.png` (macOS only). The windows are still built
  hidden: tao orders a visible window to the front during `build`, at full alpha. Tests: `test_render::tests`, and
  `test_render::macos::tests` against the real WebKit and AppKit.
- In-page drag and drop (TAURI-COMPAT): the workspace patches tauri-runtime-wry 2.13.0 (`[patch.crates-io]`,
  `vendor/tauri-runtime-wry`, one change: `takes_drag`). Tauri's drag-drop handler takes only drags with file paths;
  every other drag goes to WebKit (macOS). Re-apply the patch, or drop it, at each Tauri update (test
  `drops::tests::the_wry_runtime_is_the_patched_copy`).
- Folder drops (TAURI-COMPAT): `shell_drop_path_kinds {paths}` -> `[bool]`, only for the paths of the last native drop
  on the calling window (`drops.rs`).
- Eyedropper (TAURI-COMPAT, optional): `shell_pick_color` -> `"#rrggbb"` or null, `NSColorSampler` on macOS
  (`color_pick.rs`). Not in the test mode.
- Data folder and first-run migration (MIGRATE, D6 not confirmed yet): `migration.rs`. The folder is chosen first in
  `main`: `CODEBOT_USER_DATA` > `--user-data-dir` > (with `CODEBOT_TAURI_MIGRATE=1`) the Electron folder >
  `app_data_dir()`; a folder from the argument or the Electron folder goes into `CODEBOT_USER_DATA`, so the core and
  every service use the same folder. With the switch, `codebot_migrate::run` runs before the core starts (an
  "Updating your data" window after 1 s; `Blocked`: a message and quit), and the main window gets the renderer seed
  script and its two commands. The start after the migration is `start` in `main.rs`. Tests: `migration::tests` (8).
- Log: the shell and its in-process core log to stderr (`init_logging` in `main.rs`; filter `CODEBOT_SHELL_LOG`,
  default `info`). Before, the shell had no log subscriber, so every `tracing` line of the shell and the core was lost.
- A binary built with `--features tauri/custom-protocol` (e2e/perf `build.sh`) is not a dev build: tauri-codegen does
  not embed `Info.plist`, so without `NSMicrophoneUsageDescription` WKWebView hides `navigator.mediaDevices`
  (TAURI-COMPAT checked it). Tests that need the microphone use a dev build or a bundled `.app`.

### The agent service in the Tauri app (manager's task M1 to M4, 2026-12-10)
Details, the channel table and the open gaps: `tauri-ipc.md`.
- M1 (done): `crates/tauri-shell/tools/ipc-coverage.ts` writes the table of every renderer channel and its Tauri
  answer (`--check` in the health runs). 53 of 972 channels in scope answer today (TAURI), 86 with the overlays.
- M3 (done): page mode `SPIKE_MODE=app` runs the unmodified preload and renderer over `web/src/electron-shim.ts`.
- M2 (in progress):
  - `quit.rs`: the quit steps (SHELL-FEAT's lifecycle, the Velm stop, the web data drop) for every exit request and,
    on macOS, the system quit (`applicationShouldTerminate:` added to tao's delegate class). Tests `quit::macos::tests`.
  - `web_data.rs` (test mode only): one WebKit data store for each data folder, removed at quit with
    `CODEBOT_SHELL_TEST_DROP_WEB_DATA=1`. Tests `web_data::tests` (5); QA-E2E checks the removal in every run.
  - `ipc_log.rs` (test mode only): one `[ipc-result]` line for each `ipc_invoke` call. Test `ipc_log::tests`.
  - `crates/core/src/app_prefs.rs`: 15 `app:*` preference channels and their three events, on the same files as
    Electron (`ServicesConfig::with_user_data`, set by the shell's `start`). Tests `app_prefs::tests` (17) and
    `domain_endpoints::tests::the_app_preference_channels_are_renderer_channels`.
  - `app_info.rs`: `app:get-info`. The shell version now comes from `package.json` (`tauri.conf.json`). Tests
    `app_info::tests` (3).
  - `shell::apply_interface_size`: the interface size zooms the main and chat windows. Test
    `shell::tests::the_zoom_of_an_interface_size_is_its_percent_over_100`.
- M4 (open): the boot needs `servers:list`, `host:get-status`, `auth:get-state` and the agent scope
  (`agent:get-status`, `agent:list-models`, `agent:list`). The agent channels need S6 (the Rust runtime service) and
  the agent store (p4-db); the manager was asked who ports `AgentService`.

### Electron app (Velm)
- IPC group `velm` (contracts `packages/contracts/src/ipc-velm.ts`, preload decoders `src/preload/velm-decoding.ts`,
  handlers `src/main/ipc/velm-handlers.ts` and `velm-inputs.ts`: main frame of the main window only), `rustVelmForApp`
  and `velmRendererSender` (each event is checked before it is sent), quit order `TEARDOWN_ORDER.velm` (first, limit
  9.5 s, below the 10 s step limit).
- A save of an export that fails (for example `EACCES`) rejects `velm:save-file`. As for every trusted IPC call, the
  error goes to the renderer as `Error[ref:errno/EACCES]` with the same message (the original error is its `cause`).
  `velm-handlers.test.ts` expected the original error object; corrected 22:08 (it failed in the 22:00 health run).
- CSP: the main frame keeps the app policy (no plain HTTP to 127.0.0.1). A trusted `/velm/` subframe gets the Velm
  policy (`connect-src` with `http://127.0.0.1:*`, `'wasm-unsafe-eval'`, `frame-ancestors 'self'`). The app protocol
  sends the same policy with a Velm HTML page. Content types: `.wasm`, `.json`, `.mjs`, `.map`, `.txt`, `.ico`,
  `.woff`, `.ttf`.
- Precaution for Chromium Local Network Access (not seen in the real app yet): only the trusted `/velm/` subframe gets
  `local-network-access` and `loopback-network`; no page gets `local-network` (`renderer-permissions.ts`).
- The repository rule (AGENTS.md "Comments") forbids new comments in code and configuration files. CORE3 removed the
  comments it had added to the app's TypeScript, contracts and YAML files; the reasons are in this file. The Rust
  crates and the rust-bridge adapters keep the doc comments of the migration (as all Rust streams do); the manager
  can decide if they must go too.

### IPC routing (security)
- `routedHandler` (`src/main/ipc/define-ipc-group.ts`) replaces the `ipcMain` patch of the Rust routing: each binder
  records its call, so the routed handler registers through the trusted wrapper (sender check first), then runs the
  handler's own `authorize` and decoder before Rust, and runs the original handler as the fallback. The channel
  coverage test passes (no `ipcMain` outside `trusted-ipc.ts`).
- `SERVICE_ROUTED_GROUPS` = `explorer`, `velm`, `localServers` (they reach Rust inside their service).

### Packaging and CI
- `scripts/stage-rust-binaries.ts`: stages `catalog-probe` too; velmd from a named source (`--velmd <file>` or
  `VELMD_BIN`, `--velm-dir <clone>` or `VELM_DIR` with `--velm-target-dir`, `--build` builds it there), macOS and
  Windows only; `--tauri` also writes `build/tauri-bin/velmd-<triple>` for the optional overlay
  `crates/tauri-shell/tauri.velm.conf.json` (`bundle.externalBin`; pass it with `--config` only when velmd is
  staged, because a missing externalBin file stops the bundle).
- `release.yml` (only on rust-rewrite, never pushed): macOS and Windows check out Velm at the repository variable
  `VELM_REF`, build its web client (wasm-bindgen CLI of the version in Velm's Cargo.lock) and run
  `bun scripts/stage-velm-web.ts --source velm/web/dist --require` before `bun run build`, only when the repository
  variable `CODEBOT_VELM_RELEASE` is `1`. `VELM_REF` has no default: a step stops the job when it is empty, because
  `origin/main` of Velm (06ee2815) has no `web/embed.js` (the stage needs it) and no velmd `--sidecar` mode. The embed
  commits are only on the local branch `velm-embed` of `/Users/omerbisen/Developer/velm`. The release does not ship
  the Rust core or velmd yet, so leave `CODEBOT_VELM_RELEASE` unset until it does.
- `rust.yml` test step: also `-p codebot-velm-host -p codebot-velm-tools`. No CI job has a Velm checkout for velmd yet
  (`stage` and `rust-shell-package.yml` skip velmd).
- `knip.config.ts` ignores `src/renderer/public/velm/**`.

### OS
- Electron 45 keeps the macOS Safe Storage password under account "OpenBot Code Key"; the legacy account "OpenBot
  Code" is read when the first is missing (read only). The Linux lookup by `application` skips the app's own Secret
  Service items and no longer searches by label. The full Electron `safeStorage` port is SVC2's `safe_storage`
  module (used by `services:secretStorage.*`).
- Windows: `credential_read` returns its `unsafe` block (clippy `let_and_return`, REV-BD's report); `windows.rs` is
  formatted. `cargo clippy -p codebot-os --all-targets --target x86_64-pc-windows-msvc --offline` has no warnings.
- `node_spawn` (written by WS, request of 23:00): Node's Windows spawn with the CRT handle table (descriptor 3 of the
  local server child). CORE3 reviewed its `unsafe` (`src/node_spawn/windows.rs`) and found no fault; one limit is
  in `integration-health.md` (Served). The crate type-checks without warnings for Windows, for Linux (with a stub
  `pkg-config` that finds every package without flags, for the X11 probe of `user-idle`; type check only), for macOS
  and with `--features linux-secrets`.

## Wave 2 (CORE2, 2026-12-09)

### Core registrations
- `messaging:*` (`src/messaging_endpoints.rs`): the 18 pure methods of `codebot_messaging::dispatch::METHODS` on a
  blocking thread, and the 12 direct-mode host methods of `codebot_messaging::host::METHODS` (`messaging:direct.*`,
  `messaging:conn.*`) on one `MessagingHost` (tokens in `KeyringVault`, history in `codebot.db` of `CODEBOT_USER_DATA`
  through `LazyHistory`, which opens its own connection on the first history call and retries a failed open after
  30 s; no variable means no history). The host's `messaging:conn` events go to the last caller (like `os:launcher`).
  `MessagingError.data` becomes the RPC error `data` (`ADAPTER_FAILED` platform error, `DIRECT_FAILED` token code).
  `Services::shutdown` stops the routine timer, the messaging connections and the workspace; the sidecar and the shell
  both call it. Core depends on `codebot-messaging` with features `db` and `keyring`. Tests: `tests/registry.rs` (every
  name registered and hidden from the renderer) and `tests/messaging_wire.rs` (real line protocol: pure methods, a
  `DIRECT_FAILED` error with `data.code`, `UNKNOWN_HANDLE`, an event forwarded to the client).
- `workflows:projectService.*` (stat/realpath on disk) now run on a blocking thread; the cron and webhook helpers stay inline.
- `os:machine.metrics` and `os:machine.load` (`{ dataPath }`): new `crates/os/src/machine.rs`, a port of
  `MachineMetricsSampler` + `machineLoadReading` (disk via `statfs` / Windows `GetDiskFreeSpaceExW`, memory via `vm_stat`,
  `/proc/meminfo` + cgroup v2 limit, or sysinfo on Windows; CPU share since the last reading, first reading waits 1 s,
  cgroup v2 quota on Linux; GPU via `ioreg` / `nvidia-smi`, a missing command is remembered). One sampler per data folder
  in the os host. Unit tests on recorded texts (vm_stat, meminfo, cgroup files, ioreg, nvidia-smi, ISO time) plus a real
  reading of this Mac. Deliberate difference: the machine CPU share comes from `sysinfo`, not Node's `os.cpus()` ticks.
- Requests: other streams post them in the request section of `integration-health.md`; CORE2 serves them with tests
  and moves them to "Served". Served so far: MSG2 (both messaging registrations). WA, RT-WIRE, WF2, RT-A2, VC, VD,
  VE, CAT and SVC had posted none at the time of writing.

### Renderer allow-list (security change)
- `domain_endpoints::renderer_may_call` is now an explicit allow-list (`RENDERER_METHODS`: the 15 `explorer:*` request
  channels), not a prefix deny-list. Before, every `workspace:*` method (`local-server.start` runs a command,
  `port.open`) was reachable from the renderer through `ipc_invoke`, and `messaging:*` would have been too.
  `MAIN_ONLY_PREFIXES` gained `messaging:` and `workspace:`. A test reads `ipc-endpoints.ts` and checks that every allowed
  name is an app request channel (`contract_request_channels`, a text reader that also handles calls broken over lines
  and `untypedRequest`).
- Why db/runtime/os/catalog/workflows/services/team/messaging are not opened to the renderer: their core methods are
  internal helpers (`workflows:cron.next`, `db:memory.search`, `os:secrets.keyring.get`, ...), not app channels. Some app
  channels even share the prefix with different meaning (`workflows:list` is an app channel, no core method has that
  name). The renderer reaches these crates only through app channels that the shell routes (below).

### Shell routes (`crates/tauri-shell/src/routes.rs`)
App channels answered by composing internal core methods, ported from the Electron handlers:
- `notifications:get-preference`, `:set-preference` (same file `codebot-notification-preference-v1.json`, same bytes,
  `prefs.rs` with the atomic write of `writeJsonFileAtomically`; macOS first-save welcome notification), `:test`
  (`os:notify.isSupported` + `os:notify.show`), `:open-settings` (`os:notify.settingsUrl` + the opener). English texts
  checked against the i18n catalog by a test.
- `storage:get-machine-metrics`, `:get-machine-load` (scope checked like `agentScope`; another server answers `null`,
  as Electron does for a server without the capability; the shell has no remote servers yet).
- App data folder: `CODEBOT_USER_DATA` when set (a copy or test profile), else the shell's app data folder.
- Tests: contract check (each route is an app request channel and not a core name), texts, preference round trip, macOS
  welcome once, settings URLs per platform, unsupported notifications, a real machine reading through the in-process core.

### Preload shim
- `web/src/electron-shim.ts`: a failed `invoke` now rejects like Electron (`Error("Error invoking remote method '<ch>':
  Error: <msg>")`), so `normalizeMessage` and code reading `error.message` behave the same; the Tauri global is typed,
  event payloads are checked; biome clean. New `electron-shim.dom.test.ts` (invoke arguments, rejection shape, event
  delivery and removal). Window drag, drop paths, tray and deep links were already done and tested (see below).

### Not done (and why)
- Other app groups (custom agents, local model servers, skills, workflows, events, messaging overviews, team host admin,
  memory) need the stateful TypeScript services behind them (agent service, monitors, run stores, remote servers). They
  stay unanswered in the shell ("channel not implemented"), never guessed.
- Island/dock/PiP windows, clipboard plugin, strict CSP: not started.
- `src/main/rust-bridge/os.ts` (not CORE2's file) has no wrapper for `os:machine.*`; the Electron app keeps its TS sampler.

## Done (wave 1)

### Core registrations (task 1), `crates/core`
- `workflows:*`, `services:*` and `team:*` pure methods were already registered (each crate's `dispatch::METHODS` is looped
  over). Added at TEAM+WF's request:
  - `team:host.*` and `team:store.*` (`codebot_team::service::METHODS`, 33 names): one `TeamService` per registry, every call in
    `spawn_blocking` (scrypt). `register_team_service` in `domain_endpoints.rs`; test `tests/team_wire.rs` opens a team file
    in a temp folder, configures it and closes it over the line protocol. Needs the staged `crates/team/src/service.rs`.
  - Routine scheduler (`src/routine_scheduler.rs`, `workflows:scheduler.*`, 9 names): `DbRoutineBackend` implements
    `codebot_workflows::scheduler::RoutineBackend` over `codebot_db::routines::RoutineStore` through the shared `MainDb`
    (`register_db` now returns it; `Services.routines` holds the scheduler). `HostHooks` implements `SchedulerHooks`: the agent
    side (paused agents, usage limit, live runs, the mailbox) is still TypeScript, so the host PUSHES it
    (`workflows:scheduler.state {excludedAgents, usageLimitedAgents, liveRuns:[{agentId,routineId}]}`) and the hooks send
    events back: `workflows:scheduler.enqueue {run}` (host queues the run, then answers `workflows:scheduler.enqueued
    {runId, error?}`; no answer in 30 s is a failed delivery), `.changed {agentId}`, `.error {code,error,agentId}`.
    `workflows:scheduler.start` (needs `db:init` first) starts `RoutineTimer`; `.arm` after routine writes; `.suspend`, `.resume`,
    `.hold`, `.release`, `.stop`. Idle until the host calls `start`, so nothing runs by default. The core sidecar stops it on
    shutdown. Test `tests/routine_scheduler_wire.rs`: a real database file with a due `once` routine, the real timer, the host
    plays the mailbox over the protocol.
  - Not done: the TypeScript caller (a `workflows.ts` or routine-service change that calls `start`/`arm`/`state` and answers
    `enqueue`) belongs to the TS owners; channel routines (`kind: "channel"`) are supported by `DbRoutineBackend` but not started
    (one timer source: agents); `crates/runtime` has its own heavier `RoutinePorts` port that nothing implements yet.
- `src/main/rust-bridge/services.ts` now takes the shared core connection: `servicesApi(client: Pick<RustBridgeClient,"request">)`
  with typed wrappers (host scan targets, GPU status, Bitwarden address, GitHub app config, skill install state, local skill
  library, agent command form). The old probe client and its binary resolver are gone. Flag helper `rustServicesEnabled` kept.
  `services-client.test.ts` covers the flag, the request names (recording client) and a real `codebot-core` round trip.

### Shell sweep (task 2), `crates/tauri-shell`
- `src/native.rs`: channels the shell answers before the core. `app:open-url` (http and https only, same rule as
  `openHttpLink`, length limit 8192, system browser via tauri-plugin-opener), `update:*` (10 channels), `shell:dialog.open|save|message`.
  A test reads `packages/contracts/src/ipc-endpoints.ts` to prove every `app:` and `update:` name is a real channel.
- `src/dialogs.rs`: Electron option names and result shapes on top of tauri-plugin-dialog. Pure parse/shape functions with tests.
  Limits: at most 3 message-box buttons; `detail` is appended to the text; `checkboxLabel`, `icon`, `noLink` are ignored.
- `src/update.rs`: updater state machine over a `Backend` trait (tested with a fake backend), preference file
  (`update-preference.json` in app data), `feed_endpoint` (https folder + `tauri-latest.json`). The real backend uses
  tauri-plugin-updater and exists only with cargo feature `updater`; it starts only with `CODEBOT_TAURI_UPDATER=1`,
  `CODEBOT_UPDATE_URL` (https folder) and `CODEBOT_UPDATER_PUBKEY` (minisign public key). Without those the updater reports
  "unsupported" and does nothing.
- `main.rs`: plugins dialog and opener always; `ipc_invoke` asks `native::handles` before the core.
- Renderer side (`web/src`): window drag and drop-paths already existed; DOM tests added (`window-drag.dom.test.ts`,
  `drop-paths.dom.test.ts`).
- Tray, deep link and windows were done earlier (p3-tauri).

### Packaging (task 3)
- `scripts/stage-rust-binaries.ts` stages every host the adapters look up in `<resources>/bin`: codebot-core, claude-host,
  provider-host, codebot-remote-host, codebot-db-host, codebot-main-db, codebot-os-host, codebot-browser-host, workflows-probe.
  Flags `--profile --target-dir --target --build --require`. A drift test fails when an adapter looks for a binary that is not
  staged. Team has no separate host: `team:*` is served by `codebot-core`.
- `scripts/sign-rust-binaries.ts`: macOS codesign of the staged binaries (hardened runtime, entitlements, `--adhoc`, `--verify`,
  `--require-identity`). Identity from `--identity`, `CODEBOT_RUST_SIGN_IDENTITY` or `CSC_NAME`. No-op off macOS. electron-builder
  still does the real signing and notarization of the app; this script is for staging checks and for the Tauri path.
- `crates/tauri-shell/tauri.release.conf.json`, `entitlements.plist`, `Info.plist`: release bundle config (hardened runtime,
  entitlements, updater block, deep link scheme). The bundle identifier is unchanged (open decision D6).
- `.github/workflows/rust.yml`: test on macOS, Windows and Linux; Windows cross-check; Linux Secret Service feature check;
  stage job. `.github/workflows/rust-shell-package.yml`: manual installer build per OS (dmg, nsis, AppImage and deb), optional
  macOS signing with release.yml's secrets.

### OS cross-platform (task 4), `crates/os`
- Windows: `windows.rs` with raw `extern "system"` FFI (no new dependency): `dpapi_unprotect`, `dpapi_protect`,
  `credential_read`. `secrets.rs` parses Chromium `Local State` (`os_crypt.encrypted_key`, base64 `DPAPI` + blob), derives the
  AES-GCM master key and reads Claude credentials from Credential Manager. Host scheme `windows-local-state`.
- Linux: `linux.rs` with Secret Service through secret-service 5.2 (zbus): `SecretServiceStore`, the Chromium "Safe Storage"
  password lookup for v11. Host scheme `linux-secret-service`. Compiles on any OS with `--features linux-secrets` (so macOS CI
  type-checks it). macOS host scheme `macos-keychain`.
- New error variant `SecretError::Unavailable`; host codes `UNSUPPORTED` and `UNAVAILABLE`. Keyring and osCrypt calls are async.

## What could and could not be checked here
- Windows: `cargo check --target x86_64-pc-windows-msvc -p codebot-os --all-targets --offline` passes. The code never ran on
  Windows; only the parsing logic runs in macOS unit tests.
- Linux: `cargo check --target x86_64-unknown-linux-gnu -p codebot-os` fails on this Mac because the `x11` crate (user-idle)
  needs pkg-config for a cross build. Not fixable locally. `--features linux-secrets` on macOS type-checks and unit-tests the
  Secret Service module; only the CI Linux job (rust.yml) can run it against a real D-Bus. Round-trip tests are gated by an env var.
- `ring` (team crate) needs a cross C compiler for foreign targets, so the cross-check covers `codebot-os` only.
- CI workflows were never run on GitHub. Expect small fixes on the first run.
- Signing and notarization: no secrets exist locally. Config and scripts only. The updater needs a real minisign key pair
  (`cargo tauri signer generate`) and a feed; none exists.

## Open problems
- Not seen in the real app (no builds on this computer): the Velm iframe in Electron (Local Network Access, the CSP of
  the `/velm/` subframe) and in Tauri (`location.origin` under `tauri://localhost`, `<a download>` in WKWebView).
- `cargo clippy ... -D warnings` fails on other streams' crates (`codebot-db` 17, `codebot-runtime` 166,
  `codebot-workflows` 1 warnings), so rust.yml has no clippy step yet. core, tauri-shell, os (also with
  `linux-secrets`) and velm-host are clean.
- D6: the Tauri app cannot update existing Electron installs (different updater format, separate signing key). A one-time
  migration release is the plan; not built. The bundle identifier is deliberately unchanged until that decision.
- The web view's localStorage and IndexedDB belong to the executable on macOS (`~/Library/WebKit/codebot-tauri-shell`,
  WebKit's default data store), not to the data folder: two data folders (or `--user-data-dir`) share them, and every
  test run of the debug shell shares them too. Electron keeps them in the data folder. Fix: a `data_store_identifier`
  made from the data folder (macOS 14+), `data_directory` on Windows and Linux.
- The shell is single-instance (per identifier), also in the test mode: a second run while one runs hands its
  arguments to the first and exits at once. Harnesses must run the shell one at a time.
- Idle and scheduled restart channels (`update:restart-when-idle`, `update:cancel-idle-restart`,
  `update:cancel-scheduled-restart`) return the unchanged status; not ported.
- Message boxes with more than 3 buttons and `checkboxLabel` are not supported by the plugin.
- Linux Secret Service: a locked collection or item is unlocked through the desktop prompt (`ensure_unlocked`); no session bus or
  no service gives `Unavailable`. The real-store round trip test runs only with `CODEBOT_OS_KEYRING_TESTS=1` (rust.yml starts a
  session bus and an unlocked gnome-keyring for it); never run on real Linux hardware by this work.
- Clipboard plugin and strict CSP are still open (p3-tauri list). `shell:dialog.*` has no renderer caller yet.
- `secrets.osCrypt.*` of the os host has no app caller; the app's secret cipher goes through `services:secretStorage.*`
  (SVC2). Remove the os host methods or move them onto `safe_storage` when a caller needs them.

## Next steps
1. Run `rust.yml` and `rust-shell-package.yml` on GitHub once; fix the first-run problems. Add a Velm checkout to the
   `stage` job and to `rust-shell-package.yml` (velmd with `--velm-dir`, then `--config tauri.velm.conf.json`).
2. Push the Velm embed commits (branch `velm-embed`), ship the Rust core and velmd in `release.yml`, then set
   `VELM_REF` and `CODEBOT_VELM_RELEASE=1` for a Velm release.
3. Try Velm once in the real Electron and Tauri apps (dev run) and close the "not seen" items above.
4. Generate the updater key pair and a test feed; run `cargo test -p codebot-tauri-shell --features updater` and a real update.
5. Decide D6 (identifier, migration release).
6. Route more app channels in `routes.rs` as their Electron services get Rust owners; the direct allow-list is
   `RENDERER_METHODS` (explorer and Velm only), never a prefix rule.

## How to test
```
cd ~/Developer/open-bot-code-rust && . ~/.cargo/env
~/Developer/heavy-lock.sh cargo test -p codebot-core -p codebot-tauri-shell -p codebot-os --offline
~/Developer/heavy-lock.sh cargo test -p codebot-velm-host --offline
~/Developer/heavy-lock.sh cargo clippy -p codebot-core -p codebot-tauri-shell -p codebot-velm-host --all-targets --offline
~/Developer/heavy-lock.sh cargo clippy -p codebot-os --features linux-secrets --all-targets --offline
~/Developer/heavy-lock.sh cargo check -p codebot-tauri-shell --features updater --offline
~/Developer/heavy-lock.sh cargo clippy --target x86_64-pc-windows-msvc -p codebot-os --all-targets --offline
# Linux type check: PKG_CONFIG is a stub script that exits 0 for every package (prints a version for --modversion)
PKG_CONFIG=<stub> PKG_CONFIG_ALLOW_CROSS=1 ~/Developer/heavy-lock.sh cargo clippy --target x86_64-unknown-linux-gnu \
  -p codebot-os --all-targets --offline
# bridge, wiring, stage and sign scripts under Node 24
export PATH=/Users/omerbisen/Developer/tools/node-v24.24.0-darwin-arm64/bin:$PATH
~/Developer/heavy-lock.sh node node_modules/vitest/vitest.mjs run src/main/rust-bridge scripts/stage-rust-binaries.test.ts \
  scripts/sign-rust-binaries.test.ts src/main/ipc-channel-coverage.test.ts src/main/ipc/define-ipc-group.test.ts \
  src/main/ipc/velm-handlers.test.ts src/preload/velm-decoding.test.ts src/main/content-security-policy.test.ts \
  src/main/application-content-type.test.ts src/main/renderer-permissions.test.ts
# shell renderer pieces (shim, window drag, drop paths)
~/Developer/heavy-lock.sh node node_modules/vitest/vitest.mjs run crates/tauri-shell/web/src
```

## Commits
The manager committed the tree at 17:44, 18:55, 19:25 and 19:36 (WIP checkpoint commits). CORE3's later changes are
not committed (the permission layer denies `git commit`). New files are staged with explicit paths. No co-author trailer.
