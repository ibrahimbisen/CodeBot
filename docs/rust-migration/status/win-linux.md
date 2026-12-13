# Windows and Linux readiness (WIN-LINUX)

Scope: the Rust workspace (`crates/*`) type-checks for Windows and Linux, and CI builds and tests it on
`windows-latest`, `ubuntu-latest` and `macos-latest`. Nothing here ran on a real Windows or Linux machine: this Mac
can only type-check (`cargo check --target`), and CI runs only after the user pushes `rust-rewrite`.

## Handoff (2026-12-10)

Done:
- rustup targets `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu` are installed (`rustup target add` worked).
- Full workspace type-check for both targets (`--all-targets`, all workspace crates (39 at the first run; `team-webrtc` is new)). Errors filed to their owners in
  `integration-health.md` (WIN-LINUX entries, 2026-12-10). No crate without a stream had an error, so WIN-LINUX
  changed no Rust code.
- CI: `rust.yml`, `rust-contracts.yml` and `rust-shell-package.yml` changed (commits 6d0eb376f, 28669d5ad and
  the one that adds this line).
  `release.yml` is untouched. No workflow uses a secret.

Next steps, in order:
1. Owners fix the Windows errors (below). Then rerun the Windows check (command below) and file anything new.
2. Push `rust-rewrite` (the user). Read the first CI run of `Rust` (Windows and Linux jobs), fix or file each
   failure. Expect small fixes: these jobs never ran.
3. When a platform's `test` job is green once, remove `experimental: true` for it in `rust.yml` (two places:
   `test` and `stage`), so a red run blocks again.
4. Run `rust-shell-package.yml` by hand (manager's decision: by hand only; GitHub shows the button once the file
   is on the default branch) and check the installers: NSIS, AppImage and deb. They are unsigned.
