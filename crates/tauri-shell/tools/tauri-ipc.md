# Tauri IPC coverage (owner: CORE3)

Goal (manager, 2026-12-09): the Tauri app runs the whole agent service with no Node. The unmodified renderer works
against Tauri through one shim that implements the preload API (`window.codebot`) on Tauri `invoke` and `listen`, with
the same types. This file lists every channel of the renderer and tells which part of Tauri answers it.

The part between the two `generated` marks comes from a script. Do not edit it by hand. To make it current, run this
command from the repository root:

```sh
bun crates/tauri-shell/tools/ipc-coverage.ts --write    # --check: exit 1 when the file is not current
```

The script reads `packages/contracts/src/ipc-endpoints.ts` (all channels), the Electron handler files
(`Pick<IpcGroupHandlers, ...>` in `src/main`), the event senders (`IPC_ENDPOINTS.<group>.<event>` in `src/main` and
`src/backend`) and the Rust lists of the shell and the core (`ipc_invoke` in `crates/tauri-shell/src/main.rs`,
`native.rs`, `routes.rs`, `overlays/mod.rs`, `RENDERER_METHODS` and `RENDERER_EVENTS` in
`crates/core/src/domain_endpoints.rs`, and `GROUP.requests` and `GROUP.events` of the group modules in
`crates/core/src/channels/`). The owner of each group is in the column "Owner" (the manager's split of 2026-12-10).

## How to add a channel

Each contract group that the core answers has one module: `crates/core/src/channels/<group>.rs` (the group name in
snake case: `agentMemories` is `agent_memories.rs`). Only the owner of the group edits it. To add a channel, you do not
edit `channels/mod.rs`, `domain_endpoints.rs`, `lib.rs`, the shell or this file by hand.

1. Read the Electron handler (column "Electron handler"). Keep its input checks, texts, errors (with the reference:
   `Error[ref:<reference>]`) and events. Put the logic in your crate or in your module, with tests from recorded
   TypeScript cases.
2. In your group module, register the handler in `register` and add the channel to `GROUP.requests`. Write the names
   as literal strings: the tests and the coverage tool read them.

   ```rust
   pub const GROUP: Group = Group {
       name: "projects",
       requests: &["projects:list"],
       remote: &[],
       events: &["projects:event"],
       register,
   };

   fn register(registry: &mut Registry, context: &Context) {
       let context = context.clone();
       registry.register("projects:list", move |call| {
           let context = context.clone();
           async move { list(&context, &call.params).await.map_err(RpcError::from) }
       });
   }
   ```

   `call.params` is the first argument of the renderer's call, as the preload sends it (a scoped channel:
   `{ serverId, payload }`). An `Err(RpcError)` with `data.reference` becomes `Error[ref:<reference>]: <text>` in the
   renderer; `codebot_app_services::ServiceError` converts to `RpcError` with its reference.
