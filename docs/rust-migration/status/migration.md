# Migration from the Electron app to the Tauri app (decision D6), worker MIGRATE

Crate `crates/migrate` (lib `codebot_migrate`, support tool `codebot-migrate`). The shell calls it behind
`CODEBOT_TAURI_MIGRATE=1` (`crates/tauri-shell/src/migration.rs`, see `integration-health.md`). Updated 2026-12-09;
reviewed and changed by REV-MIG on 2026-12-10 (section "Review REV-MIG").

## Decision D6 (decided by the user, 2026-12-10)

The user chose the recommended option: **the same identifier `app.codebot.desktop` and the same data folder, in
place** (items 1 to 4 below). State of the work (CORE3, 2026-12-10):

- Identifier: `crates/tauri-shell/tauri.release.conf.json` has `"identifier": "app.codebot.desktop"` (the release and
  packaging builds, `.github/workflows/rust-shell-package.yml`). Development runs keep `dev.codebot.tauri-spike`
  (`tauri.conf.json`), so a development run never opens the user's real folder or Keychain items. Test:
  `migration::tests::the_release_has_the_identifier_of_the_electron_app_and_development_runs_do_not`.
- Same folder and the migration: done behind `CODEBOT_TAURI_MIGRATE=1` (`crates/tauri-shell/src/migration.rs`). The
  switch stays off by default until the Tauri app ships (the rule of this work: new behaviour is behind a switch that
  is off by default); the release that replaces the Electron app turns it on.
- REV-MIG's items (neutral `Blocked` message, "Open Anyway" for a lock of another computer, `hold_app_lock` held while
  the app runs, no Chromium `SingletonLock`): done (see "REV-MIG" in the Served list of `integration-health.md`).
- Window state: `features/window_state.rs` (SHELL-FEAT) reads and writes `codebot-main-window-state-v1.json` in the
  data folder, so the window keeps its place.
- Login item: macOS `SMAppService.mainAppService` is per bundle id (the same id keeps it); Linux rewrites the autostart
  file with the new program at the start (`refreshLoginItem`). Open: on Windows a `Run` value named
  `app.codebot.desktop` that starts the Electron executable is not written again (`refresh` only rewrites a value that
  starts this program). Request to SHELL-FEAT in `integration-health.md`.
- A lock that the last Electron release can see: the Tauri app holds `migration/app.lock` while it runs. On macOS the
  same bundle id makes LaunchServices activate the running app in place of a second one. Open: the last Electron
  release must check `migration/app.lock` at its start (TypeScript, the release that hands over to the Tauri app).
- Windows installer: open (CORE3, packaging). The NSIS installer of the Tauri app must remove the Electron install
  (another folder) and keep the data folder; it needs a Windows packaging run to check, so it comes with the first
  Windows release build of the Tauri app.

1. **Identifier `app.codebot.desktop`** for the Tauri app (the Electron `appId`, macOS bundle id and Windows AUMID today;
   `tauri.conf.json` has `dev.codebot.tauri-spike`).
2. **Same data folder, in place**: the Tauri app uses the Electron folder `<appData>/CodeBot` (macOS
   `~/Library/Application Support/CodeBot`, Windows `%APPDATA%\CodeBot`, Linux `$XDG_CONFIG_HOME/CodeBot` or
   `~/.config/CodeBot`), not Tauri's default `app_data_dir()`. Nothing is copied or converted: the Rust crates already
   read and write the same files in the same formats.
3. **One verified rollback snapshot** of the app state at the first start (`<userData>/migration/electron-snapshot`,
   about the size of the app state; on APFS the copies are clones and use no space). Skipped with a warning when the
   disk has less free space than the snapshot plus 512 MiB.
4. The Electron data is never deleted or changed. The renderer data (localStorage, backdrops) is read out of Chromium's
   files and put into the new webview at the first window. Secrets are not sealed again: the same keys are used.

Why: no copy time and no double disk use; absolute paths stored in the data stay valid (`provider-runtimes` is even
hard-coded to `<appData>/CodeBot`); the same bundle id and Apple team keep the Keychain access (no prompt), the macOS
privacy grants (microphone, screen recording, accessibility, automation), the notification permission, the Windows
notification identity and taskbar pins; and the rollback is "install the Electron app again": it opens the same folder.