5. Real runs on the machines: start the app on Windows (Windows PC from HANDOFF.md, needs the user's setup) and on
   Linux (WSL2 or a VM). Type-checks and unit tests do not cover windows, tray, WebView2/WebKitGTK, key store or
   single instance.
6. Windows code signing (no certificate secret yet) and the Linux packages in `release.yml` (not in scope here).
7. Velm on Linux: HANDOFF decision "Mac + Windows first, Linux later". `codebot-velm-host` compiles on Linux and
   does not start velmd there.

## What type-checks, per target

Checked on 2026-12-10 against the shared tree (`cargo check --workspace --all-targets --target <t> --locked
--keep-going`, lane 4).

| Crate(s) | Windows (`x86_64-pc-windows-msvc`) | Linux (`x86_64-unknown-linux-gnu`) |
| --- | --- | --- |
| 34 crates: account, app-services, bridge, browser, browser-spike, catalog, claude, cloud-sync, connectors, contracts, db, host, host-admin, line-json, local-server, messaging, messaging-app, migrate, os, provider-admin, providers, remote, runtime, servers, services, team, velm-host, velm-tools, voice, whatsapp, workflow-app, workflows, workspace, workspace-app | clean (some Windows-only warnings, filed) | clean |
| `codebot-core` | clean (checked in a scratch copy with the 3 errors below patched; in the real tree it waits for them) | clean |
| `codebot-agent-host` | error: `providers/cli.rs:277` `process_group` (AGENT-PROV); test `mailbox_store.rs` unix permissions (AGENT-MAILBOX) | clean (test `lifecycle.rs:88` failed mid-edit, fixed by its owner since; not platform) |
| `codebot-app-catalog` | error: `custom_agents/command.rs:110` (CATALOG) | clean |
| `codebot-mcp` | test error: `shapes.rs:472/497` unix permissions (AGENT-ATTN) | clean |
| `codebot-tauri-shell` | error: `features/crash_note.rs:112` `WriteFile` needs feature `Win32_System_IO` (CORE3 + SHELL-FEAT); build script: `icons/icon.ico` missing (CORE3) | clean (`features/protocols.rs:257` failed mid-edit, fixed by its owner since; not platform) |

Rechecks: Windows at about 04:55 (`check-windows-5`): the filed Windows errors are all still open; nothing new is
Windows-only. Linux at about 05:15 (`check-linux-3`): no Linux-only error. The errors in that run (browser
`app/sessions.rs:229`, claude `agent/mod.rs`, host `api_routes/agent_view.rs:132`, workflow-app `db.rs:60`, the new
crate `team-webrtc`) have no `cfg` around them and are edits in progress on every OS.

Not platform errors: `tauri-shell/src/features/protocols.rs:257` (a `match` of `Option` arms with an `Answer`
fallback) and `agent-host/tests/lifecycle.rs:88` (`removal::agent_browser_session_key` missing) have no `cfg` around
them; both files were edited by their owners after the check (04:35 and 04:41) and now read correctly.

### How the check works on this Mac (and its limit)

The Rust code is type-checked for real. The C parts of dependencies (ring, aws-lc-sys, bundled SQLite, blake3, psm)
and the Linux system libraries (GTK, WebKitGTK, libsoup, D-Bus, X11) are not available for the other targets here,
so their build scripts get stubs (all in `$OBC/tools/win-linux/`):
- `fake-tools/fakecc` (linked as `cl`, `lib`, `ml64`, `nasm`, `x86_64-linux-gnu-gcc`, ...): a fake C compiler,
  assembler, archiver and resource compiler that writes empty files. `cargo check` never links, so they are never used.
- `pc-linux-stub/*.pc`: pkg-config files with version 99.0 for each Linux library.
- `stub-icon.ico`: an icon given through `TAURI_CONFIG`, because `icons/icon.ico` is missing (filed).

So a C, linking or packaging problem on the real platform can still show up only in CI. Without the stubs only 9
crates (Windows) and 8 crates (Linux) are reached.

Commands (one at a time, lane 4, from `$OBC/repo`, after `. $OBC/tools/env.sh`; `F=$OBC/tools/win-linux/fake-tools`):

```sh
# Windows
PATH="$F:$PATH" CC_x86_64_pc_windows_msvc=$F/cl CXX_x86_64_pc_windows_msvc=$F/cl AR_x86_64_pc_windows_msvc=$F/lib \
  TAURI_CONFIG="{\"bundle\":{\"icon\":[\"$OBC/tools/win-linux/stub-icon.ico\",\"icons/icon.png\"]}}" \
  HEAVY_SLOT=4 $OBC/tools/heavy.sh cargo check --workspace --all-targets --target x86_64-pc-windows-msvc --locked \
  --keep-going --message-format=json > $OBC/logs/win-linux/check-windows-N.json
# Linux
PATH="$F:$PATH" CC_x86_64_unknown_linux_gnu=$F/x86_64-linux-gnu-gcc CXX_x86_64_unknown_linux_gnu=$F/x86_64-linux-gnu-gcc \
  AR_x86_64_unknown_linux_gnu=$F/x86_64-linux-gnu-ar PKG_CONFIG_ALLOW_CROSS=1 \
  PKG_CONFIG_LIBDIR=$OBC/tools/win-linux/pc-linux-stub PKG_CONFIG_PATH= PKG_CONFIG_SYSROOT_DIR=/ \
  HEAVY_SLOT=4 $OBC/tools/heavy.sh cargo check --workspace --all-targets --target x86_64-unknown-linux-gnu --locked \
  --keep-going --message-format=json > $OBC/logs/win-linux/check-linux-N.json
# Per crate: ok / ERR / not reached, then the errors
python3 $OBC/tools/win-linux/summarize.py $OBC/logs/win-linux/check-windows-N.json
```

Logs of this round: `$OBC/logs/win-linux/check-windows-{1..4}` and `check-linux-{1,2}` (4 = core and shell in the
patched scratch copy `$OBC/tmp/win-linux/tree`, a throwaway rsync of the repo, not a branch; recreate it with
`rsync -a --delete --exclude .git --exclude node_modules --exclude .codebot-build --exclude target --exclude staging`).

## macOS-only by design

No crate is macOS-only: none has a crate-level `cfg` or `compile_error!`, and all 39 crates type-check for Linux.
macOS-only code sits behind `cfg(target_os = "macos")` inside crates (26 files in `tauri-shell`, 7 in `os`, 1 in
`migrate`: island/dock/PiP overlays, AppKit glue, Keychain, quit on the main queue) with Windows and Linux branches
or stubs next to it. Deliberately not on Linux yet: Velm (velmd is not started on Linux).

## What CI covers

`rust.yml` (pull requests to `main`, pushes to `rust-rewrite`, by hand; paths `crates/**`, `Cargo.*`,
`rust-toolchain.toml`, `vendor/tauri-runtime-wry/**`, the stage scripts):
- `test` on macOS, Windows and Linux: `cargo test --workspace --locked --no-run`, then
  `cargo test --workspace --locked --no-fail-fast` (Linux under `xvfb-run -a dbus-run-session`). Debug info off
  (disk), Linux frees disk space first, Windows enables long paths, timeout 150 min. Linux libraries (from
  `cargo tree --target x86_64-unknown-linux-gnu`): `pkg-config libx11-dev libxss-dev libdbus-1-dev libssl-dev
  libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libsoup-3.0-dev xvfb
  xauth dbus-x11`. Windows and Linux are `experimental` (shown red, do not block) until they pass once. Tests that need
  Chrome (`CB_BROWSER_ROOT`), velmd (`VELMD_BIN`) or the real key store (`CODEBOT_OS_KEYRING_TESTS`) skip
  themselves; `providers/tests/ts_compare.rs` runs where Node is on the runner (all three images have it).
- `cross-check`: from Ubuntu, `cargo check --target x86_64-pc-windows-msvc --all-targets` of the crates without C
  code (os, bridge, claude, contracts, line-json, velm-host, workflows, workspace-app). Blocking.
- `linux-secret-service`: the Secret Service tests against a real D-Bus and gnome-keyring (unchanged).
- `stage`: builds and stages the helper binaries per OS (now with the full Linux library list and long paths).

`rust-contracts.yml`: the generator check runs once on Linux (Bun); `cargo test -p codebot-contracts` now runs on
macOS, Windows and Linux.

`rust-shell-package.yml`: installers per OS (dmg, NSIS, AppImage + deb), unsigned. The `signed` input and every
secret are gone. Adds `build-essential file patchelf` on Linux and `APPIMAGE_EXTRACT_AND_RUN=1` for linuxdeploy.
It starts by hand only (manager's decision, 2026-12-10). A by-hand workflow can be started only once it is on the
default branch, and none of the three Rust workflows is on `codebot/main` yet. Its Windows build needs
`icons/icon.ico` first (filed to CORE3).

Things to know before the first push:
- The macOS `test` job blocks and now covers the whole workspace, so it is red (and `stage` is skipped) as long as
  any crate or test in the shared tree is red on macOS.
- The path filters of `rust.yml` cover `crates/**`, Cargo files, `vendor/tauri-runtime-wry/**` and the stage scripts,
  but some Rust tests read `../../src`, `../../packages` and `../../tests` (TypeScript sources and fixtures): a change
  only there does not start `rust.yml`.

Not verified: no workflow ran. The YAML parses (`yaml` package); `actionlint` is not installed here.

## Review of the Windows and Linux branches against Electron (2026-12-10, code reading)

Filed in `integration-health.md` (WIN-LINUX, "review of Windows/Linux behaviour"):
- The shell is a console program on Windows (no `windows_subsystem = "windows"` in `tauri-shell/src/main.rs`): a
  console window opens next to the app (CORE3).
- Child programs without CREATE_NO_WINDOW where Electron passes `windowsHide: true`: stdio MCP servers
  (`mcp/src/stdio.rs:135`), the MCP probe's `taskkill` (`mcp/src/probe.rs:369`), CLI version reads
  (`agent-host/src/providers/cli.rs:446`), `bw` (`services/src/bitwarden.rs:77`), the PowerShell font list
  (`core/src/channels/app/fonts.rs:49`) and `ipconfig` for the Tailscale check (`core/src/channels/app/network.rs:31`,
  Electron reads the interfaces without a program).
- Packaging: the Tauri bundle has none of Electron's Windows/Linux extra resources (remote desktop runtime and
  service, cua-driver, the AppArmor profile, the hosting scripts).

Checked and matching Electron: data folder paths (`codebot_migrate::paths`), single instance per data folder (named
pipe / socket in `$XDG_RUNTIME_DIR`), `codebot://` registration (Linux always, Windows packaged only; Linux through the
AppImage desktop entry), launch at login (Windows `Run` + `StartupApproved`, Linux autostart entry), `.cmd`/`.bat`
CLIs through `ComSpec`, process trees killed with System32 `taskkill /T /F` (providers, claude, browser with a job
object), Windows notifications app id.

Second pass (2026-12-10), also matching Electron, nothing to file:
- Secret storage: the core passes `linux_backend: None` (`core/src/channels/mod.rs:252`), so `os/src/safe_storage.rs:333`
  picks the backend as Chromium does plus Electron's `configureLinuxPasswordStore` (`keyring::app_backend`: a desktop
  that Chromium maps to "basic" gets gnome-libsecret); KWallet 4/5/6 and Secret Service over D-Bus; the app name
  "CodeBot" (`APP_NAME`) as Electron's `app.getName()`. Windows: the `Local State` key under DPAPI in the data
  folder (`safe_storage/local_state.rs`), no key file (Electron's key file fallback is macOS/Linux only).
- Linux tray: no left-click handling (`tray.rs:144-158`, the release `Click` event); with AppIndicator neither Electron
  nor Tauri gets a click there, so both rely on the menu's Open item. Icon 32 px on Linux, 16 pt on Windows, as
  `background-tray.ts:94`.
- Voice: the runtime is `<resource_dir>/voice` (`core/src/channels/voice.rs:64`); Windows loads sherpa-onnx with
  `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR` so `onnxruntime.dll` is found next to it (`voice/src/host/sherpa.rs:417`); Linux
  relies on the `$ORIGIN` search path that `prepare-voice.ts` writes.
- Browser engine lookup: Electron already uses this same Rust code (`src/main/rust-bridge/browser.ts`), so parity holds
  by construction (`browser/src/download.rs:286`: Program Files, Program Files (x86), LocalAppData on Windows; PATH
  names and `/opt` folders on Linux, Snap and Flatpak launchers skipped).

## Packaging list for later: extra resources per platform (Electron vs Tauri)

Nothing is built now. Electron (`electron-builder.yml`) puts these next to the app (`process.resourcesPath`); the
Tauri bundle (`crates/tauri-shell/tauri.release.conf.json`, `bundle.resources`) has only `voice/` and the live editor.
The core finds them under Tauri's `resource_dir()` (`main.rs:308`, the same folder as `process.resourcesPath`).

| Resource (Electron `from` -> `to`) | macOS | Windows | Linux | Read by (TS) |
| --- | --- | --- | --- | --- |
| `build/remote-desktop-runtime` -> `remote-desktop-runtime` | yes | yes | yes | `remote-desktop-runtime-artifact.ts:30` (`<res>/remote-desktop-runtime/<platform>/<arch>`) |
| `build/remote-desktop-service` -> `remote-desktop-service` | - | yes | - | remote desktop service (Windows) |
| `build/cua-driver/<os>/<arch>` -> same | `darwin/${arch}` | `win32/x64` | `linux/${arch}` | `cua-driver-artifact.ts:59` (`<res>/cua-driver/<platform>/<arch>/<name>`) |
| `build/linux/codebot.apparmor` -> `linux/codebot.apparmor` | - | - | yes | the AppArmor profile for Ubuntu's user-namespace rule |
| `scripts/hosting` (without `*.ts`) -> `hosting` | - | - | yes | the hosted/server scripts (`codebot-hosted-*`, `codebot-container`, ...) |

Tauri entries to add (Tauri 2 merges `tauri.<platform>.conf.json` into the base config by itself, and `bundle.resources`
in its map form merges key by key, so each platform file adds only its own lines; a folder source ends with `/`):

```jsonc
// crates/tauri-shell/tauri.windows.conf.json
{ "bundle": { "resources": {
  "../../.codebot-build/tauri-resources/remote-desktop-runtime/": "remote-desktop-runtime/",
  "../../.codebot-build/tauri-resources/remote-desktop-service/": "remote-desktop-service/",
  "../../.codebot-build/tauri-resources/cua-driver/": "cua-driver/"
} } }
// crates/tauri-shell/tauri.linux.conf.json
{ "bundle": { "resources": {
  "../../build/linux/codebot.apparmor": "linux/codebot.apparmor",
  "../../.codebot-build/tauri-resources/hosting/": "hosting/",
  "../../.codebot-build/tauri-resources/remote-desktop-runtime/": "remote-desktop-runtime/",
  "../../.codebot-build/tauri-resources/cua-driver/": "cua-driver/"
} } }
// crates/tauri-shell/tauri.macos.conf.json (macOS has the same gap)
{ "bundle": { "resources": {
  "../../.codebot-build/tauri-resources/remote-desktop-runtime/": "remote-desktop-runtime/",
  "../../.codebot-build/tauri-resources/cua-driver/": "cua-driver/"
} } }
```

Why a staging folder (`.codebot-build/tauri-resources/`, as `stage-voice-runtime.ts` does for voice): Tauri has no
`${arch}` and no `filter`. A stage step copies `build/cua-driver/<os>/<arch>` to `tauri-resources/cua-driver/<os>/<arch>`
(so the runtime path stays `<res>/cua-driver/<platform>/<arch>`), `build/remote-desktop-runtime` and
`build/remote-desktop-service` as they are, and `scripts/hosting` without `*.ts`. A missing source stops `tauri build`,
so each platform file must only name what that platform's stage made. The Rust side must look these up under
`resource_dir()` the same way the TS does (check the remote desktop and cua-driver ports when they land).

Other `extraResources` of Electron that the Tauri bundle does not have yet (every platform): `resources/managed-skills`,
`resources/plugin-catalog`, `resources/agent-import`, `resources/cli`, `resources/agent-runtime`, `build/rust-bin` ->
`bin` (the sidecars; the Tauri shell has the core in process), the variant icons and `build/logo-colors` -> `icons/`, the
licence files -> `licenses/`, and on macOS the tray images `build/macos/tray` -> `icons/tray`. Owner: CORE3 (packaging).

## What only a real Windows or Linux run can prove (in order)

1. The app starts and shows its window: WebView2 on Windows (runtime present, user data folder), WebKitGTK 4.1 on
   Linux (X11 and Wayland, the WebKitGTK sandbox under Ubuntu's AppArmor user-namespace rule).
2. No console windows: the GUI subsystem fix, then each child program (MCP servers, CLIs, helpers).
3. Data: the Electron folder is found and migrated (`%APPDATA%\CodeBot`, `~/.config/CodeBot`), secrets decrypt
   (DPAPI + `Local State` on Windows; Secret Service or KWallet on Linux, and the "basic" fallback with no keyring).
4. Agents: provider CLIs found on PATH and in the npm/pnpm/bun folders, `.cmd` launchers, stop and kill of process
   trees (job object / `taskkill /T`), the login shell environment on Linux.
5. Single instance and `codebot://` links: a second start hands over, a link click starts or reaches the app
   (registry on Windows, `xdg-mime` / desktop entry on Linux).
6. Tray, notifications (Windows toast app id, Linux D-Bus), launch at login, power events (sleep, wake, shutdown).
7. Installers: NSIS per-user install and uninstall, AppImage (desktop entry, update path), deb dependencies.
8. Voice runtime (sherpa-onnx libraries load, `$ORIGIN` on Linux), the agents' browser (Chrome/Edge lookup on Windows,
   Chrome/Chromium on Linux), and the Windows-only remote desktop pieces once they are packaged.

## Remaining Windows and Linux work, in order

1. Windows compile errors (filed 2026-12-10, still open at the 05:00 recheck): AGENT-PROV `process_group`, CATALOG
   `where_exe`, AGENT-ATTN mcp test, AGENT-MAILBOX test, CORE3 `icon.ico` + `Win32_System_IO`. Then recheck
   `codebot-tauri-shell` for Windows: more errors can hide behind the import error.
2. CORE3: the GUI subsystem attribute; then the CREATE_NO_WINDOW fixes by their owners (list above).
3. Windows-only warnings (filed): `POLL_MS`, `STOP_GRACE`, test imports in catalog, providers, services, remote;
   `linux_desktop.rs` `hidden`; Linux-only `test_compat.rs` `json`.
4. First CI run: fix the Windows and Linux test failures; then drop `experimental`.
5. Packaging: Windows/Linux extra resources in the Tauri bundle; installers from `rust-shell-package.yml`.
6. The real-run list above.
7. Signing for Windows; Linux packages in the release; Velm on Linux.