3. Events: add the name to `GROUP.events`. Send it with `call.events.emit(name, value).await` in a handler, or with
   `context.emit(name, value)` outside of a call (the main and chat windows: Electron's `sendToRenderer`). An event
   that Electron sends to the main window only (`mainWindow.webContents.send`, for example `remote-desktop:event`)
   goes with `context.emit_to_main_window(name, value)`. An event can be one of another group (`agent:event`).
4. Work at the stop of the app: `context.on_shutdown(order, "name", || async { ... })`, with the group's number of
   `TEARDOWN_ORDER` in `src/main/application-services.ts`.
5. Other servers: the shell sends a scoped call to the core only for the local server, unless the channel is also in
   `GROUP.remote`. Then your handler routes another server itself, through `context.services.servers()`.
6. Run `~/Developer/heavy-lock.sh cargo test -p codebot-core --offline -- channels` (your names are channels of your
   group, none is an internal method or in two groups, and `register` answers every request), and your own tests.
7. Run `bun crates/tauri-shell/tools/ipc-coverage.ts --write`. Your rows become TAURI.
8. A new crate for the core: add one line for it to `[dependencies]` in `crates/core/Cargo.toml`.

What `register` gets (`channels::Context`, cheap to clone): `user_data` (the data folder), `app_version`, `services`
(the shared services, see below), `db` (`codebot.db`, every area; `MainDb::call("db:...", ...)` in process),
`preferences` (the app's preference files), `core` (workspace, routine scheduler, messaging, WhatsApp, egress links,
Velm), `emit`, `emit_to_main_window`, `on_shutdown`, `cipher` and `shared`.

- `db` is the one `MainDb` of the process. The core opens it at the start (`agent_groups`, with the app's version);
  call `context.db.call("db:init", &json!({}))` before your work, as `agent_groups::with_db` does: it does nothing
  when the database is open and reports the failure of an open that failed.
- `shared`: one instance of your service for all your groups. `context.shared(|context| Connectors::new(...))` gives
  the same `Arc<Connectors>` to every group that asks for the type `Connectors`, so a crate that answers five groups
  makes one service. Do not add a field to `Background` for it.

The app's secret cipher: `context.cipher(channels::SECRET_STORAGE_UNAVAILABLE)` (or
`MAC_SECURE_STORAGE_UNAVAILABLE` for the account) is Electron's `safeStorageCipher(...)`: the system key store entry
"OpenBot Code Safe Storage" and `<data>/secret-storage.key`, one key store for the whole process. Do not build your
own `StorageParams`.

Key stores (review W-11): no test, tool or recorder reaches the user's key store. The rules:

- Only an entry point of the app opens the system key store, with `codebot_core::channels::use_system_keys()`. The
  entry points are: the Tauri shell's `main` outside its test mode (first, right after the voice host hook); the
  `codebot-core` sidecar when the Electron app starts it with `--system-key-store` (`startRustBridge({ systemKeyStore:
  true })` in `src/main/index.ts` and `application-services.ts`); the OS host `codebot-os-host` with the same argument;
  and `codebot-migrate run --keys system`. The test `crates/core/tests/test_keys_by_default.rs` lists them and fails
  on a new one.
- `use_system_keys()` chooses `KeySource::System` for the app's secret cipher and turns on
  `codebot_os::system_key_store`. Every key store call of `codebot_os` checks that permission first: the Keychain
  (`SystemKeychain`, `KeyringStore`, the Electron and Claude items), Credential Manager, and the Secret Service,
  KWallet and kernel keyring. Without the permission the call fails with "This process may not use the system key
  store." before the store opens, as a denied prompt fails. The guard test is `crates/os/tests/system_key_store_guard.rs`.
- A core made without `ServicesConfig::with_system_key_store(true)` chooses the test keys itself (`Context::new`;
  `TEST_KEYS_PASSWORD`, or `CODEBOT_SAFE_STORAGE_TEST_PASSWORD` in the shell's test mode). A process that chooses no
  key source has no key at all: `KeySource::Test(None)`, the default of `codebot_services::secret_cipher` with no
  `cfg!(test)`. A test that needs working keys without a core calls `codebot_core::channels::use_test_keys(None)` or
  `set_key_source(KeySource::Test(Some(..)))`.
- Tests that must use a real store (`CODEBOT_OS_KEYRING_TESTS=1`, throwaway item names only) call
  `codebot_os::system_key_store::allow_system_key_store()` after that check.

`ServicesConfig` also gives `context.packaged` (`app.isPackaged`: the shell's `!tauri::is_dev()`) and
`context.resources` (packaged: the bundle's resources, Electron's `process.resourcesPath`; a development run:
`<repository>/.codebot-build`, as Electron's `resolve(".codebot-build/...")`; for example voice is
`resources.join("voice")`).

Groups without a module: `dynamicIsland`, `agentDock` and `browserDock` are in `crates/tauri-shell/src/overlays/`
(ISLAND-DOCK); the SHELL-FEAT rows are in `crates/tauri-shell/src/features/`; `explorer` and `velm` are done in
`RENDERER_METHODS`. The modules that came before the group modules and are listed in `RENDERER_METHODS` (`app_prefs`,
`agent_groups`, `prefs`) work as before; their owners can move them into the group modules.

## Cross-service dependencies

Many groups call services that other workers port. These services are in one crate, `crates/app-services`
(`codebot-app-services`): one trait each, a not-ready default, and one handle (`AppServices`) in
`channels::Context::services` (also `Background::services`, and `Core::app_services()` in the shell).

| Service | Trait | TypeScript | Owner | Default (not ready) |
| --- | --- | --- | --- | --- |
| agent service | `AgentService` (`agents.rs`) | `src/backend/agent-service.ts` | RT-WIRE3 + REV-THREADS | lists are empty; other calls fail with `error.app.notReady` |
| account | `CentralAuth` (`account.rs`) | `src/main/central-auth-manager.ts` | AUTH | signed out: `{ status: "signed_out" }`, `error.auth.signInFirst` (`http/401/unauthorized`) |
| host | `HostService` (`host.rs`) | `src/main/host-service.ts` | SRV2 | calls fail with `error.app.notReady` |
| remote servers | `RemoteServers` (`servers.rs`) | `src/main/remote-server-manager.ts` | SRV1 | no server: empty list, active `local`, `error.remote.serverNotFound` |
| skills | `SkillService` (`skills.rs`) | `src/main/skill-marketplace-service.ts` | CATALOG | calls fail with `error.app.notReady` |
| shell effects | `ShellEffects` (`shell.rs`) | Electron's `shell.openExternal`, `openLink`, `clipboard.writeText`, `dialog.showOpenDialog` / `showSaveDialog` (main window) | CORE3 | calls fail with `error.app.notReady` (no shell); the shell installs them at its start |

Rules:
- Never keep your own copy of one of these services. Read it at each call: `context.services.agents()`,
  `.account()`, `.host()`, `.servers()`. The owner installs the real service later than you register.
- The owner implements the trait on its service and installs it in its group's `register`
  (`context.services.install_agents(Arc::new(...))`). It overrides the methods it has ported; the other methods keep
  the default.
- Every method has a default body: the answer of a not-ready or signed-out Electron app. Its doc gives the TypeScript
  signature and the default.
- You need a method that is not in the trait: add it with the TypeScript signature in its doc and a not-ready default,
  then tell the owner in `integration-health.md`. Values are JSON in the shape of the TypeScript type; ids and flags
  are plain Rust values.
- Events: the owner publishes on the service's hub (`services.agent_events().publish("changed", &json!([state]))`);
  you subscribe at your `register` (`services.account_events().subscribe(...)`). The hub stays the same when the
  service is installed.

## How Tauri answers a channel today

1. The renderer calls `window.codebot.<group>.<name>(...)`. The preload (`src/preload/index.ts`) calls
   `ipcRenderer.invoke(channel, ...)`. In the shell page, Vite replaces the `electron` module with
   `crates/tauri-shell/web/src/electron-shim.ts`: `invoke` becomes the Tauri command `ipc_invoke`, and `on` listens to
   the Tauri event `codebot://ipc` of this window only. `velm:save-file` goes to the command `velm_save_file` (the bytes
   are a raw body).
2. `ipc_invoke` tries these parts in this order (`dispatch` in `main.rs`): the shell's own channels
   (`app:open-chat-window`, `app:get-chat-windows`, `app:get-info` from `app_info.rs`, `shell:take-pending-deep-links`),
   SHELL-FEAT's `features::handles`, the overlay windows (only when `CODEBOT_TAURI_OVERLAYS` is on), `native.rs`,
   `routes.rs`, and then the in-process core for the renderer allow-list (`RENDERER_METHODS` and the requests of the
   group modules, `codebot_core::channels`). The shell refuses all
   other channels with the error "channel not implemented in the Rust shell: <channel>". It never guesses an answer.
   In the test mode (`CODEBOT_SHELL_TEST=1`) each call writes one line to stderr (`ipc_log.rs`):
   `[ipc-result] {"window","channel","outcome":"answered|not_implemented|failed","ms"}` (a failure also has
   `message`; arguments and answers are never written). QA-E2E reads these lines for each run.
3. Events: the core sends only the `RENDERER_EVENTS` and the events of the group modules, and the shell sends its own
   events. Both go to the app windows as the Tauri event `codebot://ipc` with `{ channel, value }`. The preference events
   of `shell::ALL_WINDOW_EVENTS` (language, logo color, appearance, interface size, approval automation, agent memory
   limit) go to every window, the overlay windows too, as `BrowserWindow.getAllWindows()` in Electron.

## Status values

| Status | Meaning |
| --- | --- |
| TAURI | The Tauri shell answers the channel today (shell code or a core renderer method). The script reads this from the Rust source, thus this status is exact. |
| TAURI-FLAG | The shell answers the channel only when `CODEBOT_TAURI_OVERLAYS` is on. |
| PORT | Tauri does not answer the channel. Electron main answers it in TypeScript. The column "Rust today" of the group table tells how much of the group's logic Rust has already (`all`, `most`, `parts`, `none`). This column is an estimate for each group, from the adapters in `src/main/rust-bridge/` and the status files of the streams. |
| SHELL-FEAT | Out of scope for this work (another agent): menus, tray, notifications, deep links, updater, single instance, shortcuts, dialogs, window state and login item. |

Coverage is TAURI divided by all channels that are not SHELL-FEAT. The target is 100%.

## Limits of the TAURI rows

- Scoped channels (`scope` in the contract) carry a `serverId`. In Electron, a call for another server goes through
  `remote-server-manager.ts`. In Tauri the core has that client too (`channels/servers.rs`, SRV1:
  `services.servers()`), and a group routes another server itself: it lists the channel in `GROUP.remote` and sends
  the call with the capability checks and texts of the TypeScript `remote*` helpers. The shell then passes every
  server to the group (`codebot_core::channels::routes_remote`).
- A scoped core channel that is in no `GROUP.remote` answers the local server only: `ipc_invoke` checks its server
  like `parseAgentRequest` does and refuses every other server (`crates/tauri-shell/src/contract.rs`
  `require_local_server`; for `explorer:*` with the Electron text "This CodeBot version cannot show the files of
  a server."). The generated table marks these rows "(local server only)" and counts them per group in the column
  "Local only". Where Electron has no remote branch either (a plain refusal), that is parity. Where Electron sends the
  call to the other server, the row is marked "(local server only; RP-013)": a parity gap of the group's owner
  (`review-port.md` RP-013; the channel lists are in `crates/core/tests/qa_review_remote_routing.rs`). The owner
  adds the remote branch and the channel to `GROUP.remote`; the next `--write` drops the mark.
- Errors: a core error with `data.reference` reaches the renderer as Electron's `withReference` sends it
  (`Error invoking remote method '<channel>': Error[ref:<reference>]: <message>`; `contract::rejection` and
  `remoteMethodError` in the shim). A Rust handler that must keep an Electron reference sets `data.reference`.
- `velm:*` answers only for the main window (the Velm tab).
- `storage:get-machine-metrics` and `storage:get-machine-load` are in `routes.rs`; the other `storage:*` channels are
  PORT.

## Plan

| Milestone | Work | State |
| --- | --- | --- |
| M1 | This inventory and the script. | done 2026-12-09 |
| M2 | Run the Rust services in the Tauri shell and `codebot-core` with the start order, life cycle and stop order of Electron main (`application-services.ts`). | in progress: quit steps, system quit, app lock, web data, app preferences (see "M2 state") |
| M3 | A shell page mode that runs the real renderer `App` on the real preload over `electron-shim.ts` (same types). | done 2026-12-10: `SPIKE_MODE=app` (see below) |
| M4 | Move every PORT row to TAURI, group by group: a core renderer method with the same channel name, payload and result as the Electron handler, a test in Rust, the same channel through `CODEBOT_RUST_GROUPS` in Electron, and the QA-E2E scenarios on Tauri. | open |

## The real renderer in Tauri (`SPIKE_MODE=app`)

`SPIKE_MODE=app` (page `index.html?mode=app`; chat windows get the same mode) runs `src/preload/index.ts` over the shim
and then the unmodified renderer entry `src/renderer/src/index.tsx`. There is no mock: every call goes to
`ipc_invoke`.

Run of 2026-12-10 00:05 (debug shell and page bundle built 00:04; test mode with rendering, empty
`CODEBOT_USER_DATA`, `SPIKE_TRACE=1`): the page paints at 1.4 s; `window.codebot` has 128 members. The app frame
renders (rail, agent list, search, backdrop). The agent list shows "Connecting…" and the server notice shows "needs
your attention" with Retry, because the local server does not load. The page called 47 channels at start (`[ipc]`
trace). Electron calls 64 at start (QA-E2E run `prov-4`); the rest follow after the local server loads. A SIGTERM
ended the shell.

The local server loads when these answer: `servers:list` (the local server entry: `withLocalHostSummary` with
`host:get-status`), `auth:get-state`, and the local agent scope (`agent:get-runtime-snapshot`, then `agent:list`,
`agent:get-status`, ...). The QA-E2E order of work is: boot, agent create and list, one turn, restart, explorer,
tools, other providers, the rest (`e2e.md`).

Run of 2026-12-10 00:57 (debug shell built 00:56, test mode with rendering, empty `CODEBOT_USER_DATA`,
`CODEBOT_SHELL_TEST_DROP_WEB_DATA=1`): 47 channels called, 23 answered, 24 not implemented, 0 failed (`[ipc-result]`
lines). Answered now: `app:get-info` and the 15 `app:*` preference channels of the core (see "M2 state"), besides the
earlier ones. Not implemented, with what each one needs:

| Channels | Electron source | What the port needs |
| --- | --- | --- |
| `servers:list` | `team-handlers.ts` (`withLocalHostSummary(remoteServers.list(), host.getStatus())`) | `RemoteServerManager` (store `remote-server-store.ts`, connection states, mute and notification levels) and `HostService.getStatus` |
| `host:get-status` | `HostService.getStatus` | the host configuration and the remote screen capabilities |
| `auth:get-state`, `auth:get-service-settings`, `auth:list-owner-transfers` | `CentralAuthManager` | the account store and its secrets |
| `agent:get-runtime-snapshot` (then `agent:get-status`, `agent:list-models`, `agent:list`) | `AgentService` | S6: the Rust runtime service (`agent-runtime-plan.md` step 9) and the agent store (p4-db) |
| `projects:list`, `projects:get`, `projects:list-activity` | `project-handlers.ts` | the `ProjectStore` glue over `db:projects.*` |
| `custom-agents:list`, `custom-providers:list` | `custom-agent-handlers.ts`, `custom-provider-handlers.ts` | real-path methods in `codebot-services` |
| `provider-runtimes:get-status` | `provider-runtime-manager.ts` | providers |
| `password-managers:list`, `github-connector:status`, `onepassword-connector:status`, `bitwarden-connector:status` | connector services | `codebot-services`, `codebot-catalog` |
| `app:get-appearance-preference`, `app:get-approval-automation` | `appearance-service.ts`, `approval-automation-store.ts` | the theme palette files; the agent ids of the agent store |
| `remote-desktop:list` | `RemoteDesktopManager` | remote (`CODEBOT_RUST_REMOTE` stays off) |
| `browser:set-visible`, `browser:picture-in-picture-close` | `browser-handlers.ts` | the browser view in the shell |
| `dynamic-island:get-preference`, `dynamic-island:get-built-in-display-geometry`, `agent-dock:publish-presentation` | island and dock handlers | answered by `overlays/` only when `CODEBOT_TAURI_OVERLAYS` is on; Electron answers them always |

The renderer shows the local server only after `servers:list` answers (`WorkspaceShell.tsx`: `blocked:
serversLoadFailed()`) and the local scope has read `agent:get-status`, `agent:list-models` and `agent:list`
(`server-scope.tsx` `readWorkspace`). So the boot needs S6 (the agent service) and the providers' status in Rust.

## M2 state (2026-12-10)

Done in the shell and the core, each with tests and a real run of the debug shell (test mode):
- Quit steps (`quit.rs`): every quit request runs SHELL-FEAT's `lifecycle::on_exit_requested`, then the Velm stop
  (`velm::ExitGate`, `Core::stop_velm(flush)`), then (test mode only) the drop of the web data. While the steps run,
  every new exit request answers Later. On macOS the system quit (Dock, log out, shut down, the Apple Event `quit`)
  runs the same steps through `applicationShouldTerminate:` (REV-VOBC (6) in `integration-health.md`).
- App lock (REV-MIG): `migration/app.lock` is held from the start until the process ends; a second app is refused.
- Web data (test mode only, `web_data.rs`): each data folder gets its own WebKit data store (macOS 14+ and WebView2:
  `profile_identifier`, a UUID v5 of the folder path; Linux: `data_directory` `tauri-web-data` in the data folder;
  older macOS: `incognito`). Electron keeps its web data in the data folder too, so two runs on two folders never
  share `localStorage`. With `CODEBOT_SHELL_TEST_DROP_WEB_DATA=1` the quit removes the store after the windows are
  closed. Checked: launches on one folder see the data of the earlier ones; QA-E2E runs remove the store, quit in 106
  to 114 ms, exit code 0. Outside the test mode the shell keeps WebKit's default store (open point for D6).
- App preferences (`crates/core/src/app_prefs.rs`, registered when the core has the data folder,
  `ServicesConfig::with_user_data`): the 15 channels `app:get|set-busy-message-mode`, `app:get-agent-defaults`,
  `app:get-agent-memory-limit`, `app:get|set-remote-session-reuse`, `app:get|set-language-preference`,
  `app:get|set-logo-color-preference`, `app:get|set-interface-size-preference`,
  `app:get|set-external-link-preference`, `app:get-setup-state`, `app:report-renderer-timing`. Same files, `version`
  fields, defaults, damaged-file rules, error texts and events (`app:language-preference`,
  `app:logo-color-preference`, `app:interface-size-preference`) as Electron. A new interface size zooms the main and
  chat windows, and a new window opens at the saved size (`shell::apply_interface_size`). Checked in a real run: the
  saved language is read, a wrong language is refused with Electron's text, the size 125 zooms the page (1200 to 960
  CSS pixels) and the files have `{"version":1,...}`.
- `app:get-info` (`app_info.rs`): name, version (from `package.json`: `tauri.conf.json` `version` is
  `../../package.json`), Node's platform name, variant, software rendering (Linux), the hour cycle of macOS
  (`AppleICUForce24HourTime`, `AppleICUForce12HourTime`), `dynamicIslandUnavailable` and `aboveAppsSupport` (Linux,
  `overlays::above_apps_support`, Electron's `aboveAppsScreenSupport`: `no-compositor`, `restart`, `unsupported`).

M2: in the Tauri app mode the core opens the main database at its start, with the app's version, before any group
can read it (`Services::register_with`, as Electron's `startRustMainDb({ userData, appVersion })`; test
`crates/core/tests/app_db_open.rs`). The agent service is the agent host (`channels/agent.rs`, RT-WIRE3; it starts at
the first renderer call of an agent channel). Not done yet: the services that the TypeScript app starts behind its
flags (messaging loop, WhatsApp, routine scheduler, team host) start only when their owners' groups start them.

<!-- generated by crates/tauri-shell/tools/ipc-coverage.ts: start -->
Totals: 1131 channels of `IPC_ENDPOINTS` (1052 requests, 79 events; 576 are scoped to a server), in 79 groups, and 5 channels outside it.

| Status | Channels |
| --- | --- |
| TAURI | 1128 |
| TAURI-FLAG | 0 |
| PORT | 1 |
| SHELL-FEAT | 2 |

Coverage: 1128 of 1129 channels in scope (99.9%) are TAURI. With TAURI-FLAG: 1128 (99.9%).

Local server only: 8 of the TAURI rows are scoped requests of the core that no group routes to another server (no `GROUP.remote`), so the shell refuses every other server. 0 of them are RP-013 rows: Electron sends them to the other server (column "Local only", and "(local server only; RP-013)" in the list below).

### By group

| Group | Owner | Requests | Events | Scoped | Electron handler | Rust owner (target) | Rust today | TAURI | TAURI-FLAG | PORT | SHELL-FEAT | Local only (RP-013) | Note |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `app` | CORE3-B | 34 | 12 | 0 | `main/ipc/app-handlers.ts` | core (preference files, setup state) + shell (windows, links, fonts) | parts | 46 | 0 | 0 | 0 |  | done: `app:open-url`, chat windows; `channels/app.rs` (CORE3-B): approval automation, sent stats, setup, network route, fonts, external pages, HTML copies (`setup-state` is sent by the owner of `defaultProvider.set` through `emit_setup_state`) |
| `maintenance` | CORE3-B | 2 | 0 | 0 | `main/ipc/app-handlers.ts` | core (export) + shell (save dialog) | parts | 2 | 0 | 0 | 0 |  | `channels/maintenance.rs` (CORE3-B): backup zip of the manifest and attachments (secret-safe), counts-only diagnostics; Electron zips no raw data folder or logs |
| `providers` | CLIENT | 28 | 0 | 0 | `main/ipc/provider-handlers.ts` | providers, claude, services (`secretStorage`) | parts | 28 | 0 | 0 | 0 |  | Codex and ACP clients, the claude host and the secret cipher are Rust; switches, sign-in windows, Kimi region and the OpenCode server are TS |
| `providerRuntimes` | PROV-ADMIN | 6 | 1 | 0 | `main/ipc/provider-handlers.ts` | provider-admin (`crates/provider-admin`) | all | 7 | 0 | 0 | 0 |  |  |
| `voice` | VOICE | 29 | 5 | 1 | `main/ipc/voice-handlers.ts` | new crate or core | none | 34 | 0 | 0 | 0 |  | speech models, transcription, live voice |
| `dynamicIsland` | ISLAND-DOCK | 11 | 4 | 0 | `main/ipc/dynamic-island-handlers.ts` | shell `overlays/` + runtime | parts | 15 | 0 | 0 | 0 |  | agent actions through the core's `agent:*` methods (`overlays/agents.rs`) |
| `browserDock` | ISLAND-DOCK | 4 | 3 | 0 | `main/ipc/browser-dock-handlers.ts` | shell `overlays/` + browser | all | 7 | 0 | 0 | 0 |  | inline dock in the page; no overlay view (the Rust browser is a pane) |
| `agentDock` | ISLAND-DOCK | 9 | 5 | 0 | `main/ipc/agent-dock-handlers.ts` | shell `overlays/` + runtime | parts | 14 | 0 | 0 | 0 |  | agent actions through the core's `agent:*` methods (`overlays/agents.rs`) |
| `hiddenReload` | WS | 1 | 1 | 0 | `main/ipc/hidden-reload-handlers.ts` | shell (`ws_groups/`) | parts | 2 | 0 | 0 | 0 |  | `memoryMb` in the preload uses Electron's `process.getProcessMemoryInfo` (Tauri: `shell:process-memory`) |
| `computerUse` | WS | 6 | 1 | 0 | `main/ipc/computer-use-handlers.ts` | remote + os | parts | 7 | 0 | 0 | 0 |  | cua supervision is Rust (`CODEBOT_RUST_REMOTE`, off by decision); the permission panes are OS links |
| `macAutomation` | WS | 1 | 0 | 0 | `main/ipc/mac-automation-handlers.ts` | os | all | 1 | 0 | 0 | 0 |  | Apple Events permission request |
| `backgroundProcesses` | RT-WIRE3 | 2 | 0 | 2 | `main/ipc/background-process-handlers.ts` | runtime | none | 2 | 0 | 0 | 0 |  | `background-processes.ts` |
| `leftover` | CATALOG | 5 | 0 | 5 | `main/ipc/leftover-handlers.ts` | core | none | 5 | 0 | 0 | 0 |  | `leftover-limits/leftover-service.ts` |
| `slashCommands` | CLIENT | 3 | 1 | 3 | `main/ipc/slash-command-handlers.ts` | claude + providers | parts | 4 | 0 | 0 | 0 |  | the claude host lists Claude's commands and sessions |
| `skills` | CATALOG | 16 | 0 | 0 | `main/ipc/skill-handlers.ts` | services (`skills.*`) + catalog (`skills.*`) | most | 16 | 0 | 0 | 0 |  | the marketplace calls (`skill-marketplace-service.ts`) are TS |
| `customProviders` | PROV-ADMIN | 4 | 0 | 0 | `main/ipc/custom-provider-handlers.ts` | provider-admin (`crates/provider-admin`) | all | 4 | 0 | 0 | 0 |  |  |
| `providerDetection` | CLIENT | 5 | 0 | 5 | `main/ipc/provider-detection-handlers.ts` | services (`models.*`) | parts | 5 | 0 | 0 | 0 |  | scan and model lists are Rust; the settings store is TS |
| `localModelServers` | CLIENT | 6 | 1 | 0 | `main/ipc/local-model-servers-handlers.ts` | services (`models.*`) | parts | 7 | 0 | 0 | 0 |  | `measureServer` is Rust; `local-model-servers/monitor.ts` is TS |
| `acpRegistry` | CLIENT | 6 | 0 | 6 | `main/ipc/acp-registry-handlers.ts` | providers | none | 6 | 0 | 0 | 0 |  | `acp-registry.ts` (search, install) |
| `customAgents` | CATALOG | 5 | 0 | 3 | `main/ipc/custom-agent-handlers.ts` | services (`agents.*`, secret stores) | most | 5 | 0 | 0 | 0 |  |  |
| `providerAdmin` | PROV-ADMIN | 46 | 0 | 46 | `main/ipc/provider-admin-handlers.ts` | provider-admin (`crates/provider-admin`) | all | 46 | 0 | 0 | 0 |  |  |
| `messaging` | MSG3 | 65 | 0 | 25 | `main/ipc/messaging-handlers.ts` | messaging, whatsapp | most | 65 | 0 | 0 | 0 |  | the TS `MessagingService` composes the Rust parts; relayed installs are TS |
| `hostAdmin` | HOSTADMIN | 58 | 0 | 58 | `main/ipc/host-admin-handlers.ts` | team (`host.*`) + core (preference files) | parts | 58 | 0 | 0 | 0 |  | host preference stores, picker and machine alert monitor are Rust (`crates/host-admin`) |
| `cloudSync` | AUTH-B | 4 | 1 | 0 | `main/ipc/cloud-sync-handlers.ts` | cloud-sync (`crates/cloud-sync`) | all | 5 | 0 | 0 | 0 |  | `channels/cloud_sync.rs` |
| `livePages` | AUTH-B | 9 | 1 | 0 | `main/ipc/live-pages-handlers.ts` | cloud-sync (`crates/cloud-sync/src/live`) + shell (page views, `src/live_pages/`) | most | 10 | 0 | 0 | 0 |  | service, sessions, host rules and previews are Rust (`channels/live_pages.rs`); the shell's native views are not written, so pages open as `failed` and app previews are `unavailable` |
| `livePageShares` | AUTH-B | 5 | 0 | 0 | `main/ipc/live-page-shares-handlers.ts` | cloud-sync (`crates/cloud-sync/src/shares.rs`) | all | 5 | 0 | 0 | 0 |  |  |
| `githubConnector` | CONN | 14 | 1 | 7 | `main/ipc/github-connector-handlers.ts` | connectors (`crates/connectors`) | all | 15 | 0 | 0 | 0 |  | the device flow, the store, the GitHub MCP proxy and the remote branches are Rust |
| `bitwardenConnector` | CONN | 6 | 1 | 3 | `main/ipc/bitwarden-connector-handlers.ts` | connectors (`crates/connectors`) + services (`bw_host`) | all | 7 | 0 | 0 | 0 |  |  |
| `passwordManagers` | CONN | 10 | 1 | 5 | `main/ipc/password-managers-handlers.ts` | connectors (`crates/connectors`) | all | 11 | 0 | 0 | 0 |  | Proton Pass driver and the remote branches are Rust |
| `vault` | CONN | 16 | 1 | 8 | `main/ipc/vault-handlers.ts` | connectors (`crates/connectors`) | all | 17 | 0 | 0 | 0 |  | the Vault service, the CSV import and the remote branches (vault v1 to v4) are Rust |
| `onePasswordConnector` | CONN | 11 | 1 | 3 | `main/ipc/onepassword-connector-handlers.ts` | connectors (`crates/connectors`) | all | 12 | 0 | 0 | 0 |  | the 1Password service and the remote branches are Rust |
| `routineFeed` | WF-PORT | 3 | 0 | 0 | `main/ipc/routine-feed-handlers.ts` | workflows | none | 3 | 0 | 0 | 0 |  | `routine-feed-server.ts` |
| `localServers` | WS | 3 | 0 | 0 | `main/ipc/local-server-handlers.ts` | workspace | most | 3 | 0 | 0 | 0 |  | Electron starts the processes through the core (`SERVICE_ROUTED_GROUPS`) |
| `marketplaceAgents` | CATALOG | 7 | 0 | 0 | `main/ipc/marketplace-agent-handlers.ts` | catalog (`agents.*`) | parts | 7 | 0 | 0 | 0 |  | `agent-marketplace-service.ts` (HTTP) is TS |
| `agentTemplates` | CATALOG | 6 | 1 | 0 | `main/ipc/agent-template-handlers.ts` | catalog (`agents.*`) | parts | 7 | 0 | 0 | 0 |  | `agent-template-service.ts` publishes |
| `auth` | AUTH | 33 | 2 | 0 | `main/ipc/account-handlers.ts` | core + team | all | 35 | 0 | 0 | 0 |  | account sign-in, central auth, mobile connect |
| `update` | SHELL-FEAT | 10 | 2 | 0 | `main/ipc/update-handlers.ts` | shell `update.rs` | - | 12 | 0 | 0 | 0 |  | SHELL-FEAT: updater |
| `appUpdate` | SHELL-FEAT | 2 | 0 | 0 | `main/ipc/app-update-handlers.ts` | shell `update.rs` | - | 2 | 0 | 0 | 0 |  | SHELL-FEAT: updater |
| `notifications` | SHELL-FEAT | 4 | 2 | 0 | `main/ipc/notification-handlers.ts` | shell `routes.rs` + os | - | 6 | 0 | 0 | 0 |  | SHELL-FEAT: notifications |
| `agent` | RT-WIRE3 | 120 | 1 | 120 | `main/ipc/agent-handlers.ts` | runtime, db, providers, claude | parts | 121 | 0 | 0 | 0 | 1 | `agent-service.ts` composes the runtime; new turns run on Rust with `CODEBOT_RUST_RUNTIME=turns` |
| `agentMemories` | REV-BD | 7 | 0 | 7 | `main/ipc/memory-handlers.ts` | db (`memory.*`) | parts | 7 | 0 | 0 | 0 |  |  |
| `sharedTables` | REV-BD | 2 | 0 | 2 | `main/ipc/shared-table-handlers.ts` | db | none | 2 | 0 | 0 | 0 |  |  |
| `agentRoutines` | REV-BD | 8 | 0 | 8 | `main/ipc/routine-handlers.ts` | db (`routines.*`) + workflows | parts | 8 | 0 | 0 | 0 |  |  |
| `channelMemories` | REV-BD | 5 | 0 | 5 | `main/ipc/channel-memory-handlers.ts` | db (`memory.*`) | parts | 5 | 0 | 0 | 0 |  |  |
| `channelFolders` | WS | 5 | 0 | 4 | `main/ipc/channel-folder-handlers.ts` | workspace + db | all | 5 | 0 | 0 | 0 |  |  |
| `channelRoutines` | REV-BD | 6 | 0 | 6 | `main/ipc/channel-routine-handlers.ts` | db (`routines.*`) + workflows | parts | 6 | 0 | 0 | 0 |  |  |
| `workflows` | WF-PORT | 32 | 0 | 32 | `main/ipc/workflow-handlers.ts` | workflows + db (`workflows.*`) | parts | 32 | 0 | 0 | 0 |  | GitHub export and the workflow folders are TS |
| `crm` | CATALOG | 10 | 0 | 10 | `main/ipc/crm-handlers.ts` | core | none | 10 | 0 | 0 | 0 |  | `backend/crm` |
| `projects` | WF-PORT | 28 | 4 | 27 | `main/ipc/project-handlers.ts` | workflows (`projectService.*`) + db (`projects.*`) | parts | 32 | 0 | 0 | 0 |  |  |
| `routineResults` | WF-PORT | 5 | 0 | 3 | `main/ipc/routine-result-handlers.ts` | workflows | none | 5 | 0 | 0 | 0 |  | `backend/routine-results` |
| `agentAttachments` | REV-BD | 13 | 1 | 11 | `main/ipc/attachment-handlers.ts` | db (`mailbox.*`) + core | parts | 14 | 0 | 0 | 0 |  | file previews are Rust (REV-BD); the remote attachment cache and the 4 open/download channels are TS |
| `agentFolders` | WS | 9 | 0 | 7 | `main/ipc/agent-folder-handlers.ts` | workspace | all | 9 | 0 | 0 | 0 |  | the core reads the agent folders from `codebot.db` (`app_config.rs`) |
| `agentInstructions` | PREFS | 3 | 0 | 2 | `main/ipc/agent-instructions-handlers.ts` | core | none | 3 | 0 | 0 | 0 |  |  |
| `attachmentImports` | REV-BD | 1 | 1 | 1 | `main/ipc/attachment-handlers.ts` | core | none | 2 | 0 | 0 | 0 |  |  |
| `browser` | REV-BD | 32 | 5 | 0 | `main/ipc/browser-handlers.ts` | browser | all | 37 | 0 | 0 | 0 |  | Electron: the TS browser host composes the Rust host (`CODEBOT_RUST_BROWSER`); Tauri: `crates/browser/src/app` in process |
| `browserInput` | REV-BD | 2 | 0 | 0 | `main/ipc/browser-handlers.ts` | browser | all | 2 | 0 | 0 | 0 |  |  |
| `fileGrants` | W17 | 1 | 0 | 0 | `main/file-grants.ts` | shell (`drops.rs`) | all | 1 | 0 | 0 | 0 |  | W-17: Electron mints ids in the preload (`app:grant-file`); Tauri mints them with the `shell_drop_mint` command |
| `servers` | SRV1 | 34 | 5 | 7 | `main/ipc/team-handlers.ts` | team (client side) | parts | 39 | 0 | 0 | 0 |  | `remote-server-manager.ts`: the connections to other hosts; every scoped call to another server goes through it |
| `agentAdmin` | PREFS | 41 | 0 | 41 | `main/ipc/agent-admin-handlers.ts` | core (preference files) | none | 41 | 0 | 0 | 0 |  |  |
| `mcpServers` | REV-BD | 22 | 0 | 22 | `main/ipc/mcp-server-handlers.ts` | db (`mcp.*`) + runtime (MCP router) | parts | 22 | 0 | 0 | 0 | 3 | all 19 channels are TAURI; the access store is Rust (REV-BD) |
| `storage` | CORE3-B | 13 | 0 | 10 | `main/ipc/storage-handlers.ts` | os (machine) + core | parts | 13 | 0 | 0 | 0 |  | done: machine readings (shell); `channels/storage.rs`: disk, open location, removable runtimes; the storage scanner (`storage-usage.ts`), library folders and `open-file` are TS |
| `agentImport` | CATALOG | 9 | 0 | 6 | `main/ipc/agent-import-handlers.ts` | core | none | 9 | 0 | 0 | 0 |  | `agent-import-service.ts`, Hermes import |
| `instanceTransfer` | AUTH-B | 7 | 1 | 6 | `main/ipc/instance-transfer-handlers.ts` | core | none | 8 | 0 | 0 | 0 |  | `instance-transfer-service.ts` |
| `plugins` | SHELL-FEAT | 1 | 1 | 0 | `main/ipc/plugin-handlers.ts` | shell (deep links) | - | 2 | 0 | 0 | 0 |  | SHELL-FEAT: deep links |
| `marketplace` | SHELL-FEAT | 1 | 1 | 0 | `main/ipc/marketplace-link-handlers.ts` | shell (deep links) | - | 2 | 0 | 0 | 0 |  | SHELL-FEAT: deep links |
| `host` | SRV2 | 23 | 1 | 0 | `main/ipc/team-handlers.ts` | team (`TeamHost`) | parts | 22 | 0 | 0 | 2 |  | `host-service.ts` |
| `events` | SRV2 | 11 | 0 | 11 | `main/ipc/events-handlers.ts` | workflows (webhooks) | parts | 11 | 0 | 0 | 0 |  | `host-events-api.ts` |
| `remoteDesktop` | SRV1 | 9 | 1 | 0 | `main/ipc/team-handlers.ts` | remote | most | 10 | 0 | 0 | 0 |  | `CODEBOT_RUST_REMOTE` stays off by decision |
| `explorer` | WS | 19 | 1 | 19 | `main/ipc/explorer-handlers.ts` | workspace | all | 20 | 0 | 0 | 0 | 4 |  |
| `replies` | PREFS | 7 | 0 | 7 | `main/ipc/reply-handlers.ts` | core (preference files) | none | 7 | 0 | 0 | 0 |  |  |
| `velm` | VC | 9 | 3 | 0 | `main/ipc/velm-handlers.ts` | velm-host | all | 12 | 0 | 0 | 0 |  |  |
| `terminal` | TERMINAL | 6 | 2 | 0 | `main/ipc/terminal-handlers.ts` | shell (`terminal.rs`) | all | 8 | 0 | 0 | 0 |  | the project terminals: a login shell in a PTY |
| `devServers` | DEVSERVERS | 8 | 2 | 0 | `main/ipc/dev-server-handlers.ts` | agent-host (`dev_servers.rs`) | all | 10 | 0 | 0 | 0 |  | background dev servers of the projects |
| `projectScripts` | DEVSERVERS | 2 | 0 | 0 | `main/ipc/dev-server-handlers.ts` | agent-host (`project_scripts.rs`) | all | 2 | 0 | 0 | 0 |  | `.codebot/actions.json` |
| `remoteTools` | REMOTETOOLS | 18 | 0 | 16 | `main/ipc/remote-tools-handlers.ts` | core (`remote_tools`) | all | 18 | 0 | 0 | 0 |  | terminals and dev servers of another server |
| `claudeSettings` | CLAUDESETTINGS | 9 | 0 | 0 | `main/ipc/claude-settings-handlers.ts` | agent-host (`claude_settings.rs`) | all | 9 | 0 | 0 | 0 |  | Claude Code hooks, plugins, subagents and output styles |
| `hostBorrow` | SRV1 | 6 | 0 | 6 | `main/ipc/host-borrow-handlers.ts` | core | none | 6 | 0 | 0 | 0 |  | `host-borrow-service.ts` |
| `chatInvitations` | CHATINVITATIONS | 11 | 1 | 0 | `main/ipc/chat-invitation-handlers.ts` | core (`chat_invitations`) | all | 11 | 0 | 1 | 0 |  | people list and invitations to group chats; the answers are those of an old service until package 4; the owner of the service allows people |
| `memoryUsage` | MEMORYUSAGE | 2 | 0 | 0 | `main/ipc/memory-usage-handlers.ts` | core (`memory_usage`) | all | 2 | 0 | 0 | 0 |  | memory of the app and its processes on this computer |

### Channels outside `IPC_ENDPOINTS`

| Channel | Kind | Electron | Status | Note |
| --- | --- | --- | --- | --- |
| `shell:process-memory` | invoke | none: the preload calls `process.getProcessMemoryInfo()` | TAURI | `memoryMb` of the calling page for the shim (WS, `ws_groups/`) |
| `codebot-live-page:seed` | sendSync | `main/live-pages/live-page-host.ts` | TAURI | live page preload (`src/preload/live-page.ts`) |
| `codebot-live-page:link` | sendSync | `main/live-pages/live-page-host.ts` | TAURI | live page preload |
| `codebot-live-page:message` | send | `main/live-pages/live-page-host.ts` | TAURI | live page preload |
| `codebot-team-webrtc-port` | MessagePort | `main/team-webrtc-bridge.ts` | TAURI | hidden WebRTC window of the team connections (`src/preload/team-webrtc.ts`) |

Shell-only channels (the shell page calls them; Electron has no such channel):

`spike:ping`, `spike:emit`, `shell:dialog.open`, `shell:dialog.save`, `shell:dialog.message`, `shell:overlays-state`, `shell:overlays-context-menu`, `shell:overlays-report`, `shell:overlays-reclaim`.

### Every channel

| Channel | Kind | Group.name | Scoped | Electron | Answered in Tauri by | Status |
| --- | --- | --- | --- | --- | --- | --- |
| `app:get-info` | request | `app.getAppInfo` |  | `main/ipc/app-handlers.ts` | shell `app_info.rs` | TAURI |
| `app:get-setup-state` | request | `app.getSetupState` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:save-setup` | request | `app.saveSetup` |  | `main/ipc/app-handlers.ts` | core `channels/app.rs` | TAURI |
| `app:setup-state` | event | `app.setupState` |  | `main/application-services.ts` | core event | TAURI |
| `app:report-renderer-timing` | request | `app.reportRendererTiming` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:get-approval-automation` | request | `app.getApprovalAutomation` |  | `main/ipc/app-handlers.ts` | core `channels/app.rs` | TAURI |
| `app:approval-automation` | event | `app.approvalAutomation` |  | `main/index.ts` | core event | TAURI |
| `app:get-busy-message-mode` | request | `app.getBusyMessageModePreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:get-agent-defaults` | request | `app.getAgentDefaults` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:get-agent-memory-limit` | request | `app.getAgentMemoryLimitPreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:agent-memory-limit` | event | `app.agentMemoryLimitPreference` |  | `main/index.ts` | core event | TAURI |
| `app:get-remote-session-reuse` | request | `app.getRemoteSessionReusePreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:set-remote-session-reuse` | request | `app.setRemoteSessionReusePreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:get-remote-network-route` | request | `app.getRemoteNetworkRoute` |  | `main/ipc/app-handlers.ts` | core `channels/app.rs` | TAURI |
| `app:set-remote-network-route` | request | `app.setRemoteNetworkRoute` |  | `main/ipc/app-handlers.ts` | core `channels/app.rs` | TAURI |
| `app:get-behavior-preference` | request | `app.getAppBehaviorPreference` |  | `main/ipc/app-handlers.ts` | shell `features/` | TAURI (login item, background run, keep awake, quit guard) |
| `app:set-behavior-preference` | request | `app.setAppBehaviorPreference` |  | `main/ipc/app-handlers.ts` | shell `features/` | TAURI (login item, background run, keep awake, quit guard) |
| `app:get-language-preference` | request | `app.getAppLanguagePreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:set-language-preference` | request | `app.setAppLanguagePreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:language-preference` | event | `app.appLanguagePreference` |  | `main/index.ts` | core event | TAURI |
| `app:get-logo-color-preference` | request | `app.getAppLogoColorPreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:set-logo-color-preference` | request | `app.setAppLogoColorPreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:logo-color-preference` | event | `app.appLogoColorPreference` |  | `main/index.ts` | core event | TAURI |
| `app:get-appearance-preference` | request | `app.getAppAppearancePreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:set-appearance-preference` | request | `app.setAppAppearancePreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:appearance-preference` | event | `app.appAppearancePreference` |  | `main/index.ts` | core event | TAURI |
| `app:list-installed-fonts` | request | `app.listInstalledFonts` |  | `main/ipc/app-handlers.ts` | core `channels/app.rs` | TAURI |
| `app:get-interface-size-preference` | request | `app.getAppInterfaceSizePreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:set-interface-size-preference` | request | `app.setAppInterfaceSizePreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:interface-size-preference` | event | `app.appInterfaceSizePreference` |  | `main/index.ts` | core event | TAURI |
| `app:open-settings` | event | `app.openSettings` |  | `main/main-window.ts` | shell event | TAURI (menus) |
| `app:open-update-settings` | event | `app.openUpdateSettings` |  | `main/main-window.ts` | shell event | TAURI (menus, updater) |
| `app:open-external` | request | `app.openExternal` |  | `main/ipc/app-handlers.ts` | core `channels/app.rs` | TAURI |
| `app:get-sent-message-stats` | request | `app.getSentMessageStats` |  | `main/ipc/app-handlers.ts` | core `channels/app.rs` | TAURI |
| `app:check-folder-access` | request | `app.checkFolderAccess` |  | `main/ipc/app-handlers.ts` | core `channels/app.rs` | TAURI |
| `app:open-url` | request | `app.openUrl` |  | `main/ipc/app-handlers.ts` | shell `native.rs` | TAURI |
| `app:open-html-in-browser` | request | `app.openHtmlInBrowser` |  | `main/ipc/app-handlers.ts` | core `channels/app.rs` | TAURI |
| `app:get-external-link-preference` | request | `app.getExternalLinkPreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:set-external-link-preference` | request | `app.setExternalLinkPreference` |  | `main/ipc/app-handlers.ts` | core renderer method | TAURI |
| `app:list-external-link-browsers` | request | `app.listExternalLinkBrowsers` |  | `main/ipc/app-handlers.ts` | shell `native.rs` | TAURI |
| `app:choose-external-link-app` | request | `app.chooseExternalLinkApp` |  | `main/ipc/app-handlers.ts` | shell `native.rs` | TAURI |
| `app:external-link-fallback` | event | `app.externalLinkFallback` |  | `main/application-services.ts` | shell event | TAURI |
| `app:open-chat-window` | request | `app.openChatWindow` |  | `main/ipc/app-handlers.ts` | shell `ipc_invoke` | TAURI |
| `app:get-chat-windows` | request | `app.getChatWindows` |  | `main/ipc/app-handlers.ts` | shell `ipc_invoke` | TAURI |
| `app:chat-windows` | event | `app.chatWindows` |  | `main/main-window.ts` | shell event | TAURI |
| `app:quit-shortcut-hint` | event | `app.quitShortcutHint` |  | `main/main-window.ts` | shell event | TAURI (shortcuts) |
| `maintenance:export-data` | request | `maintenance.exportData` |  | `main/ipc/app-handlers.ts` | core `channels/maintenance.rs` | TAURI |
| `maintenance:export-diagnostics` | request | `maintenance.exportDiagnostics` |  | `main/ipc/app-handlers.ts` | core `channels/maintenance.rs` | TAURI |
| `app:set-provider-on` | request | `providers.setProviderOn` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:connect-provider` | request | `providers.connectProvider` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:connect-provider-mainland-china` | request | `providers.connectProviderInMainlandChina` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:cancel-provider-sign-in` | request | `providers.cancelProviderSignIn` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:refresh-agent-providers` | request | `providers.refreshAgentProviders` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:restart-provider` | request | `providers.restartProvider` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:cancel-provider-restart` | request | `providers.cancelProviderRestart` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:choose-installed-cli` | request | `providers.chooseInstalledCli` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:update-provider-cli` | request | `providers.updateProviderCli` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:set-provider-api-key` | request | `providers.setProviderApiKey` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:clear-provider-api-key` | request | `providers.clearProviderApiKey` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:get-provider-api-key-state` | request | `providers.getProviderApiKeyState` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:start-provider-code-login` | request | `providers.startProviderCodeLogin` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:cancel-provider-code-login` | request | `providers.cancelProviderCodeLogin` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:connect-provider-account` | request | `providers.connectProviderAccount` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:connect-provider-account-key` | request | `providers.connectProviderAccountKey` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:cancel-provider-account-sign-in` | request | `providers.cancelProviderAccountSignIn` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:rename-provider-account` | request | `providers.renameProviderAccount` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:remove-provider-account` | request | `providers.removeProviderAccount` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:set-provider-account-pool` | request | `providers.setProviderAccountPool` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:use-provider-account` | request | `providers.useProviderAccount` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:set-live-voice-account` | request | `providers.setLiveVoiceAccount` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:sign-out-provider` | request | `providers.signOutProvider` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:provider-usage-resets` | request | `providers.providerUsageResets` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:reset-provider-usage` | request | `providers.resetProviderUsage` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:get-opencode-server` | request | `providers.getOpenCodeServer` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:set-opencode-server` | request | `providers.setOpenCodeServer` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `app:check-opencode-server` | request | `providers.checkOpenCodeServer` |  | `main/ipc/provider-handlers.ts` | core `channels/providers.rs` | TAURI |
| `provider-runtimes:get-status` | request | `providerRuntimes.getStatus` |  | `main/ipc/provider-handlers.ts` | core `channels/provider_runtimes.rs` | TAURI |
| `provider-runtimes:download` | request | `providerRuntimes.download` |  | `main/ipc/provider-handlers.ts` | core `channels/provider_runtimes.rs` | TAURI |
| `provider-runtimes:cancel` | request | `providerRuntimes.cancel` |  | `main/ipc/provider-handlers.ts` | core `channels/provider_runtimes.rs` | TAURI |
| `provider-runtimes:measure-download` | request | `providerRuntimes.measureDownload` |  | `main/ipc/provider-handlers.ts` | core `channels/provider_runtimes.rs` | TAURI |
| `provider-runtimes:remove-download` | request | `providerRuntimes.removeDownload` |  | `main/ipc/provider-handlers.ts` | core `channels/provider_runtimes.rs` | TAURI |
| `provider-runtimes:check-for-updates` | request | `providerRuntimes.checkForUpdates` |  | `main/ipc/provider-handlers.ts` | core `channels/provider_runtimes.rs` | TAURI |
| `provider-runtimes:event` | event | `providerRuntimes.event` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `voice:get-model-status` | request | `voice.getModelStatus` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:get-model-statuses` | request | `voice.getModelStatuses` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:prepare-model` | request | `voice.prepareModel` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:download-model` | request | `voice.downloadModel` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:cancel-model-download` | request | `voice.cancelModelDownload` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:remove-model` | request | `voice.removeModel` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:get-settings` | request | `voice.getSettings` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:set-settings` | request | `voice.setSettings` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:transcribe` | request | `voice.transcribe` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:set-api-key` | request | `voice.setApiKey` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:start-stream` | request | `voice.startStream` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:append-stream` | request | `voice.appendStream` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:finish-stream` | request | `voice.finishStream` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:cancel-stream` | request | `voice.cancelStream` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:model-status` | event | `voice.modelStatus` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `voice:stream-transcript` | event | `voice.streamTranscript` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `voice:get-speech-settings` | request | `voice.getSpeechSettings` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:set-speech-settings` | request | `voice.setSpeechSettings` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:get-speech-model-status` | request | `voice.getSpeechModelStatus` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:set-speech-api-key` | request | `voice.setSpeechApiKey` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:download-speech-model` | request | `voice.downloadSpeechModel` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:cancel-speech-model-download` | request | `voice.cancelSpeechModelDownload` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:remove-speech-model` | request | `voice.removeSpeechModel` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:speak` | request | `voice.speak` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:warm-speech` | request | `voice.warmSpeech` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:keep-recording` | request | `voice.keepRecording` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:speech-model-status` | event | `voice.speechModelStatus` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `voice:get-server` | request | `voice.getServer` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:probe-server` | request | `voice.probeServer` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:set-server` | request | `voice.setServer` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:server-settings` | event | `voice.serverSettings` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `voice:start-live` | request | `voice.startLive` | yes | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:stop-live` | request | `voice.stopLive` |  | `main/ipc/voice-handlers.ts` | core `channels/voice.rs` | TAURI |
| `voice:live-event` | event | `voice.liveEvent` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `dynamic-island:get-preference` | request | `dynamicIsland.getPreference` |  | `main/ipc/dynamic-island-handlers.ts` | shell `overlays/` | TAURI |
| `dynamic-island:set-preference` | request | `dynamicIsland.setPreference` |  | `main/ipc/dynamic-island-handlers.ts` | shell `overlays/` | TAURI |
| `dynamic-island:publish-presentation` | request | `dynamicIsland.publishPresentation` |  | `main/ipc/dynamic-island-handlers.ts` | shell `overlays/` | TAURI |
| `dynamic-island:get-presentation` | request | `dynamicIsland.getPresentation` |  | `main/ipc/dynamic-island-handlers.ts` | shell `overlays/` | TAURI |
| `dynamic-island:presentation` | event | `dynamicIsland.presentation` |  | `main/dynamic-island-window.ts` | shell `overlays/` event | TAURI |
| `dynamic-island:preference` | event | `dynamicIsland.preference` |  | `main/dynamic-island-window.ts` | shell `overlays/` event | TAURI |
| `dynamic-island:geometry` | event | `dynamicIsland.geometry` |  | `main/dynamic-island-window.ts` | shell `overlays/` event | TAURI |
| `dynamic-island:get-built-in-display-geometry` | request | `dynamicIsland.getBuiltInDisplayGeometry` |  | `main/ipc/dynamic-island-handlers.ts` | shell `overlays/` | TAURI |
| `dynamic-island:perform-action` | request | `dynamicIsland.performAction` |  | `main/ipc/dynamic-island-handlers.ts` | shell `overlays/` | TAURI |
| `dynamic-island:perform-haptic` | request | `dynamicIsland.performHaptic` |  | `main/ipc/dynamic-island-handlers.ts` | shell `overlays/` | TAURI |
| `dynamic-island:action` | event | `dynamicIsland.action` |  | `main/dynamic-island-window.ts` | shell `overlays/` event | TAURI |
| `dynamic-island:open-browser-takeover` | request | `dynamicIsland.openBrowserTakeover` |  | `main/ipc/dynamic-island-handlers.ts` | shell `overlays/` | TAURI |
| `dynamic-island:set-interactive` | request | `dynamicIsland.setInteractive` |  | `main/ipc/dynamic-island-handlers.ts` | shell `overlays/` | TAURI |
| `dynamic-island:set-input-region` | request | `dynamicIsland.setInputRegion` |  | `main/ipc/dynamic-island-handlers.ts` | shell `overlays/` | TAURI |
| `dynamic-island:set-xwayland` | request | `dynamicIsland.setXWayland` |  | `main/ipc/dynamic-island-handlers.ts` | shell `overlays/` | TAURI |
| `browser-dock:publish-presentation` | request | `browserDock.publishPresentation` |  | `main/ipc/browser-dock-handlers.ts` | shell `overlays/` | TAURI |
| `browser-dock:get-presentation` | request | `browserDock.getPresentation` |  | `main/ipc/browser-dock-handlers.ts` | shell `overlays/` | TAURI |
| `browser-dock:presentation` | event | `browserDock.presentation` |  | `main/browser-dock-overlay.ts` | shell `overlays/` event | TAURI |
| `browser-dock:perform-action` | request | `browserDock.performAction` |  | `main/ipc/browser-dock-handlers.ts` | shell `overlays/` | TAURI |
| `browser-dock:action` | event | `browserDock.action` |  | `main/browser-dock-overlay.ts` | shell `overlays/` event | TAURI |
| `browser-dock:set-frame` | request | `browserDock.setFrame` |  | `main/ipc/browser-dock-handlers.ts` | shell `overlays/` | TAURI |
| `browser-dock:shown` | event | `browserDock.shown` |  | `main/browser-dock-overlay.ts` | shell `overlays/` event | TAURI |
| `agent-dock:publish-presentation` | request | `agentDock.publishPresentation` |  | `main/ipc/agent-dock-handlers.ts` | shell `overlays/` | TAURI |
| `agent-dock:get-presentation` | request | `agentDock.getPresentation` |  | `main/ipc/agent-dock-handlers.ts` | shell `overlays/` | TAURI |
| `agent-dock:presentation` | event | `agentDock.presentation` |  | `main/agent-dock-window.ts` | shell `overlays/` event | TAURI |
| `agent-dock:perform-action` | request | `agentDock.performAction` |  | `main/ipc/agent-dock-handlers.ts` | shell `overlays/` | TAURI |
| `agent-dock:action` | event | `agentDock.action` |  | `main/agent-dock-window.ts` | shell `overlays/` event | TAURI |
| `agent-dock:set-interactive` | request | `agentDock.setInteractive` |  | `main/ipc/agent-dock-handlers.ts` | shell `overlays/` | TAURI |
| `agent-dock:set-input-region` | request | `agentDock.setInputRegion` |  | `main/ipc/agent-dock-handlers.ts` | shell `overlays/` | TAURI |
| `agent-dock:set-extent` | request | `agentDock.setExtent` |  | `main/ipc/agent-dock-handlers.ts` | shell `overlays/` | TAURI |
| `agent-dock:set-xwayland` | request | `agentDock.setXWayland` |  | `main/ipc/agent-dock-handlers.ts` | shell `overlays/` | TAURI |
| `agent-dock:close-chat` | event | `agentDock.closeChat` |  | `main/agent-dock-window.ts` | shell `overlays/` event | TAURI |
| `agent-dock:chat-changed` | event | `agentDock.chatChanged` |  | - | shell `overlays/` event | TAURI |
| `agent-dock:list-displays` | request | `agentDock.listDisplays` |  | `main/ipc/agent-dock-handlers.ts` | shell `overlays/` | TAURI |
| `agent-dock:drag` | request | `agentDock.drag` |  | `main/ipc/agent-dock-handlers.ts` | shell `overlays/` | TAURI |
| `agent-dock:moved` | event | `agentDock.moved` |  | `main/agent-dock-window.ts` | shell `overlays/` event | TAURI |
| `hidden-reload:request` | event | `hiddenReload.request` |  | `main/main-window-hidden-reload.ts` | shell event | TAURI |
| `hidden-reload:answer` | request | `hiddenReload.answer` |  | `main/ipc/hidden-reload-handlers.ts` | shell `ws_groups/` | TAURI |
| `computer-use:get-state` | request | `computerUse.getState` |  | `main/ipc/computer-use-handlers.ts` | core `channels/computer_use.rs` | TAURI |
| `computer-use:open-permission-pane` | request | `computerUse.openPermissionPane` |  | `main/ipc/computer-use-handlers.ts` | shell `ws_groups/` | TAURI |
| `computer-use:close-permission-help` | request | `computerUse.closePermissionHelp` |  | `main/ipc/computer-use-handlers.ts` | shell `ws_groups/` | TAURI |
| `computer-use:get-permission-app` | request | `computerUse.getPermissionApp` |  | `main/ipc/computer-use-handlers.ts` | shell `ws_groups/` | TAURI |
| `computer-use:start-permission-app-drag` | request | `computerUse.startPermissionAppDrag` |  | `main/ipc/computer-use-handlers.ts` | shell `ws_groups/` | TAURI |
| `computer-use:reveal-permission-app` | request | `computerUse.revealPermissionApp` |  | `main/ipc/computer-use-handlers.ts` | shell `ws_groups/` | TAURI |
| `computer-use:highlight-placement` | event | `computerUse.highlightPlacement` |  | `main/main-window.ts` | core event | TAURI |
| `mac-automation:request` | request | `macAutomation.request` |  | `main/ipc/mac-automation-handlers.ts` | core `channels/mac_automation.rs` | TAURI |
| `background-processes:list` | request | `backgroundProcesses.list` | yes | `main/ipc/background-process-handlers.ts` | core `channels/background_processes.rs` | TAURI |
| `background-processes:stop` | request | `backgroundProcesses.stop` | yes | `main/ipc/background-process-handlers.ts` | core `channels/background_processes.rs` | TAURI |
| `leftover:overview` | request | `leftover.overview` | yes | `main/ipc/leftover-handlers.ts` | core `channels/leftover.rs` | TAURI |
| `leftover:save-settings` | request | `leftover.saveSettings` | yes | `main/ipc/leftover-handlers.ts` | core `channels/leftover.rs` | TAURI |
| `leftover:add-job` | request | `leftover.addJob` | yes | `main/ipc/leftover-handlers.ts` | core `channels/leftover.rs` | TAURI |
| `leftover:remove-job` | request | `leftover.removeJob` | yes | `main/ipc/leftover-handlers.ts` | core `channels/leftover.rs` | TAURI |
| `leftover:start-job` | request | `leftover.startJob` | yes | `main/ipc/leftover-handlers.ts` | core `channels/leftover.rs` | TAURI |
| `slash-commands:list` | request | `slashCommands.list` | yes | `main/ipc/slash-command-handlers.ts` | core `channels/slash_commands.rs` | TAURI |
| `slash-commands:list-sessions` | request | `slashCommands.listSessions` | yes | `main/ipc/slash-command-handlers.ts` | core `channels/slash_commands.rs` | TAURI |
| `slash-commands:resume-session` | request | `slashCommands.resumeSession` | yes | `main/ipc/slash-command-handlers.ts` | core `channels/slash_commands.rs` | TAURI |
| `slash-commands:changed` | event | `slashCommands.changed` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `skills:local-list` | request | `skills.localList` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:local-get` | request | `skills.localGet` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:local-create` | request | `skills.localCreate` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:local-revise` | request | `skills.localRevise` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:local-install` | request | `skills.localInstall` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:list` | request | `skills.list` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:get` | request | `skills.get` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:get-by-slug` | request | `skills.getBySlug` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:list-mine` | request | `skills.listMine` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:choose-package` | request | `skills.choosePackage` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:submit` | request | `skills.submit` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:unpublish` | request | `skills.unpublish` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:list-installed` | request | `skills.listInstalled` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:install` | request | `skills.install` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:uninstall` | request | `skills.uninstall` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `skills:set-enabled` | request | `skills.setEnabled` |  | `main/ipc/skill-handlers.ts` | core `channels/skills.rs` | TAURI |
| `custom-providers:list` | request | `customProviders.list` |  | `main/ipc/custom-provider-handlers.ts` | core `channels/custom_providers.rs` | TAURI |
| `custom-providers:save` | request | `customProviders.save` |  | `main/ipc/custom-provider-handlers.ts` | core `channels/custom_providers.rs` | TAURI |
| `custom-providers:delete` | request | `customProviders.delete` |  | `main/ipc/custom-provider-handlers.ts` | core `channels/custom_providers.rs` | TAURI |
| `custom-providers:update` | request | `customProviders.update` |  | `main/ipc/custom-provider-handlers.ts` | core `channels/custom_providers.rs` | TAURI |
| `provider-detection:scan-model-servers` | request | `providerDetection.scanModelServers` | yes | `main/ipc/provider-detection-handlers.ts` | core `channels/provider_detection.rs` | TAURI |
| `provider-detection:discover-models` | request | `providerDetection.discoverModels` | yes | `main/ipc/provider-detection-handlers.ts` | core `channels/provider_detection.rs` | TAURI |
| `provider-detection:get-settings` | request | `providerDetection.getSettings` | yes | `main/ipc/provider-detection-handlers.ts` | core `channels/provider_detection.rs` | TAURI |
| `provider-detection:set-settings` | request | `providerDetection.setSettings` | yes | `main/ipc/provider-detection-handlers.ts` | core `channels/provider_detection.rs` | TAURI |
| `provider-detection:scan-agents` | request | `providerDetection.scanAgents` | yes | `main/ipc/provider-detection-handlers.ts` | core `channels/provider_detection.rs` | TAURI |
| `local-model-servers:list` | request | `localModelServers.list` |  | `main/ipc/local-model-servers-handlers.ts` | core `channels/local_model_servers.rs` | TAURI |
| `local-model-servers:refresh` | request | `localModelServers.refresh` |  | `main/ipc/local-model-servers-handlers.ts` | core `channels/local_model_servers.rs` | TAURI |
| `local-model-servers:watch` | request | `localModelServers.watch` |  | `main/ipc/local-model-servers-handlers.ts` | core `channels/local_model_servers.rs` | TAURI |
| `local-model-servers:test` | request | `localModelServers.test` |  | `main/ipc/local-model-servers-handlers.ts` | core `channels/local_model_servers.rs` | TAURI |
| `local-model-servers:scan-host` | request | `localModelServers.scanHost` |  | `main/ipc/local-model-servers-handlers.ts` | core `channels/local_model_servers.rs` | TAURI |
| `local-model-servers:save-settings` | request | `localModelServers.saveSettings` |  | `main/ipc/local-model-servers-handlers.ts` | core `channels/local_model_servers.rs` | TAURI |
| `local-model-servers:statuses` | event | `localModelServers.statuses` |  | `main/ipc/local-model-servers-handlers.ts` | core event | TAURI |
| `acp-registry:search` | request | `acpRegistry.search` | yes | `main/ipc/acp-registry-handlers.ts` | core `channels/acp_registry.rs` | TAURI |
| `acp-registry:installed` | request | `acpRegistry.installed` | yes | `main/ipc/acp-registry-handlers.ts` | core `channels/acp_registry.rs` | TAURI |
| `acp-registry:status` | request | `acpRegistry.status` | yes | `main/ipc/acp-registry-handlers.ts` | core `channels/acp_registry.rs` | TAURI |
| `acp-registry:install` | request | `acpRegistry.install` | yes | `main/ipc/acp-registry-handlers.ts` | core `channels/acp_registry.rs` | TAURI |
| `acp-registry:cancel` | request | `acpRegistry.cancel` | yes | `main/ipc/acp-registry-handlers.ts` | core `channels/acp_registry.rs` | TAURI |
| `acp-registry:remove` | request | `acpRegistry.remove` | yes | `main/ipc/acp-registry-handlers.ts` | core `channels/acp_registry.rs` | TAURI |
| `custom-agents:list` | request | `customAgents.list` | yes | `main/ipc/custom-agent-handlers.ts` | core `channels/custom_agents.rs` | TAURI |
| `custom-agents:save` | request | `customAgents.save` | yes | `main/ipc/custom-agent-handlers.ts` | core `channels/custom_agents.rs` | TAURI |
| `custom-agents:delete` | request | `customAgents.delete` | yes | `main/ipc/custom-agent-handlers.ts` | core `channels/custom_agents.rs` | TAURI |
| `custom-agents:check` | request | `customAgents.check` |  | `main/ipc/custom-agent-handlers.ts` | core `channels/custom_agents.rs` | TAURI |
| `custom-agents:usage` | request | `customAgents.usage` |  | `main/ipc/custom-agent-handlers.ts` | core `channels/custom_agents.rs` | TAURI |
| `provider-admin:start-code-login` | request | `providerAdmin.startCodeLogin` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:submit-code-login` | request | `providerAdmin.submitCodeLogin` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:cancel-code-login` | request | `providerAdmin.cancelCodeLogin` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:start-host-sign-in` | request | `providerAdmin.startHostSignIn` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:host-sign-in-status` | request | `providerAdmin.hostSignInStatus` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:cancel-host-sign-in` | request | `providerAdmin.cancelHostSignIn` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:accounts` | request | `providerAdmin.accounts` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:account-usage` | request | `providerAdmin.accountUsage` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:start-account-sign-in` | request | `providerAdmin.startAccountSignIn` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:account-sign-in-status` | request | `providerAdmin.accountSignInStatus` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:cancel-account-sign-in` | request | `providerAdmin.cancelAccountSignIn` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:connect-account-key` | request | `providerAdmin.connectAccountKey` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:start-account-code-login` | request | `providerAdmin.startAccountCodeLogin` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:submit-account-code-login` | request | `providerAdmin.submitAccountCodeLogin` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:account-code-login-status` | request | `providerAdmin.accountCodeLoginStatus` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:cancel-account-code-login` | request | `providerAdmin.cancelAccountCodeLogin` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:host-default-provider` | request | `providerAdmin.hostDefaultProvider` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:set-host-default-provider` | request | `providerAdmin.setHostDefaultProvider` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:rename-account` | request | `providerAdmin.renameAccount` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:remove-account` | request | `providerAdmin.removeAccount` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:set-account-pool` | request | `providerAdmin.setAccountPool` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:use-account` | request | `providerAdmin.useAccount` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:set-live-voice-account` | request | `providerAdmin.setLiveVoiceAccount` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:usage-resets` | request | `providerAdmin.usageResets` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:reset-usage` | request | `providerAdmin.resetUsage` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:sign-out` | request | `providerAdmin.signOut` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:start-relay-sign-in` | request | `providerAdmin.startRelaySignIn` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:start-own-account-relay-sign-in` | request | `providerAdmin.startOwnAccountRelaySignIn` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:start-account-relay-sign-in` | request | `providerAdmin.startAccountRelaySignIn` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:relay-sign-in-status` | request | `providerAdmin.relaySignInStatus` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:open-relay-sign-in` | request | `providerAdmin.openRelaySignIn` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:paste-relay-sign-in` | request | `providerAdmin.pasteRelaySignIn` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:cancel-relay-sign-in` | request | `providerAdmin.cancelRelaySignIn` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:get-api-key-state` | request | `providerAdmin.getApiKeyState` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:set-api-key` | request | `providerAdmin.setApiKey` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:clear-api-key` | request | `providerAdmin.clearApiKey` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:get-runtimes` | request | `providerAdmin.getRuntimes` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:download-runtime` | request | `providerAdmin.downloadRuntime` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:cancel-runtime` | request | `providerAdmin.cancelRuntime` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:check-runtime-updates` | request | `providerAdmin.checkRuntimeUpdates` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:list-custom-providers` | request | `providerAdmin.listCustomProviders` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:save-custom-provider` | request | `providerAdmin.saveCustomProvider` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:update-custom-provider` | request | `providerAdmin.updateCustomProvider` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:delete-custom-provider` | request | `providerAdmin.deleteCustomProvider` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:provider-use` | request | `providerAdmin.providerUse` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `provider-admin:set-provider-use` | request | `providerAdmin.setProviderUse` | yes | `main/ipc/provider-admin-handlers.ts` | core `channels/provider_admin.rs` | TAURI |
| `messaging:get-slack-overview` | request | `messaging.getSlackOverview` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:connect-slack-workspace` | request | `messaging.connectSlackWorkspace` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:disconnect-slack-workspace` | request | `messaging.disconnectSlackWorkspace` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:reconnect-slack-workspace` | request | `messaging.reconnectSlackWorkspace` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:set-slack-enabled` | request | `messaging.setSlackEnabled` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:add-slack-orchestrator` | request | `messaging.addSlackOrchestrator` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:get-discord-overview` | request | `messaging.getDiscordOverview` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:connect-discord-guild` | request | `messaging.connectDiscordGuild` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:disconnect-discord-guild` | request | `messaging.disconnectDiscordGuild` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:reconnect-discord-guild` | request | `messaging.reconnectDiscordGuild` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:set-discord-enabled` | request | `messaging.setDiscordEnabled` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:add-discord-orchestrator` | request | `messaging.addDiscordOrchestrator` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:get-discord-access` | request | `messaging.getDiscordAccess` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:list-discord-roles` | request | `messaging.listDiscordRoles` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:set-discord-access` | request | `messaging.setDiscordAccess` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:get-telegram-overview` | request | `messaging.getTelegramOverview` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:connect-telegram-chat` | request | `messaging.connectTelegramChat` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:disconnect-telegram-chat` | request | `messaging.disconnectTelegramChat` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:reconnect-telegram-chat` | request | `messaging.reconnectTelegramChat` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:set-telegram-enabled` | request | `messaging.setTelegramEnabled` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:add-telegram-orchestrator` | request | `messaging.addTelegramOrchestrator` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:get-direct-mode` | request | `messaging.getDirectMode` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:probe-direct` | request | `messaging.probeDirect` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:connect-direct` | request | `messaging.connectDirect` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:get-whatsapp-overview` | request | `messaging.getWhatsAppOverview` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:start-whatsapp-link` | request | `messaging.startWhatsAppLink` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:get-whatsapp-link-state` | request | `messaging.getWhatsAppLinkState` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:cancel-whatsapp-link` | request | `messaging.cancelWhatsAppLink` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:disconnect-whatsapp-number` | request | `messaging.disconnectWhatsAppNumber` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:reconnect-whatsapp-number` | request | `messaging.reconnectWhatsAppNumber` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:set-whatsapp-enabled` | request | `messaging.setWhatsAppEnabled` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:add-whatsapp-orchestrator` | request | `messaging.addWhatsAppOrchestrator` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:list-whatsapp-groups` | request | `messaging.listWhatsAppGroups` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:add-whatsapp-sender` | request | `messaging.addWhatsAppSender` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:remove-whatsapp-sender` | request | `messaging.removeWhatsAppSender` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:answer-whatsapp-request` | request | `messaging.answerWhatsAppRequest` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:set-whatsapp-own-number` | request | `messaging.setWhatsAppOwnNumber` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:set-whatsapp-working-message` | request | `messaging.setWhatsAppWorkingMessage` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:set-whatsapp-status-reactions` | request | `messaging.setWhatsAppStatusReactions` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:set-whatsapp-sender-read-only` | request | `messaging.setWhatsAppSenderReadOnly` |  | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-overview` | request | `messaging.hostOverview` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-connect` | request | `messaging.hostConnect` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-disconnect` | request | `messaging.hostDisconnect` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-reconnect` | request | `messaging.hostReconnect` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-set-enabled` | request | `messaging.hostSetEnabled` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-add-orchestrator` | request | `messaging.hostAddOrchestrator` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-get-discord-access` | request | `messaging.hostGetDiscordAccess` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-list-discord-roles` | request | `messaging.hostListDiscordRoles` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-set-discord-access` | request | `messaging.hostSetDiscordAccess` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-get-whatsapp-overview` | request | `messaging.hostGetWhatsAppOverview` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-start-whatsapp-link` | request | `messaging.hostStartWhatsAppLink` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-get-whatsapp-link-state` | request | `messaging.hostGetWhatsAppLinkState` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-cancel-whatsapp-link` | request | `messaging.hostCancelWhatsAppLink` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-disconnect-whatsapp-number` | request | `messaging.hostDisconnectWhatsAppNumber` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-reconnect-whatsapp-number` | request | `messaging.hostReconnectWhatsAppNumber` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-set-whatsapp-enabled` | request | `messaging.hostSetWhatsAppEnabled` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-add-whatsapp-orchestrator` | request | `messaging.hostAddWhatsAppOrchestrator` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-list-whatsapp-groups` | request | `messaging.hostListWhatsAppGroups` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-add-whatsapp-sender` | request | `messaging.hostAddWhatsAppSender` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-remove-whatsapp-sender` | request | `messaging.hostRemoveWhatsAppSender` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-answer-whatsapp-request` | request | `messaging.hostAnswerWhatsAppRequest` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-set-whatsapp-own-number` | request | `messaging.hostSetWhatsAppOwnNumber` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-set-whatsapp-working-message` | request | `messaging.hostSetWhatsAppWorkingMessage` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-set-whatsapp-status-reactions` | request | `messaging.hostSetWhatsAppStatusReactions` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `messaging:host-set-whatsapp-sender-read-only` | request | `messaging.hostSetWhatsAppSenderReadOnly` | yes | `main/ipc/messaging-handlers.ts` | core `channels/messaging.rs` | TAURI |
| `host-admin:update-identity` | request | `hostAdmin.updateIdentity` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:rotate-host-key` | request | `hostAdmin.rotateHostKey` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:restart-host` | request | `hostAdmin.restartHost` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-release-status` | request | `hostAdmin.getReleaseStatus` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:check-release` | request | `hostAdmin.checkRelease` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-update-status` | request | `hostAdmin.getUpdateStatus` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:check-for-update` | request | `hostAdmin.checkForUpdate` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:start-update` | request | `hostAdmin.startUpdate` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:cancel-update` | request | `hostAdmin.cancelUpdate` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-update-settings` | request | `hostAdmin.setUpdateSettings` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-advanced-features` | request | `hostAdmin.getAdvancedFeatures` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-advanced-feature` | request | `hostAdmin.setAdvancedFeature` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-browser-switch` | request | `hostAdmin.getBrowserSwitch` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-browser-switch` | request | `hostAdmin.setBrowserSwitch` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-browser-tab-limit` | request | `hostAdmin.getBrowserTabLimit` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-browser-tab-limit` | request | `hostAdmin.setBrowserTabLimit` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-timezone` | request | `hostAdmin.getTimezone` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-timezone` | request | `hostAdmin.setTimezone` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-signal-home` | request | `hostAdmin.getSignalHome` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-signal-home` | request | `hostAdmin.setSignalHome` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-voice-model` | request | `hostAdmin.getVoiceModel` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:change-voice-model` | request | `hostAdmin.changeVoiceModel` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-turn-limits` | request | `hostAdmin.getTurnLimits` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-turn-limits` | request | `hostAdmin.setTurnLimits` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-personality` | request | `hostAdmin.getPersonality` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-personality` | request | `hostAdmin.setPersonality` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-agent-memory-limit` | request | `hostAdmin.getAgentMemoryLimit` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-agent-memory-limit` | request | `hostAdmin.setAgentMemoryLimit` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-memory-review` | request | `hostAdmin.getMemoryReview` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-memory-review` | request | `hostAdmin.setMemoryReview` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-skill-learning` | request | `hostAdmin.getSkillLearning` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-skill-learning` | request | `hostAdmin.setSkillLearning` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-browsing-memory` | request | `hostAdmin.getBrowsingMemory` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-browsing-memory` | request | `hostAdmin.setBrowsingMemory` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-machine-alerts` | request | `hostAdmin.getMachineAlerts` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-machine-alerts` | request | `hostAdmin.setMachineAlerts` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-prompt-cache-ttl` | request | `hostAdmin.getPromptCacheTtl` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-prompt-cache-ttl` | request | `hostAdmin.setPromptCacheTtl` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-cache-expiry-compaction` | request | `hostAdmin.getCacheExpiryCompaction` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-cache-expiry-compaction` | request | `hostAdmin.setCacheExpiryCompaction` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-project-scaffold` | request | `hostAdmin.getProjectScaffold` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-project-scaffold` | request | `hostAdmin.setProjectScaffold` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-claude-user-setup` | request | `hostAdmin.getClaudeUserSetup` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-claude-user-setup` | request | `hostAdmin.setClaudeUserSetup` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-claude-chrome` | request | `hostAdmin.getClaudeChrome` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-claude-chrome` | request | `hostAdmin.setClaudeChrome` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-claude-compact-window` | request | `hostAdmin.getClaudeCompactWindow` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-claude-compact-window` | request | `hostAdmin.setClaudeCompactWindow` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-provider-environment` | request | `hostAdmin.getProviderEnvironment` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-provider-environment` | request | `hostAdmin.setProviderEnvironment` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-provider-instance` | request | `hostAdmin.getProviderInstance` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-provider-instance` | request | `hostAdmin.setProviderInstance` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-model-visibility` | request | `hostAdmin.getModelVisibility` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-model-visibility` | request | `hostAdmin.setModelVisibility` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-model-name` | request | `hostAdmin.setModelName` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-agent-access` | request | `hostAdmin.getAgentAccess` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:set-agent-access` | request | `hostAdmin.setAgentAccess` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `host-admin:get-audit-log` | request | `hostAdmin.getAuditLog` | yes | `main/ipc/host-admin-handlers.ts` | core `channels/host_admin.rs` | TAURI |
| `cloud-sync:status` | request | `cloudSync.status` |  | `main/ipc/cloud-sync-handlers.ts` | core `channels/cloud_sync.rs` | TAURI |
| `cloud-sync:connect` | request | `cloudSync.connect` |  | `main/ipc/cloud-sync-handlers.ts` | core `channels/cloud_sync.rs` | TAURI |
| `cloud-sync:cancel` | request | `cloudSync.cancel` |  | `main/ipc/cloud-sync-handlers.ts` | core `channels/cloud_sync.rs` | TAURI |
| `cloud-sync:disconnect` | request | `cloudSync.disconnect` |  | `main/ipc/cloud-sync-handlers.ts` | core `channels/cloud_sync.rs` | TAURI |
| `cloud-sync:changed` | event | `cloudSync.changed` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `live-pages:list` | request | `livePages.list` |  | `main/ipc/live-pages-handlers.ts` | core `channels/live_pages.rs` | TAURI |
| `live-pages:preview` | request | `livePages.preview` |  | `main/ipc/live-pages-handlers.ts` | core `channels/live_pages.rs` | TAURI |
| `live-pages:open` | request | `livePages.open` |  | `main/ipc/live-pages-handlers.ts` | core `channels/live_pages.rs` | TAURI |
| `live-pages:close` | request | `livePages.close` |  | `main/ipc/live-pages-handlers.ts` | core `channels/live_pages.rs` | TAURI |
| `live-pages:reload` | request | `livePages.reload` |  | `main/ipc/live-pages-handlers.ts` | core `channels/live_pages.rs` | TAURI |
| `live-pages:place` | request | `livePages.place` |  | `main/ipc/live-pages-handlers.ts` | core `channels/live_pages.rs` | TAURI |
| `live-pages:folders` | request | `livePages.folders` |  | `main/ipc/live-pages-handlers.ts` | core `channels/live_pages.rs` | TAURI |
| `live-pages:save-folders` | request | `livePages.saveFolders` |  | `main/ipc/live-pages-handlers.ts` | core `channels/live_pages.rs` | TAURI |
| `live-pages:open-window` | request | `livePages.openWindow` |  | `main/ipc/live-pages-handlers.ts` | shell `ipc_invoke` | TAURI |
| `live-pages:changed` | event | `livePages.changed` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `live-page-shares:list` | request | `livePageShares.list` |  | `main/ipc/live-page-shares-handlers.ts` | core `channels/live_page_shares.rs` | TAURI |
| `live-page-shares:people` | request | `livePageShares.people` |  | `main/ipc/live-page-shares-handlers.ts` | core `channels/live_page_shares.rs` | TAURI |
| `live-page-shares:add` | request | `livePageShares.add` |  | `main/ipc/live-page-shares-handlers.ts` | core `channels/live_page_shares.rs` | TAURI |
| `live-page-shares:change` | request | `livePageShares.change` |  | `main/ipc/live-page-shares-handlers.ts` | core `channels/live_page_shares.rs` | TAURI |
| `live-page-shares:remove` | request | `livePageShares.remove` |  | `main/ipc/live-page-shares-handlers.ts` | core `channels/live_page_shares.rs` | TAURI |
| `github-connector:status` | request | `githubConnector.status` |  | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `github-connector:connect` | request | `githubConnector.connect` |  | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `github-connector:cancel` | request | `githubConnector.cancel` |  | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `github-connector:disconnect` | request | `githubConnector.disconnect` |  | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `github-connector:repositories` | request | `githubConnector.repositories` |  | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `github-connector:open-verification` | request | `githubConnector.openVerification` |  | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `github-connector:open-install` | request | `githubConnector.openInstall` |  | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `github-connector:changed` | event | `githubConnector.changed` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `github-connector:host-status` | request | `githubConnector.hostStatus` | yes | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `github-connector:host-connect` | request | `githubConnector.hostConnect` | yes | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `github-connector:host-cancel` | request | `githubConnector.hostCancel` | yes | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `github-connector:host-disconnect` | request | `githubConnector.hostDisconnect` | yes | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `github-connector:host-repositories` | request | `githubConnector.hostRepositories` | yes | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `github-connector:host-open-verification` | request | `githubConnector.hostOpenVerification` | yes | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `github-connector:host-open-install` | request | `githubConnector.hostOpenInstall` | yes | `main/ipc/github-connector-handlers.ts` | core `channels/github_connector.rs` | TAURI |
| `bitwarden-connector:status` | request | `bitwardenConnector.status` |  | `main/ipc/bitwarden-connector-handlers.ts` | core `channels/bitwarden_connector.rs` | TAURI |
| `bitwarden-connector:connect` | request | `bitwardenConnector.connect` |  | `main/ipc/bitwarden-connector-handlers.ts` | core `channels/bitwarden_connector.rs` | TAURI |
| `bitwarden-connector:disconnect` | request | `bitwardenConnector.disconnect` |  | `main/ipc/bitwarden-connector-handlers.ts` | core `channels/bitwarden_connector.rs` | TAURI |
| `bitwarden-connector:changed` | event | `bitwardenConnector.changed` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `bitwarden-connector:host-status` | request | `bitwardenConnector.hostStatus` | yes | `main/ipc/bitwarden-connector-handlers.ts` | core `channels/bitwarden_connector.rs` | TAURI |
| `bitwarden-connector:host-connect` | request | `bitwardenConnector.hostConnect` | yes | `main/ipc/bitwarden-connector-handlers.ts` | core `channels/bitwarden_connector.rs` | TAURI |
| `bitwarden-connector:host-disconnect` | request | `bitwardenConnector.hostDisconnect` | yes | `main/ipc/bitwarden-connector-handlers.ts` | core `channels/bitwarden_connector.rs` | TAURI |
| `password-managers:list` | request | `passwordManagers.list` |  | `main/ipc/password-managers-handlers.ts` | core `channels/password_managers.rs` | TAURI |
| `password-managers:connect` | request | `passwordManagers.connect` |  | `main/ipc/password-managers-handlers.ts` | core `channels/password_managers.rs` | TAURI |
| `password-managers:cancel` | request | `passwordManagers.cancel` |  | `main/ipc/password-managers-handlers.ts` | core `channels/password_managers.rs` | TAURI |
| `password-managers:disconnect` | request | `passwordManagers.disconnect` |  | `main/ipc/password-managers-handlers.ts` | core `channels/password_managers.rs` | TAURI |
| `password-managers:open-sign-in` | request | `passwordManagers.openSignIn` |  | `main/ipc/password-managers-handlers.ts` | core `channels/password_managers.rs` | TAURI |
| `password-managers:changed` | event | `passwordManagers.changed` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `password-managers:host-list` | request | `passwordManagers.hostList` | yes | `main/ipc/password-managers-handlers.ts` | core `channels/password_managers.rs` | TAURI |
| `password-managers:host-connect` | request | `passwordManagers.hostConnect` | yes | `main/ipc/password-managers-handlers.ts` | core `channels/password_managers.rs` | TAURI |
| `password-managers:host-cancel` | request | `passwordManagers.hostCancel` | yes | `main/ipc/password-managers-handlers.ts` | core `channels/password_managers.rs` | TAURI |
| `password-managers:host-disconnect` | request | `passwordManagers.hostDisconnect` | yes | `main/ipc/password-managers-handlers.ts` | core `channels/password_managers.rs` | TAURI |
| `password-managers:host-open-sign-in` | request | `passwordManagers.hostOpenSignIn` | yes | `main/ipc/password-managers-handlers.ts` | core `channels/password_managers.rs` | TAURI |
| `vault:list` | request | `vault.list` |  | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:save` | request | `vault.save` |  | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:delete` | request | `vault.delete` |  | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:reveal` | request | `vault.reveal` |  | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:copy` | request | `vault.copy` |  | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:import-csv` | request | `vault.importCsv` |  | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:reset` | request | `vault.reset` |  | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:codes` | request | `vault.codes` |  | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:changed` | event | `vault.changed` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `vault:host-list` | request | `vault.hostList` | yes | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:host-save` | request | `vault.hostSave` | yes | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:host-delete` | request | `vault.hostDelete` | yes | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:host-reveal` | request | `vault.hostReveal` | yes | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:host-copy` | request | `vault.hostCopy` | yes | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:host-reset` | request | `vault.hostReset` | yes | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:host-codes` | request | `vault.hostCodes` | yes | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `vault:host-import-csv` | request | `vault.hostImportCsv` | yes | `main/ipc/vault-handlers.ts` | core `channels/vault.rs` | TAURI |
| `onepassword-connector:status` | request | `onePasswordConnector.status` |  | `main/ipc/onepassword-connector-handlers.ts` | core `channels/one_password_connector.rs` | TAURI |
| `onepassword-connector:check-setup` | request | `onePasswordConnector.checkSetup` |  | `main/ipc/onepassword-connector-handlers.ts` | core `channels/one_password_connector.rs` | TAURI |
| `onepassword-connector:install-cli` | request | `onePasswordConnector.installCli` |  | `main/ipc/onepassword-connector-handlers.ts` | core `channels/one_password_connector.rs` | TAURI |
| `onepassword-connector:open-app` | request | `onePasswordConnector.openApp` |  | `main/ipc/onepassword-connector-handlers.ts` | core `channels/one_password_connector.rs` | TAURI |
| `onepassword-connector:connect` | request | `onePasswordConnector.connect` |  | `main/ipc/onepassword-connector-handlers.ts` | core `channels/one_password_connector.rs` | TAURI |
| `onepassword-connector:connect-with-token` | request | `onePasswordConnector.connectWithToken` |  | `main/ipc/onepassword-connector-handlers.ts` | core `channels/one_password_connector.rs` | TAURI |
| `onepassword-connector:cancel` | request | `onePasswordConnector.cancel` |  | `main/ipc/onepassword-connector-handlers.ts` | core `channels/one_password_connector.rs` | TAURI |
| `onepassword-connector:disconnect` | request | `onePasswordConnector.disconnect` |  | `main/ipc/onepassword-connector-handlers.ts` | core `channels/one_password_connector.rs` | TAURI |
| `onepassword-connector:changed` | event | `onePasswordConnector.changed` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `onepassword-connector:host-status` | request | `onePasswordConnector.hostStatus` | yes | `main/ipc/onepassword-connector-handlers.ts` | core `channels/one_password_connector.rs` | TAURI |
| `onepassword-connector:host-connect-with-token` | request | `onePasswordConnector.hostConnectWithToken` | yes | `main/ipc/onepassword-connector-handlers.ts` | core `channels/one_password_connector.rs` | TAURI |
| `onepassword-connector:host-disconnect` | request | `onePasswordConnector.hostDisconnect` | yes | `main/ipc/onepassword-connector-handlers.ts` | core `channels/one_password_connector.rs` | TAURI |
| `routine-feed:get` | request | `routineFeed.get` |  | `main/ipc/routine-feed-handlers.ts` | core `channels/routine_feed.rs` | TAURI |
| `routine-feed:create` | request | `routineFeed.create` |  | `main/ipc/routine-feed-handlers.ts` | core `channels/routine_feed.rs` | TAURI |
| `routine-feed:remove` | request | `routineFeed.remove` |  | `main/ipc/routine-feed-handlers.ts` | core `channels/routine_feed.rs` | TAURI |
| `local-servers:create` | request | `localServers.create` |  | `main/ipc/local-server-handlers.ts` | core `channels/local_servers.rs` | TAURI |
| `local-servers:restart` | request | `localServers.restart` |  | `main/ipc/local-server-handlers.ts` | core `channels/local_servers.rs` | TAURI |
| `local-servers:delete` | request | `localServers.delete` |  | `main/ipc/local-server-handlers.ts` | core `channels/local_servers.rs` | TAURI |
| `marketplace-agents:list` | request | `marketplaceAgents.list` |  | `main/ipc/marketplace-agent-handlers.ts` | core `channels/marketplace_agents.rs` | TAURI |
| `marketplace-agents:get` | request | `marketplaceAgents.get` |  | `main/ipc/marketplace-agent-handlers.ts` | core `channels/marketplace_agents.rs` | TAURI |
| `marketplace-agents:get-listing` | request | `marketplaceAgents.getListing` |  | `main/ipc/marketplace-agent-handlers.ts` | core `channels/marketplace_agents.rs` | TAURI |
| `marketplace-agents:list-mine` | request | `marketplaceAgents.listMine` |  | `main/ipc/marketplace-agent-handlers.ts` | core `channels/marketplace_agents.rs` | TAURI |
| `marketplace-agents:preview` | request | `marketplaceAgents.preview` |  | `main/ipc/marketplace-agent-handlers.ts` | core `channels/marketplace_agents.rs` | TAURI |
| `marketplace-agents:submit` | request | `marketplaceAgents.submit` |  | `main/ipc/marketplace-agent-handlers.ts` | core `channels/marketplace_agents.rs` | TAURI |
| `marketplace-agents:install` | request | `marketplaceAgents.install` |  | `main/ipc/marketplace-agent-handlers.ts` | core `channels/marketplace_agents.rs` | TAURI |
| `agent-templates:preview` | request | `agentTemplates.preview` |  | `main/ipc/agent-template-handlers.ts` | core `channels/agent_templates.rs` | TAURI |
| `agent-templates:publish` | request | `agentTemplates.publish` |  | `main/ipc/agent-template-handlers.ts` | core `channels/agent_templates.rs` | TAURI |
| `agent-templates:unpublish` | request | `agentTemplates.unpublish` |  | `main/ipc/agent-template-handlers.ts` | core `channels/agent_templates.rs` | TAURI |
| `agent-templates:get` | request | `agentTemplates.get` |  | `main/ipc/agent-template-handlers.ts` | core `channels/agent_templates.rs` | TAURI |
| `agent-templates:install` | request | `agentTemplates.install` |  | `main/ipc/agent-template-handlers.ts` | core `channels/agent_templates.rs` | TAURI |
| `agent-templates:take-pending-link` | request | `agentTemplates.takePendingLink` |  | `main/ipc/agent-template-handlers.ts` | shell `features/` | TAURI |
| `agent-templates:open-link` | event | `agentTemplates.openLink` |  | `main/index.ts` | shell event | TAURI (deep links) |
| `auth:get-state` | request | `auth.getState` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:retry` | request | `auth.retry` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:sign-in` | request | `auth.signIn` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:cancel-sign-in` | request | `auth.cancelSignIn` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:password-sign-in` | request | `auth.passwordSignIn` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:get-service-settings` | request | `auth.getServiceSettings` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:set-service-url` | request | `auth.setServiceUrl` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:check-service-url` | request | `auth.checkServiceUrl` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:update-name` | request | `auth.updateName` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:update-avatar` | request | `auth.updateAvatar` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:update-chat-color` | request | `auth.updateChatColor` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:create-mobile-connect` | request | `auth.createMobileConnect` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:cancel-mobile-connect` | request | `auth.cancelMobileConnect` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:get-mobile-connect-link` | request | `auth.getMobileConnectLink` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:create-mobile-connect-link` | request | `auth.createMobileConnectLink` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:revoke-mobile-connect-link` | request | `auth.revokeMobileConnectLink` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:list-mobile-connected-devices` | request | `auth.listMobileConnectedDevices` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:list-account-sessions` | request | `auth.listAccountSessions` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:revoke-account-session` | request | `auth.revokeAccountSession` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:revoke-mobile-connected-device` | request | `auth.revokeMobileConnectedDevice` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:logout` | request | `auth.logout` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:company-sign-in:get` | request | `auth.getCompanySignIn` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:company-sign-in:test` | request | `auth.testCompanySignIn` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:company-sign-in:cancel-test` | request | `auth.cancelCompanySignInTest` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:company-sign-in:set-enabled` | request | `auth.setCompanySignInEnabled` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:company-sign-in:remove` | request | `auth.removeCompanySignIn` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:company-sign-in:create-scim-token` | request | `auth.createCompanySignInScimToken` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:company-sign-in:revoke-scim-token` | request | `auth.revokeCompanySignInScimToken` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:list-owner-transfers` | request | `auth.listOwnerTransfers` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:accept-owner-transfer` | request | `auth.acceptOwnerTransfer` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:decline-owner-transfer` | request | `auth.declineOwnerTransfer` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:create-server-claim` | request | `auth.createServerClaim` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:refresh-servers` | request | `auth.refreshServers` |  | `main/ipc/account-handlers.ts` | core `channels/auth.rs` | TAURI |
| `auth:event` | event | `auth.event` |  | `main/index.ts`, `main/main-window.ts` | core event | TAURI |
| `auth:owner-transfers-changed` | event | `auth.ownerTransfersChanged` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `update:get-status` | request | `update.getStatus` |  | `main/ipc/update-handlers.ts` | shell `native.rs` (`update.rs`) | TAURI (updater) |
| `update:check` | request | `update.check` |  | `main/ipc/update-handlers.ts` | shell `native.rs` (`update.rs`) | TAURI (updater) |
| `update:download` | request | `update.download` |  | `main/ipc/update-handlers.ts` | shell `native.rs` (`update.rs`) | TAURI (updater) |
| `update:install` | request | `update.install` |  | `main/ipc/update-handlers.ts` | shell `native.rs` (`update.rs`) | TAURI (updater) |
| `update:get-preference` | request | `update.getPreference` |  | `main/ipc/update-handlers.ts` | shell `native.rs` (`update.rs`) | TAURI (updater) |
| `update:set-preference` | request | `update.setPreference` |  | `main/ipc/update-handlers.ts` | shell `native.rs` (`update.rs`) | TAURI (updater) |
| `update:cancel-scheduled-restart` | request | `update.cancelScheduledRestart` |  | `main/ipc/update-handlers.ts` | shell `native.rs` (`update.rs`) | TAURI (updater) |
| `update:restart-when-idle` | request | `update.restartWhenIdle` |  | `main/ipc/update-handlers.ts` | shell `native.rs` (`update.rs`) | TAURI (updater) |
| `update:cancel-idle-restart` | request | `update.cancelIdleRestart` |  | `main/ipc/update-handlers.ts` | shell `native.rs` (`update.rs`) | TAURI (updater) |
| `update:restart-now` | request | `update.restartNow` |  | `main/ipc/update-handlers.ts` | shell `native.rs` (`update.rs`) | TAURI (updater) |
| `update:event` | event | `update.event` |  | `main/renderer-forwarders.ts` | shell event | TAURI (updater) |
| `update:preference-event` | event | `update.preference` |  | `main/renderer-forwarders.ts` | shell event | TAURI (updater) |
| `app-update:get-feed` | request | `appUpdate.getFeed` |  | `main/ipc/app-update-handlers.ts` | shell `features/` | TAURI (updater) |
| `app-update:set-feed-url` | request | `appUpdate.setFeedUrl` |  | `main/ipc/app-update-handlers.ts` | shell `features/` | TAURI (updater) |
| `notifications:get-preference` | request | `notifications.getPreference` |  | `main/ipc/notification-handlers.ts` | shell `routes.rs` | TAURI (notifications) |
| `notifications:set-preference` | request | `notifications.setPreference` |  | `main/ipc/notification-handlers.ts` | shell `routes.rs` | TAURI (notifications) |
| `notifications:test` | request | `notifications.test` |  | `main/ipc/notification-handlers.ts` | shell `routes.rs` | TAURI (notifications) |
| `notifications:open-settings` | request | `notifications.openSettings` |  | `main/ipc/notification-handlers.ts` | shell `routes.rs` | TAURI (notifications) |
| `notifications:opened-event` | event | `notifications.opened` |  | `main/renderer-forwarders.ts` | shell event | TAURI (notifications) |
| `notifications:workflow-opened-event` | event | `notifications.workflowOpened` |  | `main/renderer-forwarders.ts` | shell event | TAURI (notifications) |
| `agent:get-status` | request | `agent.getStatus` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:get-runtime-snapshot` | request | `agent.getRuntimeSnapshot` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:get-peer-messages` | request | `agent.getPeerMessages` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:set-peer-messages` | request | `agent.setPeerMessages` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:list-peer-agents` | request | `agent.listPeerAgents` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:get-analytics` | request | `agent.getAnalytics` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `host:get-analytics` | request | `agent.getHostAnalytics` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:get-usage` | request | `agent.getUsage` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:list-models` | request | `agent.listModels` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:list` | request | `agent.listAgents` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:session-settings:read` | request | `agent.readAgentSessionSettings` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:session-settings:set` | request | `agent.setAgentSessionSetting` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:session-settings:reset` | request | `agent.resetAgentSessionSetting` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:list-installed-skills` | request | `agent.listInstalledSkills` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:list` | request | `agent.listChannels` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:read` | request | `agent.readChannel` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:command` | request | `agent.channelCommand` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:delete` | request | `agent.deleteChannel` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:delete-message` | request | `agent.deleteChannelMessage` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:set-image` | request | `agent.setChannelImage` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:set-people` | request | `agent.setChannelPeople` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:typing` | request | `agent.channelTyping` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:invites` | request | `agent.channelInvites` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:guests` | request | `agent.channelGuests` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:invitations` | request | `agent.channelInvitations` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:visiting` | request | `agent.channelVisitingAgents` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:server-guests` | request | `agent.serverGuests` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:guest-view` | request | `agent.chatGuestView` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:clear-context` | request | `agent.clearChannelContext` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:delete-history` | request | `agent.deleteChannelHistory` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:compact-context` | request | `agent.compactChannelContext` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:channels:compact-availability` | request | `agent.channelCompactAvailability` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:get-sidebar-layout` | request | `agent.getSidebarLayout` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:mutate-sidebar-layout` | request | `agent.mutateSidebarLayout` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:sidebar-pins:get` | request | `agent.getSidebarPins` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:sidebar-pins:set` | request | `agent.setSidebarPins` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:sidebar-pins:seed` | request | `agent.seedSidebarPins` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:sidebar-archive:get` | request | `agent.getSidebarArchive` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:sidebar-archive:set` | request | `agent.setSidebarArchive` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:sidebar-placements:get` | request | `agent.getSidebarPlacements` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:sidebar-placements:set` | request | `agent.setSidebarPlacements` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:hidden:list` | request | `agent.listHiddenAgents` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:hidden:set` | request | `agent.setAgentHidden` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:notification-levels:list` | request | `agent.listAgentNotificationLevels` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:notification-levels:set` | request | `agent.setAgentNotificationLevel` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:generate-profile` | request | `agent.generateProfile` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:save-profile` | request | `agent.saveProfile` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:ask-side-question` | request | `agent.askSideQuestion` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:draft-git-text` | request | `agent.draftGitText` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:save-skill-suggestion` | request | `agent.saveSkillSuggestion` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:create` | request | `agent.createAgent` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:duplicate` | request | `agent.duplicateAgent` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:update` | request | `agent.updateAgent` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:set-avatar` | request | `agent.setAvatar` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:delete` | request | `agent.deleteAgent` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:read-conversation` | request | `agent.readConversation` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:read-conversation-page` | request | `agent.readConversationPage` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:search-conversation-messages` | request | `agent.searchConversationMessages` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:open-message-link` | request | `agent.openMessageLink` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:paste-message-link` | request | `agent.pasteMessageLink` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:cancel-message-link` | request | `agent.cancelMessageLink` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:search-conversation-files` | request | `agent.searchConversationFiles` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:list-conversation-reads` | request | `agent.listConversationReads` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:mark-conversation-read` | request | `agent.markConversationRead` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:mark-conversation-unread` | request | `agent.markConversationUnread` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:send-message` | request | `agent.sendMessage` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:set-message-reaction` | request | `agent.setMessageReaction` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:delete-conversation-message` | request | `agent.deleteConversationMessage` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:read-chat-rewind` | request | `agent.readChatRewind` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:rewind-chat` | request | `agent.rewindChat` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:undo-chat-rewind` | request | `agent.undoChatRewind` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:withdraw-feedback` | request | `agent.withdrawFeedback` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:list-queue` | request | `agent.listQueue` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:list-active-queues` | request | `agent.listActiveQueues` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:list-waits` | request | `agent.listWaits` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:cancel-wait` | request | `agent.cancelWait` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:list-pinned-messages` | request | `agent.listPinnedMessages` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:set-message-pinned` | request | `agent.setMessagePinned` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:list` | request | `agent.listTasks` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:list-archived` | request | `agent.listArchivedTasks` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:read` | request | `agent.readTask` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:read-page` | request | `agent.readTaskPage` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:read-around` | request | `agent.readTaskAround` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:start` | request | `agent.startTask` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:run-queued-message` | request | `agent.runQueuedMessageAsTask` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:branch` | request | `agent.branchTask` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:stop` | request | `agent.stopTask` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:close` | request | `agent.closeTask` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:reopen` | request | `agent.reopenTask` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:rename` | request | `agent.renameTask` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:delete` | request | `agent.deleteTask` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:reads` | request | `agent.listTaskReads` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:mark-read` | request | `agent.markTaskRead` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:acknowledge-failed-turn` | request | `agent.acknowledgeFailedTurn` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:cancel-queued-message` | request | `agent.cancelQueuedMessage` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:steer-queued-message` | request | `agent.steerQueuedMessage` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:checker:list` | request | `agent.listCheckers` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:checker:start` | request | `agent.startChecker` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:checker:control` | request | `agent.controlChecker` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:goal:get` | request | `agent.getGoal` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:goal:set` | request | `agent.setGoal` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:goal:update` | request | `agent.updateGoal` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:goal:stop` | request | `agent.stopGoal` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:goal:clear` | request | `agent.clearGoal` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:edit-queued-message` | request | `agent.editQueuedMessage` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:update-queued-message` | request | `agent.updateQueuedMessage` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:reorder-queue` | request | `agent.reorderQueue` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:interrupt` | request | `agent.interrupt` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:stop-subagents` | request | `agent.stopSubagents` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:read-subagent-transcript` | request | `agent.readSubagentTranscript` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` (local server only) | TAURI |
| `agent:clear-context` | request | `agent.clearContext` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:delete-history` | request | `agent.deleteHistory` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:compact-context` | request | `agent.compactContext` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:tasks:compact-context` | request | `agent.compactTaskContext` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:respond-to-prompt` | request | `agent.respondToPrompt` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:respond-to-approval` | request | `agent.respondToApproval` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:read-pending-approval` | request | `agent.readPendingApproval` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:list-pending-prompts` | request | `agent.listPendingPrompts` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:respond-to-browser-secret` | request | `agent.respondToBrowserSecret` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:respond-to-browser-takeover` | request | `agent.respondToBrowserTakeover` | yes | `main/ipc/agent-handlers.ts` | core `channels/agent.rs` | TAURI |
| `agent:event` | event | `agent.scopedEvent` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `agent:get-memory-selection` | request | `agentMemories.getMemorySelection` | yes | `main/ipc/memory-handlers.ts` | core `channels/agent_memories.rs` | TAURI |
| `agent:set-memory-inclusion` | request | `agentMemories.setMemoryInclusion` | yes | `main/ipc/memory-handlers.ts` | core `channels/agent_memories.rs` | TAURI |
| `agent:list-memories` | request | `agentMemories.listMemories` | yes | `main/ipc/memory-handlers.ts` | core `channels/agent_memories.rs` | TAURI |
| `agent:create-memory` | request | `agentMemories.createMemory` | yes | `main/ipc/memory-handlers.ts` | core `channels/agent_memories.rs` | TAURI |
| `agent:update-memory` | request | `agentMemories.updateMemory` | yes | `main/ipc/memory-handlers.ts` | core `channels/agent_memories.rs` | TAURI |
| `agent:delete-memory` | request | `agentMemories.deleteMemory` | yes | `main/ipc/memory-handlers.ts` | core `channels/agent_memories.rs` | TAURI |
| `agent:clear-memories` | request | `agentMemories.clearMemories` | yes | `main/ipc/memory-handlers.ts` | core `channels/agent_memories.rs` | TAURI |
| `shared:list-tables` | request | `sharedTables.listTables` | yes | `main/ipc/shared-table-handlers.ts` | core `channels/shared_tables.rs` | TAURI |
| `shared:delete-table` | request | `sharedTables.deleteTable` | yes | `main/ipc/shared-table-handlers.ts` | core `channels/shared_tables.rs` | TAURI |
| `agent:list-routines` | request | `agentRoutines.listRoutines` | yes | `main/ipc/routine-handlers.ts` | core `channels/agent_routines.rs` | TAURI |
| `agent:create-routine` | request | `agentRoutines.createRoutine` | yes | `main/ipc/routine-handlers.ts` | core `channels/agent_routines.rs` | TAURI |
| `agent:update-routine` | request | `agentRoutines.updateRoutine` | yes | `main/ipc/routine-handlers.ts` | core `channels/agent_routines.rs` | TAURI |
| `agent:delete-routine` | request | `agentRoutines.deleteRoutine` | yes | `main/ipc/routine-handlers.ts` | core `channels/agent_routines.rs` | TAURI |
| `agent:test-routine` | request | `agentRoutines.testRoutine` | yes | `main/ipc/routine-handlers.ts` | core `channels/agent_routines.rs` | TAURI |
| `agent:list-routine-runs` | request | `agentRoutines.listRoutineRuns` | yes | `main/ipc/routine-handlers.ts` | core `channels/agent_routines.rs` | TAURI |
| `agent:automation-run-command` | request | `agentRoutines.automationRunCommand` | yes | `main/ipc/routine-handlers.ts` | core `channels/agent_routines.rs` | TAURI |
| `agent:routine-calendar` | request | `agentRoutines.routineCalendar` | yes | `main/ipc/routine-handlers.ts` | core `channels/agent_routines.rs` | TAURI |
| `agent:channel-memories:list` | request | `channelMemories.listChannelMemories` | yes | `main/ipc/channel-memory-handlers.ts` | core `channels/channel_memories.rs` | TAURI |
| `agent:channel-memories:create` | request | `channelMemories.createChannelMemory` | yes | `main/ipc/channel-memory-handlers.ts` | core `channels/channel_memories.rs` | TAURI |
| `agent:channel-memories:update` | request | `channelMemories.updateChannelMemory` | yes | `main/ipc/channel-memory-handlers.ts` | core `channels/channel_memories.rs` | TAURI |
| `agent:channel-memories:delete` | request | `channelMemories.deleteChannelMemory` | yes | `main/ipc/channel-memory-handlers.ts` | core `channels/channel_memories.rs` | TAURI |
| `agent:channel-memories:clear` | request | `channelMemories.clearChannelMemories` | yes | `main/ipc/channel-memory-handlers.ts` | core `channels/channel_memories.rs` | TAURI |
| `agent:channel-folders:list` | request | `channelFolders.listChannelFolders` | yes | `main/ipc/channel-folder-handlers.ts` | core `channels/channel_folders.rs` | TAURI |
| `agent:channel-folders:choose` | request | `channelFolders.chooseChannelFolder` |  | `main/ipc/channel-folder-handlers.ts` | core `channels/channel_folders.rs` | TAURI |
| `agent:channel-folders:add` | request | `channelFolders.addChannelFolder` | yes | `main/ipc/channel-folder-handlers.ts` | core `channels/channel_folders.rs` | TAURI |
| `agent:channel-folders:remove` | request | `channelFolders.removeChannelFolder` | yes | `main/ipc/channel-folder-handlers.ts` | core `channels/channel_folders.rs` | TAURI |
| `agent:channel-folders:browse` | request | `channelFolders.browseChannelFolders` | yes | `main/ipc/channel-folder-handlers.ts` | core `channels/channel_folders.rs` | TAURI |
| `agent:channel-routines:list` | request | `channelRoutines.listChannelRoutines` | yes | `main/ipc/channel-routine-handlers.ts` | core `channels/channel_routines.rs` | TAURI |
| `agent:channel-routines:create` | request | `channelRoutines.createChannelRoutine` | yes | `main/ipc/channel-routine-handlers.ts` | core `channels/channel_routines.rs` | TAURI |
| `agent:channel-routines:update` | request | `channelRoutines.updateChannelRoutine` | yes | `main/ipc/channel-routine-handlers.ts` | core `channels/channel_routines.rs` | TAURI |
| `agent:channel-routines:delete` | request | `channelRoutines.deleteChannelRoutine` | yes | `main/ipc/channel-routine-handlers.ts` | core `channels/channel_routines.rs` | TAURI |
| `agent:channel-routines:test` | request | `channelRoutines.testChannelRoutine` | yes | `main/ipc/channel-routine-handlers.ts` | core `channels/channel_routines.rs` | TAURI |
| `agent:channel-routines:runs` | request | `channelRoutines.listChannelRoutineRuns` | yes | `main/ipc/channel-routine-handlers.ts` | core `channels/channel_routines.rs` | TAURI |
| `workflows:list` | request | `workflows.list` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:get` | request | `workflows.get` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:create` | request | `workflows.create` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:rename` | request | `workflows.rename` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:setPaused` | request | `workflows.setPaused` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:export-file` | request | `workflows.exportFile` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:delete` | request | `workflows.delete` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:save-graph` | request | `workflows.saveGraph` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:versions` | request | `workflows.versions` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:version-graph` | request | `workflows.versionGraph` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:restore-version` | request | `workflows.restoreVersion` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:start-run` | request | `workflows.startRun` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:run-step` | request | `workflows.runStep` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:stop-step` | request | `workflows.stopStep` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:stop-run` | request | `workflows.stopRun` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:retry-step` | request | `workflows.retryStep` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:decide` | request | `workflows.decide` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:runs` | request | `workflows.runs` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:run` | request | `workflows.run` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:step-settings` | request | `workflows.stepSettings` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:rotate-webhook-secret` | request | `workflows.rotateWebhookSecret` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:github-catalog` | request | `workflows.githubCatalog` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:github-options` | request | `workflows.githubOptions` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:github-history` | request | `workflows.githubHistory` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:github-run-last-event` | request | `workflows.githubRunLastEvent` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:keep-picture` | request | `workflows.keepPicture` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:media-providers` | request | `workflows.mediaProviders` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:media-credits` | request | `workflows.mediaCredits` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:media-catalog` | request | `workflows.mediaCatalog` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:media-price` | request | `workflows.mediaPrice` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:folders` | request | `workflows.folders` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `workflows:folder-action` | request | `workflows.folderAction` | yes | `main/ipc/workflow-handlers.ts` | core `channels/workflows.rs` | TAURI |
| `crm:overview` | request | `crm.overview` | yes | `main/ipc/crm-handlers.ts` | core `channels/crm.rs` | TAURI |
| `crm:customers` | request | `crm.customers` | yes | `main/ipc/crm-handlers.ts` | core `channels/crm.rs` | TAURI |
| `crm:payments` | request | `crm.payments` | yes | `main/ipc/crm-handlers.ts` | core `channels/crm.rs` | TAURI |
| `crm:activity` | request | `crm.activity` | yes | `main/ipc/crm-handlers.ts` | core `channels/crm.rs` | TAURI |
| `crm:apply` | request | `crm.apply` | yes | `main/ipc/crm-handlers.ts` | core `channels/crm.rs` | TAURI |
| `crm:source-connect` | request | `crm.sourceConnect` | yes | `main/ipc/crm-handlers.ts` | core `channels/crm.rs` | TAURI |
| `crm:source-disconnect` | request | `crm.sourceDisconnect` | yes | `main/ipc/crm-handlers.ts` | core `channels/crm.rs` | TAURI |
| `crm:source-sync` | request | `crm.sourceSync` | yes | `main/ipc/crm-handlers.ts` | core `channels/crm.rs` | TAURI |
| `crm:settings` | request | `crm.settings` | yes | `main/ipc/crm-handlers.ts` | core `channels/crm.rs` | TAURI |
| `crm:set-settings` | request | `crm.setSettings` | yes | `main/ipc/crm-handlers.ts` | core `channels/crm.rs` | TAURI |
| `projects:list` | request | `projects.list` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:get` | request | `projects.get` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:create` | request | `projects.create` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:update` | request | `projects.update` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:set-provider-use` | request | `projects.setProviderUse` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:archive` | request | `projects.archive` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:restore` | request | `projects.restore` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:delete` | request | `projects.delete` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:choose-folder` | request | `projects.chooseFolder` |  | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:add-folder` | request | `projects.addFolder` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:remove-folder` | request | `projects.removeFolder` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:create-agent` | request | `projects.createAgent` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:update-agent` | request | `projects.updateAgent` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:add-agent` | request | `projects.addAgent` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:set-agent-workspace` | request | `projects.setAgentWorkspace` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:remove-agent` | request | `projects.removeAgent` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:list-chats` | request | `projects.listChats` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:get-chat` | request | `projects.getChat` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:search-chats` | request | `projects.searchChats` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:start-chat` | request | `projects.startChat` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:set-chat-archived` | request | `projects.setChatArchived` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:set-chat-pinned` | request | `projects.setChatPinned` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:set-chat-runtime` | request | `projects.setChatRuntime` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:list-activity` | request | `projects.listActivity` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:get-sharing` | request | `projects.getSharing` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:set-sharing` | request | `projects.setSharing` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:list-share-chats` | request | `projects.listShareChats` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:leave` | request | `projects.leave` | yes | `main/ipc/project-handlers.ts` | core `channels/projects.rs` | TAURI |
| `projects:changed` | event | `projects.changed` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `projects:chats-changed` | event | `projects.chatsChanged` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `projects:activity-changed` | event | `projects.activityChanged` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `projects:sharing-changed` | event | `projects.sharingChanged` |  | `main/ipc/project-handlers.ts`, `main/renderer-forwarders.ts` | core event | TAURI |
| `routine-results:options` | request | `routineResults.options` | yes | `main/ipc/routine-result-handlers.ts` | core `channels/routine_results.rs` | TAURI |
| `routine-results:destination` | request | `routineResults.destination` | yes | `main/ipc/routine-result-handlers.ts` | core `channels/routine_results.rs` | TAURI |
| `routine-results:set-destination` | request | `routineResults.setDestination` | yes | `main/ipc/routine-result-handlers.ts` | core `channels/routine_results.rs` | TAURI |
| `routine-results:deliveries` | request | `routineResults.deliveries` |  | `main/ipc/routine-result-handlers.ts` | core `channels/routine_results.rs` | TAURI |
| `routine-results:resend` | request | `routineResults.resend` |  | `main/ipc/routine-result-handlers.ts` | core `channels/routine_results.rs` | TAURI |
| `agent:import-attachment-data` | request | `agentAttachments.importAttachmentData` | yes | `main/ipc/attachment-handlers.ts` | core `channels/agent_attachments.rs` | TAURI |
| `agent:choose-attachments` | request | `agentAttachments.chooseAttachments` | yes | `main/ipc/attachment-handlers.ts` | core `channels/agent_attachments.rs` | TAURI |
| `agent:discard-draft-attachment` | request | `agentAttachments.discardDraftAttachment` | yes | `main/ipc/attachment-handlers.ts` | core `channels/agent_attachments.rs` | TAURI |
| `agent:download-attachments` | request | `agentAttachments.downloadAttachments` | yes | `main/ipc/attachment-handlers.ts` | core `channels/agent_attachments.rs` | TAURI |
| `agent:open-attachment` | request | `agentAttachments.openAttachment` | yes | `main/ipc/attachment-handlers.ts` | core `channels/agent_attachments.rs` | TAURI |
| `agent:stop-attachment-download` | request | `agentAttachments.stopAttachmentDownload` | yes | `main/ipc/attachment-handlers.ts` | core `channels/agent_attachments.rs` | TAURI |
| `agent:attachment-download` | event | `agentAttachments.attachmentDownload` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `agent:open-shared-file` | request | `agentAttachments.openSharedFile` | yes | `main/ipc/attachment-handlers.ts` | core `channels/agent_attachments.rs` | TAURI |
| `agent:open-workspace-file` | request | `agentAttachments.openWorkspaceFile` | yes | `main/ipc/attachment-handlers.ts` | core `channels/agent_attachments.rs` | TAURI |
| `agent:preview-shared-file` | request | `agentAttachments.previewSharedFile` | yes | `main/ipc/attachment-handlers.ts` | core `channels/agent_attachments.rs` | TAURI |
| `agent:preview-workspace-file` | request | `agentAttachments.previewWorkspaceFile` | yes | `main/ipc/attachment-handlers.ts` | core `channels/agent_attachments.rs` | TAURI |
| `agent:release-file-preview` | request | `agentAttachments.releaseFilePreview` |  | `main/ipc/attachment-handlers.ts` | core `channels/agent_attachments.rs` | TAURI |
| `agent:add-preview-page` | request | `agentAttachments.addPreviewPage` |  | `main/ipc/attachment-handlers.ts` | core `channels/agent_attachments.rs` | TAURI |
| `agent:list-workspace-directory` | request | `agentAttachments.listWorkspaceDirectory` | yes | `main/ipc/attachment-handlers.ts` | core `channels/agent_attachments.rs` | TAURI |
| `agent:folders:list` | request | `agentFolders.listAgentFolders` | yes | `main/ipc/agent-folder-handlers.ts` | core `channels/agent_folders.rs` | TAURI |
| `agent:folders:choose` | request | `agentFolders.chooseAgentFolder` |  | `main/ipc/agent-folder-handlers.ts` | core `channels/agent_folders.rs` | TAURI |
| `agent:folders:add` | request | `agentFolders.addAgentFolder` | yes | `main/ipc/agent-folder-handlers.ts` | core `channels/agent_folders.rs` | TAURI |
| `agent:folders:remove` | request | `agentFolders.removeAgentFolder` | yes | `main/ipc/agent-folder-handlers.ts` | core `channels/agent_folders.rs` | TAURI |
| `agent:folders:exclusions:choose` | request | `agentFolders.chooseAgentExclusion` |  | `main/ipc/agent-folder-handlers.ts` | core `channels/agent_folders.rs` | TAURI |
| `agent:folders:exclusions:add` | request | `agentFolders.addAgentExclusion` | yes | `main/ipc/agent-folder-handlers.ts` | core `channels/agent_folders.rs` | TAURI |
| `agent:folders:exclusions:remove` | request | `agentFolders.removeAgentExclusion` | yes | `main/ipc/agent-folder-handlers.ts` | core `channels/agent_folders.rs` | TAURI |
| `agent:folders:browse` | request | `agentFolders.browseAgentFolders` | yes | `main/ipc/agent-folder-handlers.ts` | core `channels/agent_folders.rs` | TAURI |
| `agent:folders:create` | request | `agentFolders.createHostFolder` | yes | `main/ipc/agent-folder-handlers.ts` | core `channels/agent_folders.rs` | TAURI |
| `agent:instructions:read` | request | `agentInstructions.readAgentInstructions` | yes | `main/ipc/agent-instructions-handlers.ts` | core `channels/agent_instructions.rs` | TAURI |
| `agent:instructions:save` | request | `agentInstructions.saveAgentInstructions` | yes | `main/ipc/agent-instructions-handlers.ts` | core `channels/agent_instructions.rs` | TAURI |
| `agent:instructions:reveal` | request | `agentInstructions.revealAgentInstructions` |  | `main/ipc/agent-instructions-handlers.ts` | core `channels/agent_instructions.rs` | TAURI |
| `agent:import-attachments` | request | `attachmentImports.importAttachments` | yes | `main/ipc/attachment-handlers.ts` | core `channels/attachment_imports.rs` | TAURI |
| `agent:attachment-import-progress` | event | `attachmentImports.importProgress` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `browser:open` | request | `browser.open` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:activate` | request | `browser.activate` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:navigate` | request | `browser.navigate` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:reload` | request | `browser.reload` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:stop` | request | `browser.stop` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:close` | request | `browser.close` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:take-control` | request | `browser.takeControl` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:release-control` | request | `browser.releaseControl` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:answer-permission` | request | `browser.answerPermission` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:teach-start` | request | `browser.startTeach` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:teach-stop` | request | `browser.stopTeach` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:list-tabs` | request | `browser.listTabs` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:get-display-state` | request | `browser.getDisplayState` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:get-control-state` | request | `browser.getControlState` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:capture-preview` | request | `browser.capturePreview` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:set-visible` | request | `browser.setVisible` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:start-live-view` | request | `browser.startLiveView` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:stop-live-view` | request | `browser.stopLiveView` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:live-view-event` | event | `browser.liveViewEvent` |  | `main/application-services.ts` | shell event | TAURI |
| `browser:display-state-event` | event | `browser.displayState` |  | `main/renderer-forwarders.ts` | shell event | TAURI |
| `browser:picture-in-picture-open` | request | `browser.openPictureInPicture` |  | `main/ipc/browser-handlers.ts` | shell `overlays/` | TAURI |
| `browser:picture-in-picture-close` | request | `browser.closePictureInPicture` |  | `main/ipc/browser-handlers.ts` | shell `overlays/` | TAURI |
| `browser:picture-in-picture-dock` | request | `browser.dockPictureInPicture` |  | `main/ipc/browser-handlers.ts` | shell `overlays/` | TAURI |
| `browser:picture-in-picture-hide` | request | `browser.hidePictureInPicture` |  | `main/ipc/browser-handlers.ts` | shell `overlays/` | TAURI |
| `browser:picture-in-picture-event` | event | `browser.pictureInPictureEvent` |  | `main/application-services.ts` | shell `overlays/` event | TAURI |
| `browser:window-open` | request | `browser.openWindow` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:window-close` | request | `browser.closeWindow` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:window-focus` | request | `browser.focusWindow` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:window-dock` | request | `browser.dockWindow` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:window-model-publish` | request | `browser.publishWindowModel` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:window-model-get` | request | `browser.getWindowModel` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:window-action` | request | `browser.sendWindowAction` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:window-model-event` | event | `browser.windowModel` |  | `main/application-services.ts` | shell event | TAURI |
| `browser:window-event` | event | `browser.windowEvent` |  | `main/application-services.ts` | shell event | TAURI |
| `browser:local-sign-in-open` | request | `browser.openLocalSignIn` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:local-sign-in-finish` | request | `browser.finishLocalSignIn` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:http-sign-in-answer` | request | `browser.answerHttpSignIn` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:send-live-view-input` | request | `browserInput.sendLiveViewInput` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `browser:drop-live-view-files` | request | `browserInput.dropLiveViewFiles` |  | `main/ipc/browser-handlers.ts` | shell `browser.rs` | TAURI |
| `app:grant-file` | request | `fileGrants.grantFile` |  | `main/file-grants.ts` | shell `drops.rs` | TAURI |
| `servers:list` | request | `servers.list` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:list-problem` | request | `servers.listProblem` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:select` | request | `servers.select` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:reorder` | request | `servers.reorder` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:set-muted` | request | `servers.setMuted` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:set-hidden` | request | `servers.setHidden` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:set-usage-handoff` | request | `servers.setUsageHandoff` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:set-notification-level` | request | `servers.setNotificationLevel` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:join` | request | `servers.join` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:preview-invite` | request | `servers.previewInvite` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:take-pending-invite` | request | `servers.takePendingInvite` |  | `main/ipc/team-handlers.ts` | shell `features/` | TAURI |
| `servers:login` | request | `servers.login` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:retry-connection` | request | `servers.retryConnection` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:remove` | request | `servers.remove` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:get-presence` | request | `servers.getPresence` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:get-presence-for` | request | `servers.getPresenceFor` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:refresh-identity` | request | `servers.refreshIdentity` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:list-members` | request | `servers.listMembers` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:list-people` | request | `servers.listPeople` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:update-member` | request | `servers.updateMember` | yes | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:remove-member` | request | `servers.removeMember` | yes | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:list-invites` | request | `servers.listInvites` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:revoke-invite` | request | `servers.revokeInvite` | yes | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:create-invite` | request | `servers.createInvite` | yes | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:get-owner-transfer` | request | `servers.getOwnerTransfer` | yes | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:start-owner-transfer` | request | `servers.startOwnerTransfer` | yes | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:cancel-owner-transfer` | request | `servers.cancelOwnerTransfer` | yes | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:set-typing` | request | `servers.setTyping` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:presence` | event | `servers.scopedPresence` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `servers:list-direct-threads` | request | `servers.listDirectThreads` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:read-direct-conversation` | request | `servers.readDirectConversation` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:read-direct-conversation-page` | request | `servers.readDirectConversationPage` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:send-direct-message` | request | `servers.sendDirectMessage` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:mark-direct-read` | request | `servers.markDirectRead` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:set-direct-typing` | request | `servers.setDirectTyping` |  | `main/ipc/team-handlers.ts` | core `channels/servers.rs` | TAURI |
| `servers:direct-message` | event | `servers.scopedDirectMessage` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `servers:direct-typing` | event | `servers.scopedDirectTyping` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `servers:event` | event | `servers.event` |  | `main/main-window.ts`, `main/renderer-forwarders.ts` | core event | TAURI |
| `servers:invite` | event | `servers.invite` |  | `main/index.ts` | shell event | TAURI (deep links) |
| `agent:admin:get-host-settings` | request | `agentAdmin.getAgentHostSettings` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:update-host-settings` | request | `agentAdmin.updateAgentHostSettings` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:get-backup-models` | request | `agentAdmin.getAgentBackupModels` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:update-backup-models` | request | `agentAdmin.updateAgentBackupModels` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:get-new-chat` | request | `agentAdmin.getAgentNewChat` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:update-new-chat` | request | `agentAdmin.updateAgentNewChat` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:preview-template` | request | `agentAdmin.previewAgentTemplate` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:publish-template` | request | `agentAdmin.publishAgentTemplate` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:unpublish-template` | request | `agentAdmin.unpublishAgentTemplate` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:get-plan-card` | request | `agentAdmin.getAgentPlanCard` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:update-plan-card` | request | `agentAdmin.updateAgentPlanCard` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:get-builtin-memory` | request | `agentAdmin.getAgentBuiltinMemory` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:update-builtin-memory` | request | `agentAdmin.updateAgentBuiltinMemory` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:get-fast-mode` | request | `agentAdmin.getAgentFastMode` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:update-fast-mode` | request | `agentAdmin.updateAgentFastMode` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:list-browser-profiles` | request | `agentAdmin.listBrowserProfiles` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:create-browser-profile` | request | `agentAdmin.createBrowserProfile` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:edit-browser-profile` | request | `agentAdmin.updateBrowserProfile` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:clear-browser-data` | request | `agentAdmin.clearBrowserData` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:delete-browser-profile` | request | `agentAdmin.deleteBrowserProfile` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:get-browser-profile` | request | `agentAdmin.getAgentBrowserProfile` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:update-browser-profile` | request | `agentAdmin.updateAgentBrowserProfile` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:get-agent-defaults` | request | `agentAdmin.getAgentDefaultsOverview` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:update-agent-defaults` | request | `agentAdmin.updateAgentDefaultsOverview` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:set-agent-default-choice` | request | `agentAdmin.setAgentDefaultChoice` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:list-browser-proxies` | request | `agentAdmin.listBrowserProxies` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:save-browser-proxy` | request | `agentAdmin.saveBrowserProxy` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:delete-browser-proxy` | request | `agentAdmin.deleteBrowserProxy` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:set-browser-profile-proxy` | request | `agentAdmin.setBrowserProfileProxy` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:get-browser-computer-sharing` | request | `agentAdmin.getBrowserComputerSharing` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:set-browser-computer-sharing` | request | `agentAdmin.setBrowserComputerSharing` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:list-browser-tab-profiles` | request | `agentAdmin.listBrowserTabProfiles` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:get-settings` | request | `agentAdmin.getAgentAdminSettings` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:update-settings` | request | `agentAdmin.updateAgentAdminSettings` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:list-skills` | request | `agentAdmin.listAgentSkills` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:install-skill` | request | `agentAdmin.installAgentSkill` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:uninstall-skill` | request | `agentAdmin.uninstallAgentSkill` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:set-skill-enabled` | request | `agentAdmin.setAgentSkillEnabled` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:read-github-skills` | request | `agentAdmin.readGithubSkills` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:add-marketplace-agent` | request | `agentAdmin.addMarketplaceAgent` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `agent:admin:add-template-agent` | request | `agentAdmin.addTemplateAgent` | yes | `main/ipc/agent-admin-handlers.ts` | core `channels/agent_admin.rs` | TAURI |
| `servers:mcp:list` | request | `mcpServers.listMcpServers` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:save` | request | `mcpServers.saveMcpServer` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:remove` | request | `mcpServers.removeMcpServer` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:set-enabled` | request | `mcpServers.setMcpServerEnabled` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:test` | request | `mcpServers.testMcpServer` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:sign-in` | request | `mcpServers.signInMcpServer` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:sign-in-page` | request | `mcpServers.mcpSignInPage` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:sign-in-relay` | request | `mcpServers.mcpSignInRelay` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:open-sign-in-relay` | request | `mcpServers.openMcpSignInRelay` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:complete-sign-in-relay` | request | `mcpServers.completeMcpSignInRelay` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:cancel-sign-in` | request | `mcpServers.cancelMcpSignIn` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:copy-sign-in-link` | request | `mcpServers.copyMcpSignInLink` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:sign-out` | request | `mcpServers.signOutMcpServer` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:list-sign-ins` | request | `mcpServers.listMcpSignIns` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:sign-in-app` | request | `mcpServers.mcpSignInApp` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:save-sign-in-app` | request | `mcpServers.saveMcpSignInApp` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:remove-sign-in-app` | request | `mcpServers.removeMcpSignInApp` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:get-access` | request | `mcpServers.getMcpAccess` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:set-access` | request | `mcpServers.setMcpAccess` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` | TAURI |
| `servers:mcp:claude-list` | request | `mcpServers.listClaudeMcpServers` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` (local server only) | TAURI |
| `servers:mcp:claude-set-enabled` | request | `mcpServers.setClaudeMcpServerEnabled` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` (local server only) | TAURI |
| `servers:mcp:claude-import` | request | `mcpServers.importClaudeMcpServer` | yes | `main/ipc/mcp-server-handlers.ts` | core `channels/mcp_servers.rs` (local server only) | TAURI |
| `storage:get-usage` | request | `storage.getUsage` | yes | `main/ipc/storage-handlers.ts` | core `channels/storage.rs` | TAURI |
| `storage:get-disk` | request | `storage.getDisk` | yes | `main/ipc/storage-handlers.ts` | core `channels/storage.rs` | TAURI |
| `storage:get-machine-metrics` | request | `storage.getMachineMetrics` | yes | `main/ipc/storage-handlers.ts` | shell `routes.rs` | TAURI |
| `storage:get-machine-load` | request | `storage.getMachineLoad` | yes | `main/ipc/storage-handlers.ts` | shell `routes.rs` | TAURI |
| `storage:get-computer-usage` | request | `storage.getComputerUsage` | yes | `main/ipc/storage-handlers.ts` | core `channels/storage.rs` | TAURI |
| `storage:delete-file` | request | `storage.deleteFile` | yes | `main/ipc/storage-handlers.ts` | core `channels/storage.rs` | TAURI |
| `storage:clear` | request | `storage.clear` | yes | `main/ipc/storage-handlers.ts` | core `channels/storage.rs` | TAURI |
| `storage:open-file` | request | `storage.openFile` | yes | `main/ipc/storage-handlers.ts` | core `channels/storage.rs` | TAURI |
| `storage:open-location` | request | `storage.openLocation` |  | `main/ipc/storage-handlers.ts` | core `channels/storage.rs` | TAURI |
| `storage:get-library-folders` | request | `storage.getLibraryFolders` | yes | `main/ipc/storage-handlers.ts` | core `channels/storage.rs` | TAURI |
| `storage:change-library-folders` | request | `storage.changeLibraryFolders` | yes | `main/ipc/storage-handlers.ts` | core `channels/storage.rs` | TAURI |
| `storage:get-removable-runtimes` | request | `storage.getRemovableRuntimes` |  | `main/ipc/storage-handlers.ts` | core `channels/storage.rs` | TAURI |
| `storage:remove-removable-runtimes` | request | `storage.removeRemovableRuntimes` |  | `main/ipc/storage-handlers.ts` | core `channels/storage.rs` | TAURI |
| `agent-import:choose` | request | `agentImport.choose` | yes | `main/ipc/agent-import-handlers.ts` | core `channels/agent_import.rs` | TAURI |
| `agent-import:apply` | request | `agentImport.apply` | yes | `main/ipc/agent-import-handlers.ts` | core `channels/agent_import.rs` | TAURI |
| `agent-import:discard` | request | `agentImport.discard` | yes | `main/ipc/agent-import-handlers.ts` | core `channels/agent_import.rs` | TAURI |
| `agent-import:read-skill` | request | `agentImport.readSkill` |  | `main/ipc/agent-import-handlers.ts` | core `channels/agent_import.rs` | TAURI |
| `agent-import:save-skill` | request | `agentImport.saveSkill` |  | `main/ipc/agent-import-handlers.ts` | core `channels/agent_import.rs` | TAURI |
| `agent-import:read-hermes` | request | `agentImport.readHermes` | yes | `main/ipc/agent-import-handlers.ts` | core `channels/agent_import.rs` | TAURI |
| `agent-import:choose-hermes` | request | `agentImport.chooseHermes` |  | `main/ipc/agent-import-handlers.ts` | core `channels/agent_import.rs` | TAURI |
| `agent-import:apply-hermes` | request | `agentImport.applyHermes` | yes | `main/ipc/agent-import-handlers.ts` | core `channels/agent_import.rs` | TAURI |
| `agent-import:discard-hermes` | request | `agentImport.discardHermes` | yes | `main/ipc/agent-import-handlers.ts` | core `channels/agent_import.rs` | TAURI |
| `instance-transfer:summary` | request | `instanceTransfer.summary` | yes | `main/ipc/instance-transfer-handlers.ts` | core `channels/instance_transfer.rs` | TAURI |
| `instance-transfer:export` | request | `instanceTransfer.export` | yes | `main/ipc/instance-transfer-handlers.ts` | core `channels/instance_transfer.rs` | TAURI |
| `instance-transfer:show-export` | request | `instanceTransfer.showExport` |  | `main/ipc/instance-transfer-handlers.ts` | core `channels/instance_transfer.rs` | TAURI |
| `instance-transfer:choose` | request | `instanceTransfer.choose` | yes | `main/ipc/instance-transfer-handlers.ts` | core `channels/instance_transfer.rs` | TAURI |
| `instance-transfer:apply` | request | `instanceTransfer.apply` | yes | `main/ipc/instance-transfer-handlers.ts` | core `channels/instance_transfer.rs` | TAURI |
| `instance-transfer:discard` | request | `instanceTransfer.discard` | yes | `main/ipc/instance-transfer-handlers.ts` | core `channels/instance_transfer.rs` | TAURI |
| `instance-transfer:copy` | request | `instanceTransfer.copy` | yes | `main/ipc/instance-transfer-handlers.ts` | core `channels/instance_transfer.rs` | TAURI |
| `instance-transfer:upload-progress` | event | `instanceTransfer.uploadProgress` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `plugins:take-pending-listing` | request | `plugins.takePendingListing` |  | `main/ipc/plugin-handlers.ts` | shell `features/` | TAURI (deep links) |
| `plugins:open-listing` | event | `plugins.openListing` |  | `main/index.ts` | shell event | TAURI (deep links) |
| `marketplace:take-pending-listing` | request | `marketplace.takePendingListing` |  | `main/ipc/marketplace-link-handlers.ts` | shell `features/` | TAURI (deep links) |
| `marketplace:open-listing` | event | `marketplace.openListing` |  | `main/index.ts` | shell event | TAURI (deep links) |
| `host:get-status` | request | `host.getStatus` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:configure` | request | `host.configure` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:update-identity` | request | `host.updateIdentity` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:rotate-identity-key` | request | `host.rotateIdentityKey` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:get-presence` | request | `host.getPresence` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:start` | request | `host.start` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:stop` | request | `host.stop` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:recheck-screen-recording` | request | `host.recheckScreenRecording` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:list-members` | request | `host.listMembers` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:create-invite` | request | `host.createInvite` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:list-invites` | request | `host.listInvites` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:revoke-invite` | request | `host.revokeInvite` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:update-member` | request | `host.updateMember` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:remove-member` | request | `host.removeMember` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:list-sessions` | request | `host.listSessions` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:revoke-session` | request | `host.revokeSession` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:get-remote-control-policy` | request | `host.getRemoteControlPolicy` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:set-remote-control-policy` | request | `host.setRemoteControlPolicy` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:stop-remote-control` | request | `host.stopRemoteControl` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:get-locked-screen-access` | request | `host.getLockedScreenAccess` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:set-locked-screen-access` | request | `host.setLockedScreenAccess` |  | `main/ipc/team-handlers.ts` | core `channels/host.rs` | TAURI |
| `host:get-login-window-access` | request | `host.getLoginWindowAccess` |  | `main/ipc/team-handlers.ts` | - (target: team (`TeamHost`)) | SHELL-FEAT (the login window helper of macOS) |
| `host:set-login-window-access` | request | `host.setLoginWindowAccess` |  | `main/ipc/team-handlers.ts` | - (target: team (`TeamHost`)) | SHELL-FEAT (the login window helper of macOS) |
| `host:event` | event | `host.event` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `events:get-status` | request | `events.getStatus` | yes | `main/ipc/events-handlers.ts` | core `channels/events.rs` | TAURI |
| `events:list-routines` | request | `events.listRoutines` | yes | `main/ipc/events-handlers.ts` | core `channels/events.rs` | TAURI |
| `events:save-routine` | request | `events.saveRoutine` | yes | `main/ipc/events-handlers.ts` | core `channels/events.rs` | TAURI |
| `events:delete-routine` | request | `events.deleteRoutine` | yes | `main/ipc/events-handlers.ts` | core `channels/events.rs` | TAURI |
| `events:test-routine` | request | `events.testRoutine` | yes | `main/ipc/events-handlers.ts` | core `channels/events.rs` | TAURI |
| `events:rotate-secret` | request | `events.rotateSecret` | yes | `main/ipc/events-handlers.ts` | core `channels/events.rs` | TAURI |
| `events:set-secret` | request | `events.setSecret` | yes | `main/ipc/events-handlers.ts` | core `channels/events.rs` | TAURI |
| `events:give-secret-to-agent` | request | `events.giveSecretToAgent` | yes | `main/ipc/events-handlers.ts` | core `channels/events.rs` | TAURI |
| `events:send-test-event` | request | `events.sendTestEvent` | yes | `main/ipc/events-handlers.ts` | core `channels/events.rs` | TAURI |
| `events:list-activity` | request | `events.listActivity` | yes | `main/ipc/events-handlers.ts` | core `channels/events.rs` | TAURI |
| `events:list-routine-runs` | request | `events.listRoutineRuns` | yes | `main/ipc/events-handlers.ts` | core `channels/events.rs` | TAURI |
| `remote-desktop:check-setup` | request | `remoteDesktop.checkSetup` |  | `main/ipc/team-handlers.ts` | core `channels/remote_desktop.rs` | TAURI |
| `remote-desktop:open-setup` | request | `remoteDesktop.openSetup` |  | `main/ipc/team-handlers.ts` | core `channels/remote_desktop.rs` | TAURI |
| `remote-desktop:test` | request | `remoteDesktop.test` |  | `main/ipc/team-handlers.ts` | core `channels/remote_desktop.rs` | TAURI |
| `remote-desktop:list` | request | `remoteDesktop.list` |  | `main/ipc/team-handlers.ts` | core `channels/remote_desktop.rs` | TAURI |
| `remote-desktop:connect` | request | `remoteDesktop.connect` |  | `main/ipc/team-handlers.ts` | core `channels/remote_desktop.rs` | TAURI |
| `remote-desktop:select-display` | request | `remoteDesktop.selectDisplay` |  | `main/ipc/team-handlers.ts` | core `channels/remote_desktop.rs` | TAURI |
| `remote-desktop:disconnect` | request | `remoteDesktop.disconnect` |  | `main/ipc/team-handlers.ts` | core `channels/remote_desktop.rs` | TAURI |
| `remote-desktop:get-locked-access` | request | `remoteDesktop.getLockedAccess` |  | `main/ipc/team-handlers.ts` | core `channels/remote_desktop.rs` | TAURI |
| `remote-desktop:set-locked-access` | request | `remoteDesktop.setLockedAccess` |  | `main/ipc/team-handlers.ts` | core `channels/remote_desktop.rs` | TAURI |
| `remote-desktop:event` | event | `remoteDesktop.event` |  | `main/renderer-forwarders.ts` | core event | TAURI |
| `explorer:roots` | request | `explorer.roots` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:list` | request | `explorer.list` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:stat` | request | `explorer.stat` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:read` | request | `explorer.read` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:write` | request | `explorer.write` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:create` | request | `explorer.create` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:rename` | request | `explorer.rename` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:trash` | request | `explorer.trash` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:reveal` | request | `explorer.reveal` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:watch` | request | `explorer.watch` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:unwatch` | request | `explorer.unwatch` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:changed` | event | `explorer.changed` |  | `main/ipc/explorer-handlers.ts` | core event | TAURI |
| `explorer:git-status` | request | `explorer.gitStatus` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:git-log` | request | `explorer.gitLog` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:git-commit-files` | request | `explorer.gitCommitFiles` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:git-diff` | request | `explorer.gitDiff` | yes | `main/ipc/explorer-handlers.ts` | core renderer method | TAURI |
| `explorer:checkpoints` | request | `explorer.listCheckpoints` | yes | `main/ipc/explorer-handlers.ts` | core renderer method (local server only) | TAURI |
| `explorer:checkpoint-restore` | request | `explorer.restoreCheckpoint` | yes | `main/ipc/explorer-handlers.ts` | core renderer method (local server only) | TAURI |
| `explorer:git-action-plan` | request | `explorer.gitActionPlan` | yes | `main/ipc/explorer-handlers.ts` | core renderer method (local server only) | TAURI |
| `explorer:git-action-run` | request | `explorer.gitActionRun` | yes | `main/ipc/explorer-handlers.ts` | core renderer method (local server only) | TAURI |
| `replies:get-rule` | request | `replies.getRule` | yes | `main/ipc/reply-handlers.ts` | core `channels/replies.rs` | TAURI |
| `replies:set-rule` | request | `replies.setRule` | yes | `main/ipc/reply-handlers.ts` | core `channels/replies.rs` | TAURI |
| `replies:get-working-style` | request | `replies.getWorkingStyle` | yes | `main/ipc/reply-handlers.ts` | core `channels/replies.rs` | TAURI |
| `replies:set-working-style` | request | `replies.setWorkingStyle` | yes | `main/ipc/reply-handlers.ts` | core `channels/replies.rs` | TAURI |
| `replies:get-thread-opening` | request | `replies.getThreadOpening` | yes | `main/ipc/reply-handlers.ts` | core `channels/replies.rs` | TAURI |
| `replies:set-thread-opening` | request | `replies.setThreadOpening` | yes | `main/ipc/reply-handlers.ts` | core `channels/replies.rs` | TAURI |
| `replies:read-turn-steps` | request | `replies.readTurnSteps` | yes | `main/ipc/reply-handlers.ts` | core `channels/replies.rs` | TAURI |
| `velm:status` | request | `velm.status` |  | `main/ipc/velm-handlers.ts` | core renderer method | TAURI |
| `velm:connect-info` | request | `velm.connectInfo` |  | `main/ipc/velm-handlers.ts` | core renderer method | TAURI |
| `velm:restart` | request | `velm.restart` |  | `main/ipc/velm-handlers.ts` | core renderer method | TAURI |
| `velm:list-boards` | request | `velm.listBoards` |  | `main/ipc/velm-handlers.ts` | core renderer method | TAURI |
| `velm:open-board` | request | `velm.openBoard` |  | `main/ipc/velm-handlers.ts` | core renderer method | TAURI |
| `velm:new-board` | request | `velm.newBoard` |  | `main/ipc/velm-handlers.ts` | core renderer method | TAURI |
| `velm:take-pending-open` | request | `velm.takePendingOpen` |  | `main/ipc/velm-handlers.ts` | core renderer method | TAURI |
| `velm:flush-done` | request | `velm.flushDone` |  | `main/ipc/velm-handlers.ts` | core renderer method | TAURI |
| `velm:save-file` | request | `velm.saveFile` |  | `main/ipc/velm-handlers.ts` | shell command `velm_save_file` | TAURI |
| `velm:changed` | event | `velm.changed` |  | `main/rust-bridge/index.ts` | core event | TAURI |
| `velm:open-requested` | event | `velm.openRequested` |  | `main/rust-bridge/index.ts` | core event | TAURI |
| `velm:flush-requested` | event | `velm.flushRequested` |  | `main/rust-bridge/index.ts` | core event | TAURI |
| `terminal:open` | request | `terminal.open` |  | `main/ipc/terminal-handlers.ts` | shell `terminal.rs` | TAURI |
| `terminal:write` | request | `terminal.write` |  | `main/ipc/terminal-handlers.ts` | shell `terminal.rs` | TAURI |
| `terminal:shown` | request | `terminal.shown` |  | `main/ipc/terminal-handlers.ts` | shell `terminal.rs` | TAURI |
| `terminal:resize` | request | `terminal.resize` |  | `main/ipc/terminal-handlers.ts` | shell `terminal.rs` | TAURI |
| `terminal:kill` | request | `terminal.kill` |  | `main/ipc/terminal-handlers.ts` | shell `terminal.rs` | TAURI |
| `terminal:reset` | request | `terminal.reset` |  | `main/ipc/terminal-handlers.ts` | shell `terminal.rs` | TAURI |
| `terminal:data` | event | `terminal.data` |  | - | shell event | TAURI |
| `terminal:exit` | event | `terminal.exit` |  | - | shell event | TAURI |
| `dev-servers:list` | request | `devServers.list` |  | `main/ipc/dev-server-handlers.ts` | core `channels/dev_servers.rs` | TAURI |
| `dev-servers:start` | request | `devServers.start` |  | `main/ipc/dev-server-handlers.ts` | core `channels/dev_servers.rs` | TAURI |
| `dev-servers:stop` | request | `devServers.stop` |  | `main/ipc/dev-server-handlers.ts` | core `channels/dev_servers.rs` | TAURI |
| `dev-servers:restart` | request | `devServers.restart` |  | `main/ipc/dev-server-handlers.ts` | core `channels/dev_servers.rs` | TAURI |
| `dev-servers:remove` | request | `devServers.remove` |  | `main/ipc/dev-server-handlers.ts` | core `channels/dev_servers.rs` | TAURI |
| `dev-servers:logs` | request | `devServers.logs` |  | `main/ipc/dev-server-handlers.ts` | core `channels/dev_servers.rs` | TAURI |
| `dev-servers:stop-folder` | request | `devServers.stopFolder` |  | `main/ipc/dev-server-handlers.ts` | core `channels/dev_servers.rs` | TAURI |
| `dev-servers:set-path` | request | `devServers.setPath` |  | `main/ipc/dev-server-handlers.ts` | core `channels/dev_servers.rs` | TAURI |
| `dev-servers:changed` | event | `devServers.changed` |  | - | core event | TAURI |
| `dev-servers:output` | event | `devServers.output` |  | - | core event | TAURI |
| `project-scripts:get` | request | `projectScripts.get` |  | `main/ipc/dev-server-handlers.ts` | core `channels/project_scripts.rs` | TAURI |
| `project-scripts:save` | request | `projectScripts.save` |  | `main/ipc/dev-server-handlers.ts` | core `channels/project_scripts.rs` | TAURI |
| `remote-tools:get-policy` | request | `remoteTools.getPolicy` |  | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:set-policy` | request | `remoteTools.setPolicy` |  | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:open-terminal` | request | `remoteTools.openTerminal` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:list-terminals` | request | `remoteTools.listTerminals` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:read-terminal` | request | `remoteTools.readTerminal` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:write-terminal` | request | `remoteTools.writeTerminal` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:resize-terminal` | request | `remoteTools.resizeTerminal` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:close-terminal` | request | `remoteTools.closeTerminal` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:list-dev-servers` | request | `remoteTools.listDevServers` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:start-dev-server` | request | `remoteTools.startDevServer` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:stop-dev-server` | request | `remoteTools.stopDevServer` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:restart-dev-server` | request | `remoteTools.restartDevServer` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:remove-dev-server` | request | `remoteTools.removeDevServer` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:dev-server-logs` | request | `remoteTools.devServerLogs` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:set-dev-server-path` | request | `remoteTools.setDevServerPath` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:open-dev-server` | request | `remoteTools.openDevServer` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:get-scripts` | request | `remoteTools.getScripts` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `remote-tools:save-scripts` | request | `remoteTools.saveScripts` | yes | `main/ipc/remote-tools-handlers.ts` | core `channels/remote_tools.rs` | TAURI |
| `claude-settings:get` | request | `claudeSettings.get` |  | `main/ipc/claude-settings-handlers.ts` | core `channels/claude_settings.rs` | TAURI |
| `claude-settings:plugins` | request | `claudeSettings.plugins` |  | `main/ipc/claude-settings-handlers.ts` | core `channels/claude_settings.rs` | TAURI |
| `claude-settings:save-hook` | request | `claudeSettings.saveHook` |  | `main/ipc/claude-settings-handlers.ts` | core `channels/claude_settings.rs` | TAURI |
| `claude-settings:remove-hook` | request | `claudeSettings.removeHook` |  | `main/ipc/claude-settings-handlers.ts` | core `channels/claude_settings.rs` | TAURI |
| `claude-settings:set-value` | request | `claudeSettings.setValue` |  | `main/ipc/claude-settings-handlers.ts` | core `channels/claude_settings.rs` | TAURI |
| `claude-settings:set-plugin-enabled` | request | `claudeSettings.setPluginEnabled` |  | `main/ipc/claude-settings-handlers.ts` | core `channels/claude_settings.rs` | TAURI |
| `claude-settings:plugin-command` | request | `claudeSettings.pluginCommand` |  | `main/ipc/claude-settings-handlers.ts` | core `channels/claude_settings.rs` | TAURI |
| `claude-settings:save-file` | request | `claudeSettings.saveFile` |  | `main/ipc/claude-settings-handlers.ts` | core `channels/claude_settings.rs` | TAURI |
| `claude-settings:delete-file` | request | `claudeSettings.deleteFile` |  | `main/ipc/claude-settings-handlers.ts` | core `channels/claude_settings.rs` | TAURI |
| `host-borrow:get-status` | request | `hostBorrow.getStatus` | yes | `main/ipc/host-borrow-handlers.ts` | core `channels/host_borrow.rs` | TAURI |
| `host-borrow:set-pool` | request | `hostBorrow.setPool` | yes | `main/ipc/host-borrow-handlers.ts` | core `channels/host_borrow.rs` | TAURI |
| `host-borrow:remove-account` | request | `hostBorrow.removeAccount` | yes | `main/ipc/host-borrow-handlers.ts` | core `channels/host_borrow.rs` | TAURI |
| `host-borrow:get-overview` | request | `hostBorrow.getOverview` | yes | `main/ipc/host-borrow-handlers.ts` | core `channels/host_borrow.rs` | TAURI |
| `host-borrow:set-settings` | request | `hostBorrow.setSettings` | yes | `main/ipc/host-borrow-handlers.ts` | core `channels/host_borrow.rs` | TAURI |
| `host-borrow:stop-all` | request | `hostBorrow.stopAll` | yes | `main/ipc/host-borrow-handlers.ts` | core `channels/host_borrow.rs` | TAURI |
| `people:directory` | request | `chatInvitations.directory` |  | `main/ipc/chat-invitation-handlers.ts` | core `channels/chat_invitations.rs` | TAURI |
| `people:access` | request | `chatInvitations.access` |  | `main/ipc/chat-invitation-handlers.ts` | core `channels/chat_invitations.rs` | TAURI |
| `people:set-access` | request | `chatInvitations.setAccess` |  | `main/ipc/chat-invitation-handlers.ts` | core `channels/chat_invitations.rs` | TAURI |
| `people:set-allow-new` | request | `chatInvitations.setAllowNew` |  | `main/ipc/chat-invitation-handlers.ts` | core `channels/chat_invitations.rs` | TAURI |
| `chat-invitations:list` | request | `chatInvitations.list` |  | `main/ipc/chat-invitation-handlers.ts` | core `channels/chat_invitations.rs` | TAURI |
| `chat-invitations:seen` | request | `chatInvitations.seen` |  | `main/ipc/chat-invitation-handlers.ts` | core `channels/chat_invitations.rs` | TAURI |
| `chat-invitations:accept` | request | `chatInvitations.accept` |  | `main/ipc/chat-invitation-handlers.ts` | core `channels/chat_invitations.rs` | TAURI |
| `chat-invitations:decline` | request | `chatInvitations.decline` |  | `main/ipc/chat-invitation-handlers.ts` | core `channels/chat_invitations.rs` | TAURI |
| `chat-invitations:blocks` | request | `chatInvitations.blocks` |  | `main/ipc/chat-invitation-handlers.ts` | core `channels/chat_invitations.rs` | TAURI |
| `chat-invitations:unblock` | request | `chatInvitations.unblock` |  | `main/ipc/chat-invitation-handlers.ts` | core `channels/chat_invitations.rs` | TAURI |
| `chat-invitations:server` | request | `chatInvitations.server` |  | `main/ipc/chat-invitation-handlers.ts` | core `channels/chat_invitations.rs` | TAURI |
| `chat-invitations:changed` | event | `chatInvitations.changed` |  | `main/renderer-forwarders.ts` | - (target: core (`chat_invitations`)) | PORT |
| `memory-usage:read` | request | `memoryUsage.read` |  | `main/ipc/memory-usage-handlers.ts` | core `channels/memory_usage.rs` | TAURI |
| `memory-usage:report` | request | `memoryUsage.report` |  | `main/ipc/memory-usage-handlers.ts` | core `channels/memory_usage.rs` | TAURI |
<!-- generated by crates/tauri-shell/tools/ipc-coverage.ts: end -->