Alternatives (implemented or documented, not proposed):
- **Copy mode** (`Mode::CopyTo`, built and tested): a verified copy into a new folder (for example Tauri's
  `app_data_dir()`). Costs double disk space and copy time at the first start; absolute paths in the data still point
  to the old folder; after a rollback, changes made in the Tauri app are not in the Electron folder.
- **A new identifier** (for example `app.codebot.tauri`): both apps can be installed side by side during a beta, but
  the Keychain asks once ("wants to use your confidential information"), every macOS privacy grant and the notification
  permission are asked again, Windows notifications and pins start over, and Squirrel.Mac cannot install it as an
  update of the Electron app.

To verify with the first signed build: the Keychain item "OpenBot Code Safe Storage" opens without a prompt in the
Tauri app (its ACL trusts the designated requirement, which is bundle id plus team; an unsigned or ad-hoc build gets a
prompt, as an unsigned Electron update does today).

## Inventory: what the Electron app stores

`userData` is `<appData>/CodeBot` for packaged builds (`src/main/index.ts:314-329`), `--user-data-dir` when given, and
`<appData>/<developmentUserDataName>` for development runs. `<appData>`: macOS `~/Library/Application Support`,
Windows `%APPDATA%` (Roaming), Linux `$XDG_CONFIG_HOME` or `~/.config`. `app.setName("OpenBot Code")` names the key
store entries. Path rules with Windows and Linux tests: `crates/migrate/src/paths.rs`.

### App data inside `userData` (read by the app: Electron main and backend, and the Rust crates)

| Item | Who reads it | Migration |
|---|---|---|
| `codebot.db` (+ `-wal`, `-shm`), `codebot.db.pre-rust-<label>` | backend, `crates/db` | in place; snapshot; `quick_check`, `user_version`, row count of every table (on a scratch copy, so the WAL is applied there only); sealed column `browser_proxies.password` opened |
| `turn-step-details.db`, `whatsapp/<storeId>.db` | backend, messaging | in place; snapshot; same checks |
| About 70 JSON stores `codebot-*-v1.json` and `mailbox.json`, `bots.json`, `slash-commands.json`, `memory-review-cursors.json`, `startup-history.json`, `routine-hold.json`, `voice-*.json`, `speech-preference.json`, `gpu-*.json`, `update-*.json`, `browser-download-offer.json`, `agent-certificates.pem`, `dev-sync-profile.ndjson` | main services, Rust services | in place; snapshot. Unknown names count as app data, so a file of a later release is kept too |
| 24 sealed stores: `codebot-routine-feed-v1.json`, `codebot-remote-servers-v1.json`, `codebot-remote-sessions-v1.bin` (whole file), `codebot-custom-providers-v1.json`, `codebot-provider-credentials-v1.json`, `codebot-messaging-credentials-v1.json`, `codebot-ingress-queue-key-v1.json`, `codebot-mcp-oauth-v1.json`, `codebot-mcp-oauth-proxy-v1.json`, `codebot-cloud-sync-v1.json`, `live-page-previews/*`, `codebot-github-connector-v1.json`, `codebot-onepassword-connector-v1.json`, `codebot-bitwarden-connector-v1.json`, `codebot-protonpass-connector-v1.json`, `codebot-vault-v1.json`, `codebot-central-auth-v1.bin` (whole file), `custom-agents.json`, `codebot-local-servers-v1.json`, `crm-stripe-key.json`, `voice-api-key.json`, `groq-api-key.json`, `voice-server-key.json`, `xai-api-key.json`, and `codebot.db` (proxy passwords) | secret cipher (`safeStorage` "v10"/"v11", or "obk1" with the key file) | in place, not sealed again; every sealed value is found (base64 in JSON strings, whole files raw or base64, database column) and opened read only with the reused keys; the report has counts only |
| `secret-storage.key` (obk1 key; macOS and Linux, never Windows) | secret cipher | in place; snapshot |
| `Local State` (Chromium; on Windows `os_crypt.encrypted_key` under DPAPI = the `safeStorage` key) | Chromium, `codebot_os::safe_storage` on Windows | in place; snapshot. Not a marker of Electron data (the Rust side makes it on Windows) |
| `remote-desktop-login-window.json` (plain text password, mode 0600) | remote desktop | in place; snapshot keeps the mode (folder 0700) |
| Folders: `avatars/`, `agent-duplications/`, `agent-profile-creations/`, `automation/`, `attachment-drafts/`, `provider-handoffs/`, `provider-toolsets/`, `provider-work-steps/`, `local-servers/<id>/provider-homes`, `remote-transfers/`, `agent-import-uploads/`, `instance-transfer-uploads/`, `local-skills/`, `themes/`, `acp-registry/`, `cua-driver/`, `messaging-downloads/`, `whatsapp/`, `remote-desktop-runtime/`, `legacy-backup-v1/`, `provider-state/<provider>/` | their services | in place; snapshot |
| Window state `codebot-main-window-state-v1.json`; renderer keys `codebot:browser-pip-native-bounds`, `codebot:browser-window-bounds` | main window, renderer | in place (shell request below); renderer keys seeded |
| Update state `update-handover.json`, `update-install.json`, `codebot-update-preference-v1.json`, `codebot-update-feed-v1.json` | updater | in place; the preference file stays valid for the Tauri updater |
| `logs/` (`main`, `providers`, `account`, `agents`, `update`, `remote`, `trace.ndjson`, ...) | log viewer, support | in place; not in the snapshot (copy mode copies them) |
| `runtimes/` (voice models, yt-dlp), `provider-runtimes/` (hard-coded `<appData>/CodeBot`), `provider-state/{bitwarden,1password,protonpass}-cli` | providers, voice, password managers | in place; not in the snapshot (made again by download); copy mode copies them |
| Caches: `remote-attachments/`, `remote-shared-files/`, `remote-workspace-files/`, `attachment-previews/`, `html-previews/`, `*.tmp` | remote, previews | in place; not copied |
| `codebot-rust-browser/` (Chrome profile of the Rust browser), `velm/` | Rust parts only | in place; copy mode copies them |
| `migration/` (new) | this crate | journal, report, snapshot, extracted renderer data |

