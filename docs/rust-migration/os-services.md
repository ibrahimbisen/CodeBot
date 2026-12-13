# OS services (S4): what the Rust crate `codebot-os` covers

Crate: `crates/os` (lib `codebot_os`, bin `codebot-os-host`). TS adapter: `src/main/rust-bridge/os.ts` (flag `CODEBOT_RUST_OS`, off by default).
Host protocol: line JSON on stdin/stdout. Request `{id, method, params}`, reply `{id, ok, result | error:{code,message}}`,
launcher events pushed as `{event:"launcher", payload:{kind:...}}`. Methods are in `crates/os/src/host.rs`.

## Secrets: how the app stores them today
There is no keytar and no named keychain entry per secret. Secrets are opaque blobs inside the app's own files (vault,
connector stores, MCP OAuth, browser proxies, ingress queue key), encrypted by `src/main/secret-storage-cipher.ts`:

| Blob | Where used | Rust |
| --- | --- | --- |
| `obk1` + iv + tag + ciphertext, AES-256-GCM, key in `<userData>/secret-storage.key` (base64, 0600) | Linux always; macOS when Keychain is unavailable | `KeyFileCipher`: byte-identical (golden test) |
| `v10` AES-128-CBC (Electron safeStorage, macOS). Key = PBKDF2-SHA1(Keychain password, "saltysalt", 1003). Keychain item: service `OpenBot Code Safe Storage`, account `CodeBot` | macOS default | `OsCrypt::macos_from_password` + `keychain_safe_storage_password` (golden test against Node-made blob) |
| `v10`/`v11` CBC, 1 iteration, password `peanuts` or Secret Service password | Linux safeStorage (old blobs) | `OsCrypt::linux_*`; Secret Service lookup is NOT done (keyring crate cannot query by Chromium's attributes) |
| `v10` + nonce + AES-256-GCM, key DPAPI-wrapped in `<userData>/Local State` (`os_crypt.encrypted_key`, "DPAPI" prefix) | Windows | `OsCrypt::windows_from_master_key` given the raw key. DPAPI unwrap needs Win32 FFI (unsafe, denied workspace-wide): do it in the shell or a small allow-unsafe module |

So existing secrets stay readable with no migration if the Rust side reads the same files and key sources.
New Rust-owned secrets use `KeyringStore` (keyring crate: Keychain / Credential Manager / Secret Service via the `linux-native` keyutils feature; switch to `sync-secret-service` for persistence on Linux when a libdbus build is OK) with a service name the caller picks.
Also ported: the macOS read of Claude's own sign-in (`Claude Code-credentials<suffix>`, account = user) with the same hex-decode rule as `claude-stored-sign-in.ts`.
Tests use service `codebot-os-test-service-delete-me` and delete the entry; gated by `CODEBOT_OS_KEYRING_TESTS=1`.

## All koffi uses
| File | Native call | Class | Plan |
| --- | --- | --- | --- |
| `src/backend/claude-stored-sign-in.ts` | advapi32 `CredReadW`/`CredFree` (Windows Credential Manager, chunked `#m`/`#n` entries) | simple | `keyring::Entry::new_with_target(target, ..)` on Windows (not wired: untestable here), or windows-sys; mac read already ported |
| `src/main/windows-short-path.ts` | kernel32 `GetShortPathNameW` | simple | windows-sys, needs unsafe; tiny module in the shell crate |
| `src/main/windows-session-state.ts` | wtsapi32 `WTSQuerySessionInformationW` (disconnected RDP session) | simple | windows-sys in the shell crate (unsafe) |
| `src/main/windows-topmost-keeper.ts` | user32 `GetWindow`, `GetWindowLongW`, `IsWindowVisible`, `SetWindowPos`; dwmapi `DwmGetWindowAttribute` | needs window handles | shell (Tauri window raw handle + windows crate) |
| `src/main/mac-panel-activation.ts` | libobjc `objc_msgSend` (`_setPreventsActivation:`, accessibility subrole) on the NSWindow | needs window handle + private API | shell (objc2) |
| `src/main/linux-x11-activation.ts` | libX11 `XSendEvent` `_NET_ACTIVE_WINDOW` | needs window id | shell (x11rb, pure Rust) |
Electron `powerMonitor`, `Notification`, `safeStorage` are not koffi; see below.

## Other services in this crate
- `launcher.rs`: port of `process-launcher-host.ts` (same `spawn/stdin/stdin-end/kill` and `stdout/stderr/error/exit` vocabulary, base64 data), env is cleared and replaced like `spawn(env)`. Added: `group` (own process group), `kill-tree` (SIGTERM group, SIGKILL after 2 s; Windows `taskkill /T /F`), `shutdown` kills all. Windows code paths compile-gated and NOT run here.
- `resource.rs`: `parsePsOutput`, `providerTrees`, `deviceClass` ported with golden tests recorded from the TS (`tests/golden/record.mjs`); sysinfo-based process list works on Windows too (TS has no Windows provider tree). Electron `getAppMetrics`, window heap (CDP), event-loop delay, render-process-gone stay in the shell.
- `idle.rs`: `user-idle` crate for `getSystemIdleTime`. 
- `notify.rs`: `notify-rust` show; settings URLs table.
- `node_spawn.rs` (+ `node_spawn/windows.rs`, written by WS on the manager's direction): Node's Windows spawn with the C runtime's handle table (`STARTUPINFO.lpReserved2`), so a child gets descriptors above 2 the way `child_process.spawn` gives them (the control pipe of a local server is descriptor 3; caller `crates/workspace/src/children.rs`). The table, argument quoting, environment block and program lookup are plain functions with unit tests on every platform; the Windows part (`tests/node_spawn.rs`) runs on Windows only. Details: `status/p2-workspace.md`.

## Left for the Tauri shell (not in this crate)
- Notifications: click/close/failed callbacks and the retained set, macOS permission prompt (needs the signed bundle), Windows AUMID, `isSupported` on mac/win. The `desktopAgentEventLevel` filter stays TS until agent events move.
- Idle/power: suspend/resume/shutdown events, screen-locked state (`getSystemIdleState === "locked"`), Linux Wayland own-window idle fallback.
- Tray, deep links (single-instance + `codebot://` registration), updater, windows/dock/panel behaviour, the koffi window calls above.

## Contract additions needed (crates/contracts generator is not mine to extend)
No existing IPC group covers these host methods. When the shell wires them, add endpoint groups: `os.secrets.*` (keyring get/set/delete, keyFile encrypt/decrypt), `os.notify.show`, `os.idle.seconds`, `os.launcher.*` (request + event stream), `os.resource.*`.
The launcher request/event types already exist in TS (`process-launcher-protocol.ts`); only the base64 `data` encoding differs from `Uint8Array`.
