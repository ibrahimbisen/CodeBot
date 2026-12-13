# velm-host status: Velm inside CodeBot (crate `velm-host`, stream VC)

Crate `crates/velm-host` (package `codebot-velm-host`, lib `codebot_velm_host`), adapter `src/main/rust-bridge/velm.ts`.
Flag `CODEBOT_VELM` (off by default). macOS and Windows; on Linux the status is `disabled` with code
`VELM_UNSUPPORTED` and nothing starts. Velm side: `docs/embed/protocol.md` and `docs/embed/coordination.md` in the
Velm clone (`/Users/omerbisen/Developer/velm`).

## Commit state
- Committed (2026-12-10 checkpoint commits, e.g. `10e16ecc9`): `crates/velm-host`, `src/main/rust-bridge/velm.ts`,
  `velm.test.ts`, this file. Cargo.lock holds `codebot-velm-host` (CORE3's lock).

## How it works
- Topology (decided): the app serves Velm's web bundle under its own origin at `/velm/` (same-origin iframe);
  velmd is only the API on `http://127.0.0.1:<port>`, gated by a random token that the renderer passes to the iframe
  by postMessage (`velm:init`). Never in a URL.
- Finding velmd: `CODEBOT_VELMD_PATH` (must exist, else `VELMD_NOT_FOUND`), then bundled
  `<resourcesPath>/bin/velmd[.exe]`, the core's own folder (`<resources>/bin` in Electron, `Contents/MacOS` in Tauri),
  `../Resources/bin` (macOS), `resources/bin`, then the development build
  `~/Developer/.cargo-target-velm/debug/velmd`.
- Finding the web bundle (for the shell's `/velm/` route, `VelmHost::web_dir()`): `CODEBOT_VELM_WEB_DIR`, then
  `<resourcesPath>/velm-web`, the same places next to the core, then `~/Developer/velm/web/dist`. It must hold
  `index.html`. A missing bundle does not stop velmd (status `webDir: null`).
- Data folder: `<userData>/velm` (`velm:configure {userData}`), else `CODEBOT_USER_DATA/velm`, else the OS app data
  folder `CodeBot/velm`; `CODEBOT_VELM_DATA_DIR` overrides (tests, development). Refused: a relative path and the
  native Velm app's own folder (`Application Support/Vellum`, `AppData/Roaming/Vellum`, `.local/share/Vellum`, also
  inside them). Fresh start, no migration. The native app keeps its own folder and syncs with velmd over HTTP.
- One writer per folder: the host holds `<data>/velm-host.lock` (OS file lock) while velmd is wanted; velmd holds
  `<data>/boards/velmd.lock` itself (exit 75 `data-locked`, retried).
- Start (lazy: the first `velm:connect-info` or board call, or `velm:start`): random 64-hex token in `VELMD_TOKEN`
  (never an argument), `serve --sidecar --data-dir <dir> --port <last port, else 0> --app-origin <each renderer
  origin> --parent-pid <core pid>`, cleared environment (allow-list: PATH, HOME, TMPDIR, LANG, Windows system
  variables, RUST_LOG, RUST_BACKTRACE), stdin piped (velmd stops on EOF), no console window on Windows, own process
  group on Unix (a terminal Ctrl+C reaches the app, which stops velmd in order).
- Ready: the JSON ready line (`api` must be 2 or newer), then `GET /api/v1/health` (same pid) and `GET /api/v1/boards`
  with the token (a 401 means the token was not taken: no retry). The last port is asked for again first, because the
  native app keys remote boards by server URL; a taken port is retried at once with port 0 (not a failure).
- Health: every 10 s; 3 misses in a row: kill and restart. Crash or exit: restart.
- Backoff: 0.5 s doubling to 30 s; 6 failures in a row: state `failed` until the next start request (a call that needs
  velmd, or `velm:restart`). The count resets after 60 s of good running. No retry for: velmd missing, refused folder,
  usage (exit 64), API older than 2, bad ready line, refused token.
- State changes are published whole: a failure moves straight from `running` to `starting` (`restarting: true`) or
  `failed`, and a restart on request shows `starting` (`restarting: true`) while the old velmd stops, never `stopped`.
- Stop (`velm:stop`, `velm:restart`, app exit): the page pushes its edits first (flush, below; not at core exit), then
  stdin is closed, velmd drains (up to 5 s on its side); after 6 s `POST /api/v1/shutdown` and SIGTERM (Unix); after
  0.5 s more, kill. If the app dies, velmd stops by itself: stdin EOF first, `--parent-pid` as the backup (both tested).
  No Windows Job Object and no kill on drop, so a running write always finishes.
- Files for other readers: `<data>/runtime.json` (`url, port, pid, token, version, startedAt`; mode 0600 on Unix;
  written when velmd is ready, removed when it stops, and an old one is removed at the next start) for the native app
  and the agent tools; `<data>/velm-host.json` (`lastPort`).
- Logs: velmd's stdout and stderr go to `tracing` (target `velmd`) with the token replaced by `[velm token]`; the last
  40 stderr lines are kept and the last 5 are added to a failure message. The token is never in a status, an event or a
  log line; only `velm:connect-info` and `runtime.json` hold it.

## Methods (`codebot_velm_host::rpc::register`)
| Method | Who | Params | Result |
| --- | --- | --- | --- |
| `velm:status` | renderer | - | `VelmStatus` |
| `velm:connect-info` | renderer | - | `{url, origin, port, token, generation, version}`; starts velmd and waits (25 s) |
| `velm:restart` | renderer | - | status after the flush, stop and new start |
| `velm:list-boards` | renderer | - | `[{id, title, items, modified}]` |
| `velm:open-board` | renderer | `{id}` | `{id, title, path}`; event `velm:open-requested`; kept 60 s for `take-pending-open` |
| `velm:new-board` | renderer | `{title?}` | `{id, title, path}` (default title "Untitled board", like the desktop app); sent once (velmd's create is not idempotent) |
| `velm:take-pending-open` | renderer | - | `{id, title}` or `null` |
| `velm:flush-done` | renderer | `{id, unsaved}` | `{accepted}` |
| `velm:configure` | main only | `{userData?, resourcesPath?, appOrigins?}` | status; refused with `VELM_RUNNING` while velmd runs unless nothing changes |
| `velm:start` | main only | - | status (does not wait) |
| `velm:stop` | main only | `{flush?}` (default true) | status after velmd ended |

- `VelmStatus.state`: `disabled` (with `code` `VELM_DISABLED` or `VELM_UNSUPPORTED`), `stopped`, `starting`
  (`restarting: true` while it waits after a failure), `running` (`port, url, version, pid, generation`), `failed`
  (`code, message`). Every status also has `enabled, supported, restarts, lastProblem, dataDir, webDir, binary`.
- `path` is relative to the bundle root: `boards.html?board=<id>`; the renderer adds `/velm/` and `embed=1`.
- Errors: `VELM_INVALID_PARAMS` is JSON-RPC `-32602`, every other problem `-32603`; the code is in `data.reason`
  (velmd's HTTP status in `data.status`). Codes: `VELM_DISABLED VELM_UNSUPPORTED VELMD_NOT_FOUND VELM_DATA_DIR
  VELM_DATA_IN_USE VELMD_SPAWN_FAILED VELMD_START_TIMEOUT VELMD_EXITED VELMD_USAGE VELMD_TOO_OLD VELMD_UNHEALTHY
  VELM_UNAVAILABLE VELM_STOPPED VELM_SHUTTING_DOWN VELM_BOARD_NOT_FOUND VELMD_HTTP VELM_INVALID_PARAMS VELM_RUNNING`.
- Events (to the client that called a `velm:*` method last): `velm:changed` (status, on every change),
  `velm:open-requested` (`{id, title}`), `velm:flush-requested` (`{id}`).
- Flush (protocol.md, Lifecycle 6): before `velm:stop` and `velm:restart` (only while velmd is ready) the host sends
  `velm:flush-requested {id}`; the renderer posts `velm:flush` to the iframe, waits for `velm:flushed` and calls
  `velm:flush-done {id, unsaved}`. velmd stops after the answer or after 7 s. A crash or hang restarts at once.
- In-process users (agent tools, `codebot-velm-tools`): `VelmHost::connection() -> Option<Connection>` (`url()`,
  `token`; `None` unless ready) and `VelmHost::connect()` (starts velmd when needed). Read it for every use: a restart
  changes the port and the token.

## TypeScript adapter (`src/main/rust-bridge/velm.ts`)
- `rustVelmEnabled`, `velmPlatformSupported`, `velmAvailable`, `VELM_METHODS`, `VELM_RENDERER_METHODS` (allow-list:
  never configure/start/stop), `VELM_EVENTS`, types (`VelmStatus`, `VelmConnectInfo`, `VelmBoard`,
  `VelmOpenedBoard`, `VelmPendingOpen`, `VelmProblemCode`), `velmApi(client)`, `velmErrorReason(error)`,
  `velmAppOrigins(env)` (`codebot-app://app` plus the `ELECTRON_RENDERER_URL` origin).
- `attachVelm(bridge, {userData, resourcesPath, appOrigins, send})`: sends `velm:configure` to every core that becomes
  ready and makes renderer calls wait for it (so velmd never starts in a guessed folder: the core gets no
  `CODEBOT_USER_DATA`, and the Electron development profile is another folder), forwards the three events with
  `send(channel, payload)`, answers a flush itself (`unsaved: false`) when `send` finds no window, and gives
  `stopForQuit()` (calls `velm:stop`, 16 s limit, never throws). Works with `lazyBridge(getRustBridge)` from
  messaging-direct.

## Tests
- Unit (46): settings, locate, token and redaction, ready line, HTTP client (header injection, limits, timeouts),
  process (arguments never hold the token, capped lines, stderr tail), files (lock, runtime file 0600, last port),
  status shape (no token), params, RPC error mapping.
- `tests/supervisor_fake.rs` (15) with `fake-velmd` (a test binary in this crate, never shipped; its script is a JSON
  file in the data folder because velmd gets a cleared environment): lazy start, contract arguments, environment
  allow-list, runtime files, boards, events, ordered stop, crash and restart (same port again), give up and restart,
  no retry for usage, old API, bad ready line and refused token, retry for a locked folder, taken last port, hung
  velmd killed and restarted (old process gone), stop escalation when velmd ignores stdin, stop during a slow start,
  start timeout, one supervisor per folder, configure only while stopped, off/Linux/missing velmd, native folder
  refused, flush round trip (answer, no answer, late answer, `flush:false`).
- `tests/rpc_wire.rs` (1): every method registered, results and errors over the core's line protocol, events reach the
  caller, the flush answer arrives while `velm:stop` waits.
- `tests/real_velmd.rs` (4), against the real velmd built from the Velm clone (temp data folders): start, health pid,
  runtime.json, token gate (401 without or with a wrong token), CORS for the app origins only, create (twice, and
  untitled), list (raw velmd row shape), open, 400 for a bad name, ordered stop (port, process and lock free, boards
  kept); kill -9 and restart with a new token and the boards kept; a second velmd on one folder refused
  (`VELM_DATA_IN_USE`) until the first stops; velmd stops by itself on stdin EOF and on parent exit.
  Skips with a note when the binary is missing or old; `CODEBOT_VELM_TEST_REQUIRE=1` makes that a failure.
- TS: `velm.test.ts` (9): flags, wrappers and params, time limits, renderer allow-list, error reasons, origins,
  configure-before-call on every new core, refused configure, events and flush answer, stop before quit.
- Last run 2026-12-10 04:05 (macOS, VA): `cargo test -p codebot-velm-host -p codebot-velm-tools --features
  codebot-velm-tools/host --offline` with `CODEBOT_VELM_TEST_REQUIRE=1` against velmd built from the Velm clone
  (`velm-embed`, 03:47): 47 unit + 4 `real_velmd` + 1 `rpc_wire` + 17 `supervisor_fake`, all pass, none skipped.
  Earlier (2026-12-09): clippy with `--all-targets` (also `--target x86_64-pc-windows-msvc`) no warnings, vitest
  `velm.test.ts` 9 pass, tsc `tsconfig.rust-bridge.json` and biome clean.
- Commands (OBC-Finish Mac; first `. $OBC/tools/env.sh`):
  - velmd: `cd $OBC/velm && $OBC/tools/heavy.sh cargo build -p velmd` (lane v1, `$OBC/target/velm/debug/velmd`)
  - `CODEBOT_VELM_TEST_VELMD=$OBC/target/velm/debug/velmd CODEBOT_VELM_TEST_REQUIRE=1 $OBC/tools/heavy.sh cargo test -p codebot-velm-host --offline`
    (without `CODEBOT_VELM_TEST_VELMD` the test looks in `~/Developer/.cargo-target-velm`, the old place)
  - `$OBC/tools/heavy.sh cargo clippy -p codebot-velm-host --all-targets --offline` (and `--target x86_64-pc-windows-msvc`)
  - `$OBC/tools/heavy.sh node node_modules/vitest/vitest.mjs run src/main/rust-bridge/velm.test.ts`

## Requests to CORE2 (all served on 2026-12-09 by CORE2 and CORE3; details in integration-health.md "Served")
1. Done: `crates/core/Cargo.toml` depends on `codebot-velm-host`.
2. Done: `Services::register_with` registers `codebot_velm_host::rpc::register` (and `codebot_velm_tools::rpc::register`
   right after it) and keeps the host in `Background::velm`; `Background::shutdown` runs `velm.shutdown()` beside the
   other cleanups (`tokio::join!`), not after them.
3. Done: Tauri shell (`crates/tauri-shell/src/velm.rs`): `configure` at start (app data folder, resource folder,
   `http://localhost:5199` added in development), `ExitGate` holds the exit until velmd stopped, `check_caller` lets
   only the main window call `velm:*`, and the three events go only to the main window. The renderer allow-list is
   `codebot_velm_host::RENDERER_METHODS` (a core test compares them). `/velm/` is served from the renderer's public
   folder (`web/vite.config.ts` `publicDir`), not from `VelmHost::web_dir()`.
4. Done: Electron main: `rustVelmForApp` (`src/main/rust-bridge/index.ts`) in `application-services.ts`, first in the
   quit order (`TEARDOWN_ORDER.velm`, limit 9.5 s); IPC handlers for the eight renderer methods
   (`src/main/ipc/velm-handlers.ts`, main frame of the main window only); the bundle at `codebot-app://app/velm/` from
   the renderer's public folder (`scripts/stage-velm-web.ts`).
5. Done: the main frame keeps the app CSP; a trusted `/velm/` subframe gets the Velm policy (`connect-src` with
   `http://127.0.0.1:*`, `'wasm-unsafe-eval'`, `frame-ancestors 'self'`), and the app protocol sends it with Velm HTML
   (`src/main/content-security-policy.ts`, `session-configuration.ts`).
6. Done: contracts `packages/contracts/src/ipc-velm.ts`, preload decoders `src/preload/velm-decoding.ts`, group `velm`
   in `src/preload/index.ts`.

## Start race (fixed by CORE3, 2026-12-09)
- Before: an agent tool call (`velm:tools.call`) could start velmd before the app sent its folders, so velmd ran in a
  folder that the host guessed. Now a start waits until the first `velm:configure`, unless `CODEBOT_USER_DATA` or
  `CODEBOT_VELM_DATA_DIR` names the folder (`settings.rs` `awaits_app`, `waits_for_app`). While it waits, the state is
  `starting` with the problem `VELM_UNAVAILABLE` "Velm is waiting for the app to give its data folder."
  (`supervisor.rs` `held_start`, `WAITING_FOR_APP`); callers wait within their own time limits, and `velm:stop` ends
  the wait.
- Before: a second host on the same folder could remove `runtime.json` of the host that runs. Now only the process that
  holds the folder lock removes it (`release()`).
- Tests: `tests/supervisor_fake.rs` `a_start_waits_for_the_apps_folders`, `a_held_start_says_why_it_waits_and_stop_ends_it`;
  `settings::tests::starts_wait_for_the_app_unless_the_environment_names_the_folder`. A mutation check showed that the
  tests catch both bugs.

## Packaging (for CORE2's `scripts/stage-rust-binaries.ts`)
- velmd is built in the Velm repo, not in this workspace: `cargo build -p velmd --release` there (locally
  `CARGO_TARGET_DIR=~/Developer/.cargo-target-velm`; CI checks out the Velm repo). Copy
  `<velm target>/<triple?>/<profile>/velmd[.exe]` to `build/rust-bin/velmd[.exe]` (Electron ships it as
  `<resources>/bin/velmd`, the first bundled place the host looks). Keep the exec bit; sign it with the app on
  macOS (hardened runtime: velmd needs no entitlements beyond the defaults) and Windows.
- Web bundle: run Velm's `scripts/build-web.sh` (makes `web/dist`), copy `web/dist` to `build/velm-web`, and add to
  `electron-builder.yml` `extraResources`: `- from: build/velm-web` / `to: velm-web`. The host looks for
  `<resources>/velm-web/index.html`.
- Tauri: `bundle.externalBin` for velmd (Tauri names it `velmd-<triple>` in the source and installs it next to the
  main executable, where the host looks) and `bundle.resources` `{ "<path>/velm-web": "velm-web" }`.
- Suggested stage-script shape: an optional `--velm-dir <clone>` (or `VELM_DIR`) that stages velmd and the bundle when
  `CODEBOT_VELM` packaging is wanted; `--require` should then insist on both. Linux packages skip both.

## Open problems / next steps
- Windows and Linux (VELM-WIN, VA 2026-12-10): `DEFAULT_APP_ORIGINS` now also holds `https://tauri.localhost` (a
  Tauri window with `useHttpsScheme`), and `check_data_dir` also refuses `$XDG_DATA_HOME/Vellum` (the native app's
  Linux folder when that variable is set; `check_data_dir_with`). Windows/Linux clippy of this crate is clean; what
  only a real run can show, in order, is in `velm-tab.md` "Windows and Linux". Tests with a real velmd
  (`CODEBOT_VELM_TEST_REQUIRE=1`, `-p codebot-velm-host -p codebot-velm-tools --features codebot-velm-tools/host`,
  an export of `b4e9c22ad` plus this change): 143 passed, 0 failed; the 2 "ignored" are the doc examples marked
  `ignore` in `rpc.rs:3` of both crates, not tests.
- Tried in the app since: the Electron run (`e2e/velm/real-app.ts`, packaged-like `codebot-app://app`) and the Tauri
  run (`e2e/velm/tauri-app.ts`, velm-qa debug shell) start, use and stop velmd through this crate (velm-tab.md).
- The Velm web client and velmd need the embed commits of the Velm repository (web `embed.js`, velmd sidecar mode).
  They are only on the local branch `velm-embed` of the Velm clone (`$OBC/velm`); its `origin/main` does not have
  them. Push them before a release sets `CODEBOT_VELM_RELEASE=1` and `VELM_REF`.
- `tauri://localhost`: checked in the Tauri shell, `location.origin` is `tauri://localhost` and Velm embeds.
- VB (velmd): after the app dies, velmd's stdout/stderr pipes are closed; `say()` uses `eprintln!`, which panics on a
  write error. Asked VB to ignore write errors there (coordination.md).
- The native app reading `runtime.json` must check the pid or `/api/v1/health` (a hard crash of the app can leave a
  stale file until the next start).