### Chromium profile inside `userData` (read only by Electron)

| Item | Who reads it | Migration |
|---|---|---|
| `Local Storage/leveldb` (origin `codebot-app://app` packaged, `http://localhost:<port>` in development): 94 keys `codebot:*` and `codebot.*`; user content: `codebot:composer-drafts`, `codebot:queue-edit`, `codebot:thread-queue-edit`, `codebot:projects-temporary:v2` | renderer | read with a read-only LevelDB reader (log, tables, snappy, manifest), extracted to `migration/renderer/local-storage.jsonl` (UTF-16 exact, lone surrogates kept), seeded into the new webview |
| `IndexedDB/codebot-app_app_0.indexeddb.leveldb` and `.indexeddb.blob/` : database `codebot-backdrops` v1, store `backdrops` (`{id, name, kind, mimeType, blob, createdAt}`, up to 12, videos up to 100 MB; no other copy) | renderer (`custom-backdrops.ts`) | records decoded (IndexedDB key coding, Blink and V8 serialization, blob list), blob files copied to `migration/renderer/backdrops/` with SHA-256, seeded |
| `Partitions/codebot-browser`, `codebot-browser-profile-<id>`, `codebot-browser-agent-<key>` (in-app browser: cookies with sign-ins, localStorage, IndexedDB, caches) | Electron browser | kept in place; listed (sizes, cookie count and how many open with the key, localStorage origins); `browser_profiles::import_cookies` gives the cookies to the Rust browser (request to BR) |
| `Session Storage`, `WebStorage`, `Preferences`, `Network Persistent State`, `TransportSecurity`, `Trust Tokens`, `DIPS`, `Shared Dictionary`, `SharedStorage`, `blob_storage`, `declarative_performance_observer.db`, `Extension State`, ... | Chromium | kept; not migrated (the app stores nothing there) |
| `Cache`, `Code Cache`, `GPUCache`, `GPUPersistentCache`, `Dawn*Cache`, `GrShaderCache`, `Crashpad` (crash dumps), `BrowserMetrics` | Chromium | kept; not migrated |
| Locks `SingletonLock`, `SingletonSocket`, `SingletonCookie` (macOS, Linux), `lockfile` (Windows) | Chromium process singleton | read to see if Electron runs; never copied or removed |

