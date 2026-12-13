# Velm into CodeBot (Rust/Tauri): study and plan

Status: plan only, nothing built. Not committed. Written 2026-12-08. Source files in the Velm folder are cloud-only (dataless), so I read only README, CLAUDE.md, Cargo.toml and docs/01-architecture.md and did not force a tree download. "Unverified" marks anything not read.

## 1. Velm summary

- What it is: a native infinite-canvas board app (Miro alternative), macOS first, plus a browser client. v0.1.0 installed (workspace version in source 1.1.0), bundle id com.ibrahimbisen.velm, 26 MB.
- Features: many boards in tabs, folders, stars, cross-board search, recently deleted; pen/eraser, 41 shapes, connectors; sticky notes, text, titles with a real caret; tables, kanban, mind maps, bar/line/pie charts; link cards, images (shared blob store); Miro clipboard/.rtb import; export PNG/PDF/SVG/CSV; undo; snapping. Installed bundle also ships `velm-agent-cli` (0.8 MB) and `velm-mcp` (2.4 MB): agents can read and write boards through an MCP server and a CLI (the data folder has an `agents/` dir with `.jsonl` session files). The "Agent Canvas" UI is archived in `archive/`.
- Stack: NOT Tauri, NOT a webview. Pure native Rust: `winit 0.30` window, `wgpu 30` (Metal/DX12) canvas, `egui 0.35` chrome drawn through its own renderer (egui-wgpu deliberately not used), `cosmic-text` text, `loro 1.13.7` CRDT document, `rusqlite 0.39` (bundled), `rstar` spatial index, `muda` native menu, `rfd` dialogs, `arboard` clipboard. A separate `vellum-web` crate compiles to wasm32+WebGPU and is served by `velmd` (HTTP, accounts) for the browser client; `web/` holds plain JS/HTML (boards.js, chrome.js, ...), no React.
- Crates (21, named `vellum-*`, product named Velm): app, chart, connect, doc, export, flow, import, ink, link, mindmap, project, render, scene, search, shapes, store, table, text, ui, web, velmd. Plus the packaging scripts (`build.py`, `scripts/make-app.sh`).
- Size: LOC count per language was running against cloud-only files when this was written; see section 7 for the number if filled in. README claims about 2,600 tests and 18 crates (now 21). Binary 23.7 MB.
- UI to backend: in-process only (one process). No IPC. Optional HTTP via `velmd`; MCP/CLI sidecars for agents.
- Data (`~/Library/Application Support/Vellum`): `boards/` (73 MB, 59 `*.vellum` files, one SQLite DB per board holding a Loro snapshot plus index), `blobs/` (1.4 GB, BLAKE3 content-addressed, sharded by hash prefix `00`..), `library.json` and `remote-boards.json` (library index), `agents/` (40 KB, 6 agent dirs with jsonl sessions), `archives/` (8 KB), `diagnostics/` (13 MB, session logs), `runtime/` (empty). `BoardDb::open` refuses anything not named `.vellum`.
- License MIT OR Apache-2.0 (compatible with the app's PolyForm Noncommercial for embedding).

## 2. CodeBot Rust side (facts)

- Workspace: `members = ["crates/*"]`, edition 2024, resolver 3. Crates today: bridge, browser, browser-spike, catalog, claude, contracts, core, db, os, providers, remote, runtime, services, tauri-shell, team, workflows, workspace.
- Shell: `crates/tauri-shell` (Tauri 2, lock 2.13.0), renderer is the SolidJS app built by vite into `web/dist`; windows built with `WebviewWindowBuilder` in `src/shell.rs` (main 1200x820, chat windows per server+agent, tray, deep link `codebot://`). IPC is a single `ipc_invoke` command into `codebot-core`'s in-process bridge; allow-list = registered methods; renderer cannot call `db:`, `runtime:`, `os:secrets.`, `debug.`.
- Lock versions vs Velm: rusqlite 0.43.0 (Velm pins 0.39; two different `libsqlite3-sys` cannot link together, "links" conflict), muda 0.22.2 (Velm 0.19), image 0.25.10 (Velm 0.25, ok), serde/serde_json/tokio compatible, ureq 3.x compatible. Tauri brings tao and its own wry/webview stack; Velm brings winit, wgpu 30, egui 0.35. Linking them into one binary compiles but there is only one main event loop per process on macOS, and tao and winit both want it. That is the central conflict.

## 3. Options

| | Work | User gets | Main risks |
|---|---|---|---|
| (a) Full panel/tab in CodeBot (Velm backend as crate, UI as a SolidJS route) | 60-120 days. The UI is wgpu/egui, so there is nothing to reuse as a route: canvas must be rebuilt in DOM/canvas2D/WebGPU-in-webview (Velm's own doc says WKWebView plus WebGPU was rejected: 60 fps cap before macOS 26, no GPU control) or rendered by wgpu into a texture and streamed to the webview. Several 10k lines. | One window, shared agents, boards inside chat/projects | Event-loop clash (tao vs winit), rusqlite 0.39 vs 0.43 link conflict, performance regression, big rewrite of a 2,600-test app, UI framework mismatch (egui vs SolidJS) |
| (b) Separate window the app opens | If a separate Tauri webview window: same problem as (a). If Velm's own native window (winit) in the same process: blocked by event loop. If it launches the Velm executable: this is option (d). | n/a | Same as (a) or (d) |
| (c) Redo Velm features natively in CodeBot UI | 150+ days for parity (canvas engine, CRDT, text editing, import, export, charts). Not recommended; Velm exists and is faster. | A canvas that is different, slower, in WebKit | Loses performance goal, duplicate effort, no data compatibility |
| (d) Sidecar process (Velm executable plus `velm-mcp`) | 5-10 days for a solid version: launcher + deep link + MCP registration + status UI; 15-25 days with a thin control channel (open board X, create board from chat, export image to chat). Reuses the 26 MB app as is; no Velm code is compiled into our workspace. | Velm as its own native window launched from CodeBot (tray/menu/chat button, "open this board"), agents get Velm tools via MCP, boards and blobs stay in the one Vellum folder | Two windows, not "inside" the app; macOS Velm only (Windows says README: macOS); version coupling to the installed app; need to handle "Velm not installed" |

## 4. Recommendation: (d) sidecar, staged to a deeper bridge

Reason: Velm is a native GPU app by design (its architecture doc records that a Tauri/webview host was tried and reversed). The only embedding that keeps its speed and does not collide with the Tauri event loop or the rusqlite/muda versions is a separate process. The data is already one folder with a stable on-disk format and an MCP server exists, so the agent integration comes almost free.

If the user later insists on "inside the window" feel, add an optional stage 3 (below): a wgpu offscreen render or a `velmd` served board view inside a Tauri webview via loopback HTTP (the wasm32 `vellum-web` client). That reuses Velm's web client without any Velm Rust in our binary.

### Steps

1. Detect and launch (2 days). New crate `crates/velm-host`: find `Velm.app` (bundle id `com.ibrahimbisen.velm`, `/Applications`, `~/Applications`), start/focus it (`open -b`/`open -a` with args), report installed/running/version. No Velm dependency.
2. Register tools (2-3 days). Add the `velm-mcp` binary (from the bundle) as an MCP server for Claude/Codex agents: config entry written by the `catalog`/connector path, not by editing Velm. Document the tools after reading `velm-mcp` (unverified, need to read the source or run `velm-mcp --help`).
3. Tauri touch points (2 days). Minimal: a menu/tray entry "Open Velm", chat toolbar button, and 4 `velm:*` IPC methods (`velm:status`, `velm:open`, `velm:open-board`, `velm:list-boards`) registered by `crates/velm-host` into `codebot-core`'s registry through a single one-line `register` call.
4. Renderer route (3-4 days). `crates/tauri-shell/web/src/velm/` (new folder): a small SolidJS panel listing boards (read from `library.json` through `velm:list-boards`), status, "open in Velm" and "new board". Thumbnails come from the index in each `.vellum` DB (read-only).
5. Data (1-2 days). Read-only access to Vellum folder for listing; all writes go through Velm or `velm-mcp` (single writer rule, same as the codebot.db rule in p4-core). Use a SEPARATE rusqlite connection with `mode=ro`; if rusqlite 0.43 and 0.39 both appear, we only depend on 0.43, Velm has its own.
6. Optional stage 3 (10-20 days): start `velmd` on loopback (random port, token), embed its web client in a Tauri webview route or window; evaluate against Velm's performance claims first (WKWebView WebGPU).
7. Tests and packaging (2 days): fake `Velm.app` fixture, status tests, bundle-id lookup, deep link `codebot://velm/open?board=...`.

Total: about 10-15 days for steps 1-5 and 7; +10-20 for step 6.

### Ownership (no collision with the listed crates)

- New: `crates/velm-host/` (launcher, library reader, IPC method registration, tests).
- New: `crates/tauri-shell/web/src/velm/` (renderer route and components) and its i18n strings.
- Touch points, one named edit each, by the orchestrator only: `crates/tauri-shell/src/shell.rs` (one tray menu item + `open_velm`), `crates/tauri-shell/Cargo.toml` and `crates/core/Cargo.toml` + `crates/core/src/lib.rs` (register `velm_host::register`, one line each), `crates/tauri-shell/web/src/main.tsx` (route mount), `crates/tauri-shell/capabilities/*` (allow the `velm:` methods), this doc.
- Root `Cargo.toml` needs no change (glob members).
- Do not touch: Velm source folder, `~/Library/Application Support/Vellum` (read-only here).

## 5. Data plan

Recommended: share the existing `~/Library/Application Support/Vellum` folder, read-only from CodeBot; Velm remains the only writer. No migration, no copy of the 1.4 GB blob store, no second copy of data. Keep `boards/*.vellum` and `blobs/` format untouched. Agent-created boards go through `velm-mcp`. Alternative (not recommended unless in-process, option a): import boards into `codebot.db` (loses CRDT history, doubles 1.4 GB).

## 6. Risks (all options)

- rusqlite 0.39 vs 0.43 (links conflict) and muda 0.19 vs 0.22: blocks any in-workspace use of Velm crates without forking versions.
- tao (Tauri) vs winit on macOS main thread; GPU and WebKit processes both heavy on an 8 GB Mac (the shell is already about 600 MB RSS).
- WKWebView WebGPU frame cap (pre macOS 26) kills in-webview canvases.
- Source is cloud-only; do not make our build depend on that folder. Velm repo is on GitHub (ibrahimbisen/Velm) if a path dependency is ever wanted; pin by git rev.
- Velm is macOS-only today; CodeBot targets Windows and Linux too: the panel must hide itself there.
- Unverified: Velm LOC per language, `velm-mcp` tool list, `velm-agent-cli` commands, `velmd` API, Windows build status.

## 7. LOC (fill in)

Not yet counted (cloud files). Run later on a hydrated checkout: `find crates -name '*.rs' | xargs wc -l`, `wc -l web/*.js`.

## 8. Open decisions for the user

1. Sidecar (recommended, 10-15 days) vs a full in-app canvas (60-120+ days, probably slower)? Is a separate Velm window acceptable?
2. Share the existing Vellum folder (Velm sole writer) or import boards into CodeBot's database?
3. Should agents get Velm via `velm-mcp` (draw boards from chat) as the first milestone, and is macOS-only fine for now?
4. Is the installed Velm.app expected to be shipped inside CodeBot (+26 MB) or detected only if already installed?