### Outside `userData`

| Item | macOS | Windows | Linux | Migration |
|---|---|---|---|---|
| `safeStorage` key | Keychain item, service "OpenBot Code Safe Storage", account "OpenBot Code Key" (older "CodeBot") | DPAPI-sealed key in `userData/Local State` | libsecret or KWallet entry of "CodeBot", else the fixed "peanuts" key (v10) | reused read only (`SystemKeys { create: false }`); never sealed again |
| Workspace folders `~/CodeBot/{Agents,Bots,Shared,Downloads,Servers}`, `~/CodeBot/Shared/Data/agent-data.db` | home | home | home | same paths in both apps; nothing to do |
| Updater cache | `~/Library/Caches/codebot-updater`, Squirrel `~/Library/Caches/app.codebot.desktop.ShipIt` | `%LOCALAPPDATA%\codebot-updater` | `~/.cache/codebot-updater` | not migrated (the Tauri updater has its own) |
| Login item (preference in `codebot-app-behavior-preference-v1.json`) | `SMAppService` main app (bundle) | `HKCU\...\CurrentVersion\Run`, value for `app.codebot.desktop` (old exe path) | `~/.config/autostart/codebot.desktop` (old path) | shell re-applies it from the preference (request) |
| URL scheme `codebot://` | `Info.plist` of the bundle | `HKCU\Software\Classes\codebot` (installer and `setAsDefaultProtocolClient`) | `~/.local/share/applications/codebot.desktop`, icon `~/.local/share/icons/codebot.png` (AppImage) | the Tauri deep-link plugin registers again (bundle on macOS, at run time on Windows and Linux, already in `main.rs`) |
| File associations | none | none | none | nothing |
| Notification permission (preference `codebot-notification-preference-v1.json`, `codebot-agent-notification-levels-v1.json`) | per bundle id | per AUMID `app.codebot.desktop` | none | kept by the same identifier |
| Host manager (admin) | `/Library/Application Support/CodeBot/HostManager` | n/a | `/run/codebot` (hosted Linux) | out of scope (system service, not per user) |
| WebView data of the Tauri app (new, unverified paths) | `~/Library/WebKit/app.codebot.desktop` | `%LOCALAPPDATA%\app.codebot.desktop\EBWebView` | `~/.local/share/app.codebot.desktop` | target of the renderer seed; separate from the Electron folder |

## How the migration works (`crates/migrate`)

`codebot_migrate::run(&Options::in_place(user_data))` at every start, before the core opens anything. It returns:
`Migrated(report)`, `AlreadyDone`, `NothingToMigrate`, `Blocked(reason)` (do not open the folder: Electron runs on it,
another migration runs, the rollback snapshot is not settled yet and the run cannot go on, or copy mode without disk
space), `Interrupted(reason)` (the snapshot is settled; the app may start; the next start resumes). `run` never
panics: an internal error gives `Blocked` before the snapshot is settled and `Interrupted` after.

**Rule (REV-MIG):** the app never changes the data folder before the rollback snapshot is settled. Until the snapshot
step is recorded as done (or the snapshot is given up on purpose, see below), every failure is `Blocked`.

- **Quick when done**: the journal `migration/state.json` says the last run finished, and the fingerprint (names,
  sizes, times) of Electron's renderer stores is unchanged. Cost: a few `stat` calls.
- **Electron data detection**: `Preferences`, `Local Storage`, `Session Storage`, `IndexedDB` or `Partitions` exist
  (Chromium makes them; the new app never does). A new install records "nothing" and never runs again on its own files.
- **Electron running**: checked at every start, also when the migration is done (`AlreadyDone` becomes `Blocked`
  while Electron runs), again after each copy pass, and before `Migrated` is returned. `SingletonLock`
  (`<host>-<pid>`, live process with an app name) or the Windows `lockfile` (open without write sharing) blocks the
  run, in the main folder and in each `local-servers/<id>/` (a server is an Electron process with its own data
  folder). Stale locks: a lock made before the computer started, a lock that names this process, and a lock that is
  older than its process (the process id was used again) are free. A lock of another computer blocks.
- **Crash-safe and idempotent**: one migration lock (`migration/migration.lock`, `File::try_lock`); the journal is
  written atomically (temporary file, sync, rename, sync of the folder) after each step and every 200 files or second of
  the copy. Steps: inventory, snapshot (or copy), databases, secrets, renderer, browser, finish. A stopped run resumes:
  done steps are skipped; the copy goes on from its last verified file; part files are removed; a verified copy is
  checked again (size and time of the source, SHA-256 of the copy) and copied again when either changed. A damaged
  journal is moved aside (`state.json.damaged-<time>`) and a new run starts.
- **Verified copy**: each file goes to `.<name>.cbmigrate-part`, is synced, hashed, compared with the hash of the
  source, then renamed (two tries). Links are made again as links (also links to folders outside, loops and dangling
  links; never followed). `fs::copy` clones on APFS and uses `copy_file_range` on Linux. A file or folder that cannot
  be read fails alone and is named in a warning (copy mode: an error). On macOS each file gets a plain `fsync`; every
  journal save is an `F_FULLFSYNC` (it empties the drive's cache), so no file counts as verified before it is on the
  disk (5 000 files: 3 s, before 36 s).
- **Data that changes during the copy**: after each pass the sources are compared with the plan (size and time); the
  changed files are copied again (up to 3 passes). If the data does not settle, or the disk becomes full, the snapshot
  is given up: the partial snapshot is removed, the report says why, and the run goes on (copy mode: `Blocked`).
- **Never deletes**: only the migration folder is written. Restore moves replaced files aside.
- **Report**: `migration/report.json` and `report.txt` (and each run in the journal): inventory by category, copy
  totals, every database check, sealed values found and opened, renderer keys and backdrops, browser partitions,
  warnings and errors. No secret or stored value is in the report or journal (tested).
- **Follow-up run**: when the Electron app was used again after the migration (a rollback), the next start reads the
  renderer data again under a new run id; the seed adds the keys the new webview does not have. Values changed in
  both apps keep the Tauri value (limit, see below).

### Renderer seed (needs the shell, request below)

`renderer::seed_script(migration_dir, engine::finished_run(data_folder)?, origins)` gives an initialization script for
the main window (only on the app's own origins, for example `tauri://localhost` and `http://tauri.localhost`). At
document start, before the app's scripts, it writes every localStorage value that the new store does not have (user
content first, caches last, so a full WebKit store refuses only caches), then sets the mark
`codebot:migration:renderer-seed`. It then adds the backdrops to IndexedDB `codebot-backdrops` (bytes from the command
`migration_renderer_backdrop {id}`, checked against the manifest hash), posts `changed` on the
`codebot:custom-backdrops` BroadcastChannel, and reports with `migration_renderer_seeded {report}`
(`renderer::confirm_seed`). When the report has no backdrop failures the script is no longer given.

### Rollback

1. Install the last Electron release again. It opens the same folder (it ignores `migration/`). Its renderer data is
   still in its own Chromium store (never changed). App data changed by the Tauri app is in the shared formats.
2. If a file is unreadable for the Electron app: quit both apps and run `codebot-migrate restore-snapshot`. It puts the
   snapshot files back; the current version of each replaced file, and the `-wal`, `-shm`, `-journal` files of every
   SQLite file in the snapshot (also of a database that did not change), go to `migration/before-restore-<time>/`.
   Files that are not in the snapshot stay. It refuses while the Electron app or the new app runs (the new app holds
   `migration/app.lock`, request below), when there is no complete snapshot, and when the snapshot misses files.
   `--force` restores an incomplete snapshot; then a database whose group (`x.db`, `-wal`, `-shm`) misses a file stays
   as it is (`left_alone`). The restore ends with a full flush to the disk.

### Support tool

`codebot-migrate plan` (writes nothing), `run [--copy-to DIR] [--no-snapshot] [--keys system|none]`, `report`,
`restore-snapshot [--force]`, `seed-script --origin ORIGIN`. `--user-data DIR` defaults to the Electron folder of this
user.

## Tests (2026-12-09, this Mac)

`~/Developer/heavy-lock.sh cargo test -p codebot-migrate --offline` (2026-12-10): 65 unit tests and 32 integration
tests (`tests/migration.rs` 13, `tests/failures.rs` 19) pass; `-- --ignored` runs the big database test and the
5 000 file test (both pass). Clippy `-D warnings` with the workspace lints: clean on macOS, and on the Windows and Linux
targets (see "Cross checks"). The shell's `migration::tests` (8) pass with this crate.

- **Real Electron profile** (`tests/fixtures/electron-profile`, 504 KB, recorded by
  `tests/fixtures/record-electron-profile.mjs` with Electron 45.3.0 / Chromium 156, `--use-mock-keychain`, a throwaway
  app name, a temporary folder; no Keychain item was made). Two runs on the same folder, so the stores hold puts,
  changes and deletions over a table and a log; `expected.json` is what Electron itself read back. The Rust readers give
  exactly: 361 localStorage keys code unit for code unit (UTF-16, Latin-1, a lone surrogate, an empty value, a 600 000
  character value by hash, deleted and changed keys), the 2 remaining backdrops (fields, size, SHA-256 of the blob
  files; the deleted one is gone), the 3 persistent cookies of the partition (value, host-only or domain, path, flags,
  SameSite, expiry to the millisecond), and the partition's site localStorage. The unpackaged Electron has the cookie
  encryption fuse off, so these cookies are plain; encrypted cookies (database version 24 with the domain hash) are
  tested with a synthetic database and the OSCrypt keys.
- **Real `safeStorage` output**: the app stores in the tests use the values Electron 45 wrote with `safeStorage`
  (`crates/os/tests/fixtures/safe_storage/electron-macos.json`); all open with the reused (mock) key; obk1 values with
  the key file; the proxy password in `codebot.db`.
- **Full in-place run**: the Electron folder is byte-for-byte unchanged afterwards (SHA-256 of every file before and
  after); the snapshot equals the source; Chromium data, caches, logs, runtimes and locks are not in the snapshot; links
  stay links; the second run is `AlreadyDone`; the seed script is given until the seed is confirmed.
- **Interruption**: stopped after 3 verified files with a part file and a damaged copy left behind; the next run is the
  same run and ends with a complete, verified snapshot. Stopped after each of the 6 steps in turn: the 7th start
  finishes with the full report.
- **Damaged inputs**: a damaged LevelDB table and a cut log (localStorage still read, problems reported), a damaged
  SQLite file (warning), a half JSON store, a missing backdrop blob file (an error: 1 of 2 extracted), a damaged
  journal (kept aside, new run).
- **Copy mode**: blocked with no disk space (nothing lost), then a verified copy whose database row counts equal the
  source's.
- **New install**: nothing to migrate; the app's own `codebot.db` and `Local State` do not start a migration later.
- **Follow-up run** after the Electron app was used again; **restore** of the snapshot with the replaced files kept.
- **Big database**: 200 MB (`codebot.db` plus WAL, 60 000 rows): 15 s in a debug build (hashing and `quick_check`).
- **Unicode paths**: every integration test runs below `Ünïcødé 用户 😀/CodeBot`; names that are not UTF-8 are
  tested on Linux (APFS refuses them; `fsutil::RelPath` keeps raw bytes and Windows UTF-16 units).
- **Paths of all three systems**: unit tests of `paths.rs` for macOS, Windows (`%APPDATA%`, `%LOCALAPPDATA%`) and Linux
  (`XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, `XDG_DATA_HOME`, defaults); lock rules (POSIX and Windows).
- Windows and Linux builds: see "Cross checks" at the bottom.

## Review REV-MIG (2026-12-10)

Gaps found, and what changed:

| Gap | Fix | Test (`tests/failures.rs` unless named) |
|---|---|---|
| A journal write, lock or folder failure before the snapshot gave `Interrupted`, so the app started on data with no snapshot (a later run then snapshotted changed data) | `Blocked` until the snapshot step is done | `a_journal_that_cannot_be_written_before_the_snapshot_keeps_the_folder_closed` (fails after 0 to 3 writes), `a_read_only_data_folder_keeps_the_app_out_until_it_can_be_written`, `after_the_snapshot_a_failure_lets_the_app_start_and_the_next_start_finishes` |
| A panic in a step or in `run` ended the shell's thread; the shell then started the app | `catch_unwind` per step (recorded in the report, the run goes on) and around `run` | `a_step_that_fails_inside_is_recorded_once_and_the_run_goes_on`, `an_internal_error_outside_the_steps_keeps_the_folder_closed_until_the_snapshot_is_made` |
| A full disk during the snapshot left a partial snapshot that restore used | the snapshot is given up and removed; restore refuses | `a_full_disk_during_the_snapshot_leaves_no_partial_snapshot_and_the_app_starts` |
| One unreadable subfolder stopped the whole plan | the plan skips it with a warning | `an_unreadable_folder_or_file_does_not_stop_the_migration` |
| The Electron lock was checked only before the first run: Electron started after a migration, or during the copy, was not seen | checked at every start, after each pass and at the end | `a_running_electron_app_or_server_process_blocks_every_start_also_after_the_migration`, `an_electron_app_that_starts_during_the_snapshot_keeps_the_folder_closed_until_it_quits` (a real process named "CodeBot") |
| Server processes (`local-servers/<id>/`) were not checked; their sealed values were opened with the main key file | lock check and secrets check per server folder | the same test, `server_data_folders_and_links_are_handled` |
| Stale locks after a crash: own process id, a lock from before the restart, a process id used again | free | unit tests in `electron_lock.rs` |
| A file changed during the copy gave a snapshot of mixed times | copy passes; data that does not settle gives up the snapshot | `a_file_written_during_the_copy_is_copied_again`, `a_file_that_keeps_changing_gives_up_the_snapshot` |
| A damaged journal with a snapshot on disk: a new run overwrote the first snapshot | the old snapshot is kept; the run is a follow-up | `a_damaged_journal_never_lets_a_new_snapshot_replace_the_first_one` |
| Restore: used an incomplete snapshot; kept a stale `-wal` of an unchanged database (SQLite would apply it); ran while the new app ran | refused; side files moved aside; `app.lock` | `restore_refuses_while_the_new_app_runs_and_moves_a_stale_wal_aside`, `a_forced_restore_of_an_incomplete_snapshot_leaves_incomplete_databases_alone` |
| Going back to Electron and forward again | the first snapshot stays; a follow-up run | `going_back_to_the_electron_app_and_forward_again_keeps_the_first_snapshot` |
| Read-only files: Windows refused to rename over a read-only copy and to sync it | made writable for the rename and sync (Windows code type-checked only, never run) | `read_only_app_files_are_snapshotted_and_restored`, `copy.rs` unit test (macOS) |
| Keychain denied | the run finishes with a warning; nothing opens with the OS key; no value in report or journal | `keychain_access_denied_finishes_without_opening_or_leaking_anything` |
| Opened secret values stayed in memory; `Cookie`'s `Debug` printed the value; pictures were read whole | the plain text is overwritten; `Debug` gives only the length; binary files are skipped after 4 KiB | unit tests in `secrets.rs`, `cookies.rs` |
| A database that could not be copied for its check was called damaged | "not checked" | `sqlite_check.rs` unit test |
| The seed counted as done from a window without localStorage | done only when localStorage was written (`localSeeded`) | `renderer.rs` unit test; Node run of the script |
| Scratch copies of databases and cookie stores stayed after a stopped run | removed after every run | `after_the_snapshot_a_failure_...` |
| 7 ms per file on macOS (two `F_FULLFSYNC`) | plain `fsync`, full flush per journal save | `many_small_files_are_snapshotted_in_reasonable_time` (ignored; 3.4 s) |
| Damaged Chromium stores | 300 random damages of the fixture's LevelDB files; the readers never panic | `damaged_chromium_stores_never_stop_the_readers` |

Copy mode makes its target folder private (0700). `tests/common/mod.rs` holds the shared fixtures and `FakeApp` (a
copy of the test program named "CodeBot" with a `SingletonLock`).

## Limits and open points

- Renderer values changed in both apps keep the Tauri value after a follow-up run (only missing keys are added).
- The partitions' cookies are read, not yet set in the Rust browser (request to BR). Site localStorage and IndexedDB
  of the partitions are listed, not moved (Chrome profile formats differ; the sign-in cookies matter most).
- The Tauri webview paths in the inventory are from the Tauri and wry sources, not yet seen on a machine.
- The snapshot is taken once (first run); a follow-up run does not take a new one.
- Startup time: the snapshot reads each app file twice (hash of source and copy); the shell shows "Updating your data"
  after 1 s. About 0.7 ms per small file and 15 s per 200 MB database (debug build).
- WebKit's localStorage quota (about 5 MB per origin) is smaller than Chromium's: very large values are refused and
  named in the seed report (user content is written first).
- The Keychain account "OpenBot Code Key" is read, and the legacy account "CodeBot" only when it is missing
  (`codebot_os::safe_storage::keychain`, read only). A value sealed with a key that is gone (for example under an
  older app name) stays as it is and is counted as not opened.
- A downgrade to Electron after the Tauri app raised a database's `user_version` needs the snapshot restore (the old
  app does not open a newer schema).
- A lock whose process is still alive and named like the app (for example a dev "Electron" with a reused id that
  started before the lock) blocks the start until the lock is removed.

## Requests

- **CORE3** (added to `integration-health.md`): identifier `app.codebot.desktop` (after the user confirms); data folder
  `CODEBOT_USER_DATA` > `--user-data-dir` > `codebot_migrate::paths::electron_user_data(Os::current(),
  &Env::from_process(), None)` in `main.rs` `user_data_dir()` (and the core's `services_config`); call
  `codebot_migrate::run` in `setup` before `Core::start` and stop on `Blocked`; the init script and the two commands
  for the renderer seed; re-apply the login item from `codebot-app-behavior-preference-v1.json`; window state from
  `codebot-main-window-state-v1.json`; Cargo.lock gains `codebot-migrate` (no new external crates).
- **BR**: import the cookies of each `Partitions/codebot-browser*` folder into `codebot-rust-browser` once
  (`codebot_migrate::browser_profiles::import_cookies`, CDP `Network.setCookies`; a host-only cookie needs `url` and
  no `domain`), and record that it ran. Done by REV-BD (2026-12-09): `crates/browser/src/cookie_import.rs`, see
  `p4-browser.md` "From MIGRATE".
- **CORE3 (2026-12-10, REV-MIG)**, added to `integration-health.md`: a neutral `Blocked` message (not only "quit the
  other app"); an "Open anyway" choice for a lock of another computer (`electron_lock::check` gives `OtherHost`; run
  again with `ignore_electron_lock`); hold `engine::hold_app_lock(data)` while the app runs; never make a Chromium
  `SingletonLock` in the data folder or in `local-servers/<id>/`. Done by CORE3 on 2026-12-10 (all five items; see
  "REV-MIG" in the Served list of `integration-health.md`).
- **Updater / last Electron release**: the last Electron release must not start while the Tauri app runs on the same
  folder (Tauri single-instance lock), and its update feed must install the Tauri build (same bundle id and team on
  macOS, so Squirrel.Mac accepts it).

## Cross checks (2026-12-09, again 2026-12-10)

- `cargo clippy -p codebot-migrate --offline --all-targets -- -D warnings`: clean on `aarch64-apple-darwin`,
  `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu` (the two cross targets type-check only: a stub C compiler
  and a stub `pkg-config` stand in for the bundled SQLite and the X11 probe; nothing ran there). Formatting follows the
  repository (no rustfmt config; 120 columns).
- Seed script in Node 24 with fake `localStorage` (quota), IndexedDB, `BroadcastChannel` and Tauri `invoke`, on a run
  of the support tool over a copy of the fixture: 361 keys equal to the extraction (lone surrogate included), an
  existing key kept, 2 backdrops stored with the right type, size, SHA-256 and fields, `changed` posted, the report
  sent; a 1 MB quota refuses only the 600 000 character value; the second run does nothing (`alreadySeeded`); a page of
  another origin gets nothing. Again on 2026-12-10 with `localSeeded`: the same results, and a window whose
  localStorage throws reports `localSeeded: false` (the next window seeds).
- Not done: a run on real Windows and Linux machines, and in the Tauri shell itself (it waits for the CORE3 request).
