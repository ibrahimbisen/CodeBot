# CodeBot: Rust migration plan

Basis: repo read-only survey (CLAUDE.md, architecture-digest, grep of Electron-only APIs, LOC counts) and a short web check on Tauri 2. LOC are rough (include tests unless noted). "Unverified" marks things I did not confirm.

## 0. Facts about the current app

- Desktop TS: `src/main` ~137k LOC, `src/backend` ~181k (non-test), `src/renderer` ~188k, `packages/ui` ~152k, `packages/contracts` ~70k (IPC_ENDPOINTS alone is 2,264 lines), team-client 14k, whatsapp 66k. Not desktop: `apps/auth-api` 118k (Cloudflare Worker), `apps/mobile` 157k (React Native), site-router, status, extension.
- Built size today (macOS arm64): dist 539 MB; Electron Framework is roughly half, `Resources` 287 MB. `node_modules` 3.5 GB (dev only).
- Electron-only or Node-only things actually used:
  - Embedded browser: `webContents.debugger` CDP in `src/backend/browser-cdp.ts` (4.2k) and `browser-host.ts` (5.4k), `src/main/browser-view-gateway.ts`, per-profile sessions/proxies, PiP, dock overlay, screencast, recorder.
  - `@anthropic-ai/claude-agent-sdk` (`src/backend/claude-client.ts`, 4.2k): uses `query`, `createSdkMcpServer`, `canUseTool`, hooks, elicitation, `listSessions`. Node-only. The SDK is a wrapper over the `claude` CLI control protocol.
  - Codex: `app-server-client.ts` (1.1k) spawns `codex app-server`. Plain JSON-RPC over stdio, easy in Rust.
  - `koffi` (6 files: Windows topmost/session/short-path, mac panel activation, Linux X11 activation, claude stored sign-in). Rust FFI replaces this directly (windows-rs, objc2, x11rb).
  - `desktopCapturer` (1 use in application-services), `safeStorage` (secret cipher), `powerMonitor`/`powerSaveBlocker`, `Tray`, `setAsDefaultProtocolClient` (`codebot://`), `electron-updater` (3 files plus `src/main/app-update`), `utilityProcess` (DB host, voice STT/TTS hosts, process-launcher).
  - `node:sqlite` DatabaseSync in the DB host child, with a SQL authorizer and a frozen line protocol (`agent-database-host.ts`). Best existing seam.
  - `quickjs-emscripten` for `browser-script.ts` (sandboxed scripts; Rust: rquickjs).
  - `@1password/sdk` (Rust: shell out to `op`, which they already partly do).
  - `node-pty`: NOT used (no matches). Terminals, if any, use something else.
- Already external binaries (no migration needed, only a thin client): Computer Use `cua-driver` daemon (`cua-driver-*.ts`), Sunshine/Moonlight remote desktop (`vendor/remote-desktop` patches, `sunshine-moonlight-runtime.ts`), Codex/Claude/ACP CLIs.

## 1. Target options

### Tauri 2 facts (web check, 2026-12)
- Tauri renders in the OS webview: WKWebView (mac), WebView2 (Win), WebKitGTK (Linux).
- Only WebView2 exposes CDP (remote debugging port via `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`). WKWebView and WebKitGTK have no CDP attach point. Playwright cannot drive a Tauri app on mac/Linux. ([Playwright WebView2](https://playwright.dev/docs/webview2), [tauri-plugin-playwright](https://docs.rs/crate/tauri-plugin-playwright/0.3.0/source/README.md), [Victauri FAQ](https://4da-systems.github.io/Victauri/faq.html))
- Test automation: tauri-driver (WebKitWebDriver / msedgedriver); macOS has no official WebDriver; community plugin `tauri-plugin-webdriver` exists. ([webdriver.io Tauri](https://webdriver.io/docs/desktop-testing/tauri))
- Multi-webview (several webviews in one window) exists in Tauri 2 behind the `unstable` feature (from my knowledge; the search did not confirm it). It does not give CDP on mac/Linux, so it does not solve the browser.
- A community CEF runtime for Tauri exists (unverified, experimental). Treat as a spike, not a plan.
- Also lost vs Electron: consistent rendering (three engines; WebKitGTK is the weak one), `Intl`/CSS parity, Monaco/dockview quirks on WebKit, `desktopCapturer`-style in-page capture, and the Chromium-specific APIs the renderer may use (not audited; needs a renderer compat sweep).

### A. Tauri 2 (Rust backend + system webview, keep SolidJS renderer)
- Size win: biggest. Installer ~15-30 MB plus sidecars (vs ~540 MB). Memory also lower.
- Effort: very high but spreads well; whole backend (~320k TS) to Rust, renderer kept, preload shim (8.7k) becomes `invoke`/events.
- Breaks: embedded browser (no CDP on mac/Linux), WebKit rendering differences, Claude SDK (must reimplement), auto-update (tauri-plugin-updater replaces electron-updater; signed-manifest format changes, existing installs need a bridge release), koffi calls (rewritten), dynamic island/dock windows (re-do with Tauri windows), browser PiP.

### B. Full Rust UI (Slint/egui/Dioxus)
- Size win: similar to A or a bit better.
- Effort: extreme. 340k LOC of SolidJS + Kobalte + Monaco + dockview + Recharts + KaTeX + markdown must be redone. Monaco and the embedded browser have no native equivalent. Dioxus desktop is a webview anyway.
- Breaks: everything in the UI, i18n catalogs, the 559 contract files' consumers, accessibility, `check:ui` tooling, web client `/app` (shares the renderer today).
- Verdict: reject.

### C. Keep Electron shell, move heavy backend into a Rust sidecar
- Size win: small. Electron + Chromium stay, so the installer drops perhaps 10-20% (node_modules runtime bits, SDK) but not the 250 MB framework. Startup and memory of the backend improve.
- Effort: lowest risk, medium work. Everything keeps working (browser, CDP, Claude SDK can stay in a Node helper until replaced).
- Breaks: almost nothing. But it does not meet "make it smaller" on its own.
- Real value: it is the safe migration mechanism (strangler) for A.

## 2. Recommendation

Target: **A (Tauri 2 + Rust core, SolidJS renderer kept), reached through C as the stepping stone.**

1. Size: only A removes Chromium from the install. C and B do not (B costs a rewrite of the UI for the same size).
2. Risk: the Rust core is built first as a sidecar of the working Electron app behind the existing contracts (C). Each section flips one at a time; the shell swap to Tauri is the last step, after the backend is already Rust.
3. The hard part (browser) is isolated: browser pane becomes a Chromium that Rust drives over CDP, not the OS webview. Proposed default: download a pinned Chrome-for-Testing/Chromium on first use (not in the installer, ~150 MB, cached), control it with CDP from Rust, show it through screencast frames in the pane (the app already has screencast pacing, a `/app` web client and a mobile remote view that render the browser from a stream), plus an optional native-window mode. This keeps CDP automation, profiles, proxies, cookies. Trade-off: first-use download and a streamed (not truly embedded) pane. See decision D1.

Claude Agent SDK: Rust drives `claude -p --input-format stream-json --output-format stream-json --verbose` with the control protocol (`can_use_tool` control requests, hooks callbacks, MCP-over-control for in-process tools, elicitation, interrupt, set_model/permission mode). In-process SDK MCP servers (`createSdkMcpServer`) become a local MCP server the Rust process hosts (stdio or loopback HTTP) and passes with `--mcp-config`. Session listing (`listSessions`) = read `~/.claude/projects/*.jsonl` (`claude-history.ts` already parses some). Risk: the control protocol is not formally documented; pin the CLI version and record golden traces from the TS client to test against. Fallback if it proves too fragile: a compiled single-file Bun sidecar that hosts only the SDK (adds ~60-90 MB; keep as plan B).

## 3. Sections, size, difficulty, order

Seam: `packages/contracts` (IPC_ENDPOINTS, team-protocol v1-v10, ipc-events) plus the DB line protocol, the Team API HTTP routes, and the provider CLI protocols.

Mechanics (all sections): Rust core process `codebot-core` started by Electron main (stdio/unix socket JSON-RPC, same request/event shapes as `IPC_ENDPOINTS`). A TS adapter in `src/main/rust-bridge/` routes an endpoint group to Rust when a feature flag `CODEBOT_RUST_<SECTION>=1` is set, else to the TS handler. Both implementations must pass the same conformance tests (golden request/response fixtures recorded from the TS code). Types: generate Rust types from the TS contracts (ts-json-schema-generator then typify, or zod to JSON Schema, checked in under `crates/contracts/generated/`), with a CI diff check. Once a section is fully Rust, flip the source of truth for it to Rust (specta/ts-rs) and delete the TS.

| # | Section | Current code | Rust est. | Diff. | Needs | Parallel? |
|---|---|---|---|---|---|---|
| S0 | Workspace, codegen, bridge, conformance harness | contracts 70k (types only) | 4-6k | M | none | first |
| S1 | Database host + migrations (rusqlite, authorizer, line protocol, schema 3.6k migrations) | `src/backend/database`, `agent-data`, `codebot-database*`, `migrations` ~12k | 6-8k | M | S0 skeleton | yes |
| S2a | Codex app-server + ACP clients + model catalog + provider detection/sign-in | `app-server-client`, `acp-*`, `custom-*`, parts of agent/ ~8k | 6-8k | M | S0 | yes |
| S2b | Claude stream-json client + control protocol + sandbox/lock + history | `claude-client` 4.2k, `lock/`, `claude-*`, `slash-commands` ~9k | 7-9k | H | S0, S2a patterns | yes |
| S3 | Browser: CDP client, host, tools, profiles, recorder, screencast | ~17k backend + `src/main/browser-*` | 12-16k | VH | decision D1 | spike yes, port later |
| S4 | OS services: secrets, updater, deep link, tray, notifications, idle/power, koffi replacements, process launcher, resource monitor | `src/main` leaf files ~15k | 6-9k | M | Tauri shell for some | yes (leaf) |
| S5 | Leaf domain services: explorer/git/watch, local servers, local model servers, password managers (op/bw/pass CLI), connectors, skills/plugins/marketplace, custom agents, memory store | ~25k | 15-20k | M | S1 | yes (many files, split) |
| S6 | Agent runtime core: turns, queues, tools catalog, memory, usage, routine scheduler, waits, tasks, threads, conversation runtime | `src/backend/agent` 50k + tasks/threads/waits ~2k + effect services | 35-45k | VH | S1, S2 | no, sequential after S1/S2 |
| S7 | Workflows, routines, webhooks, events, GitHub relay, CRM, projects | ~15k | 10-14k | H | S1, S6 | after S6 starts |
| S8 | Team API host (170 route files) + team-protocol codec + Signal/TURN WebRTC (webrtc-rs) + team-client | `src/main/team-api` + `team-api-server` + team-client 14k | 20-28k | H | S1, S6 | can start routes by group once S6 APIs exist |
| S9 | Messaging/channels: Discord, Telegram, Slack, WhatsApp | backend/messaging 12k + whatsapp 66k | 12-25k | H (WhatsApp VH) | S6 | WhatsApp: keep as Node sidecar or drop; decide D4 |
| S10 | Computer Use + remote desktop clients (cua daemon client, Sunshine/Moonlight launcher, permission windows) | ~6k | 3-5k | M | S4 | yes |
| S11 | Shell swap to Tauri: windows, dynamic island, dock, preload shim -> invoke, renderer compat sweep, packaging/signing, updater | preload 9k + window code ~10k | 8-12k Rust + renderer shim | VH | S1-S8 mostly done | last |
| - | Not migrated | auth-api (Worker), mobile (RN), site-router, status, browser-extension, Slack/Discord/Telegram apps | - | - | - | - |

Total Rust estimate ~150-200k LOC (TS non-test equivalent ~320k; Rust is often 0.5-0.7x in LOC for this kind of code, though not for the Effect-heavy parts).

### Order (app works at every step)
1. S0 skeleton and bridge (Electron + Rust sidecar, no behaviour change).
2. In parallel: S1 DB host, S2a Codex/ACP, S2b Claude stream-json, S3 browser spike, S4/S5 leaf services start.
3. Flip S1 (Rust DB host replaces the utilityProcess child; same line protocol, so reversible), then S2a, S2b behind flags.
4. S5 leaf services and S10 as ready.
5. S6 agent runtime (biggest; split by sub-module with the TS runtime calling Rust providers/DB first, then moving the turn loop).
6. S7 workflows/routines, S8 Team API, S9 messaging.
7. S3 browser port to Rust on the decided approach.
8. S11 Tauri shell swap (renderer talks to the same contracts through a shim), remove Electron.

Parallel-safe rule: each agent owns a distinct `crates/<name>/` directory and a distinct `src/main/rust-bridge/<name>.ts` adapter file. Shared files (root `Cargo.toml` uses `members = ["crates/*"]`, `src/main/rust-bridge/index.ts` registry, `package.json`, IPC endpoint files) are created or edited only by the orchestrator or WP1.

## 4. Phase 1: five parallel work packages

Prerequisite (orchestrator, 30 min, before launching): create root `Cargo.toml` (workspace, `members = ["crates/*"]`, shared lints, edition 2024), `rust-toolchain.toml`, empty `crates/{contracts,bridge,db,providers,claude,browser-spike}` with `Cargo.toml` each, and an empty `src/main/rust-bridge/` folder. Agents must follow AGENTS.md rules (wait for memory before heavy builds, one cargo build at a time per agent: use `CARGO_BUILD_JOBS=2`, commit often, no upstream calls, cross-platform only). Nobody edits another package's files.

### WP1: Contracts codegen + Rust bridge + conformance harness
- Goal: Electron main can start `codebot-core` (Rust) and route a named endpoint group to it; Rust types generated from contracts; fixture recorder/replayer.
- Files in (read): `packages/contracts/src/ipc-endpoints.ts`, `ipc-events.ts`, `src/main/ipc/define-ipc-group.ts`, `src/main/trusted-ipc.ts`, `src/preload/*`.
- Files out: `crates/contracts/` (generated types, checked in, plus generator script `scripts/gen-rust-contracts.ts`), `crates/bridge/` (JSON-RPC over stdio, request/response/event framing, a `echo` and `ping` endpoint), `src/main/rust-bridge/{client.ts,index.ts,flags.ts}`, `tests/conformance/` fixture format and a replay runner (TS and Rust sides).
- Done: `bun run gen:rust-contracts` regenerates with no diff on a clean tree; generator covers all `request`/`event` shapes for 3 chosen groups (`provider`, `explorer`, `app`) and reports unsupported shapes in a list; Electron dev run starts and stops the sidecar cleanly (shutdown order, crash restart, exit watchdog); flag off means zero behaviour change.
- Tests: Rust unit tests for framing; vitest for client (timeouts, crash, backpressure); a CI check that fails on generator drift; 20 recorded fixtures replayed against a stub.

### WP2: Rust database host
- Goal: drop-in replacement of `agent-database-host.ts` child with the same frozen line protocol, SQL authorizer, kill-on-block supervision, and existing schema/migrations (same `codebot.db` file).
- Files in: `src/backend/agent-data/agent-database-host.ts`, `src/main/agent-database-host-process.ts`, `src/backend/codebot-database*.ts`, `src/backend/migrations/`, `codebot-database-schema-history.json`, parity tests.
- Files out: `crates/db/` (binary `codebot-db-host` plus lib), `src/main/rust-bridge/db.ts` (spawn selector, flag `CODEBOT_RUST_DB`).
- Done: whole existing DB test-suite and schema parity test pass with the Rust host; a 100k-row benchmark is not slower than node:sqlite; WAL, busy timeout, authorizer denials, large-blob and cancel behaviour match; migrations run from either host on the same file in both directions (TS then Rust and back).
- Tests: protocol golden transcripts (recorded from the TS host), fuzz of the line parser, authorizer deny-list tests, concurrency tests, `cargo test` plus the existing vitest DB tests run with the flag on.

### WP3: Codex app-server + ACP provider clients (crate `providers`)
- Goal: Rust client for `codex app-server` (JSON-RPC over stdio: threads, turns, approvals, model/list, login) and ACP (`@agentclientprotocol/sdk` equivalent: `agent-client-protocol` crate), with CLI process supervision and runtime-release hash verification.
- Files in: `src/backend/app-server-client.ts`, `acp-*.ts`, `agent/codex-*.ts`, `agent/model-catalog.ts`, `src/main/provider-runtime-releases.ts`, `acp-registry*.ts`, `provider-runtime-blocklist.json`.
- Files out: `crates/providers/` (lib + `provider-probe` binary), `src/main/rust-bridge/providers.ts`.
- Done: against the real or fake provider (existing fake providers in `scripts/`), a scripted conversation (prompt, tool approval, interrupt, resume, model list) gives the same event sequence as the TS client (compared on recorded traces); handles CLI crash/restart; Windows/mac/Linux spawn paths.
- Tests: trace replay tests, fake-CLI integration tests, process-kill tests.

### WP4: Claude stream-json client with control protocol (crate `claude`)
- Goal: drive `claude` CLI without the SDK: stream-json in/out, permission callbacks (`can_use_tool`), hooks, interrupt, set model and permission mode, resume, compaction, elicitation, MCP tools served by a local MCP server (crate `rmcp`), session listing from jsonl, sandbox and lock settings from `lock/`.
- Files in: `src/backend/claude-client.ts`, `claude-*.ts`, `lock/`, `slash-commands/claude-*.ts`, the SDK's types in `node_modules/@anthropic-ai/claude-agent-sdk` (read the shipped JS to document the control protocol; produce `docs/rust-migration/claude-control-protocol.md` as the one doc output).
- Files out: `crates/claude/`, `src/main/rust-bridge/claude.ts`.
- Done: a `claude-probe` binary runs 10 scripted scenarios (plain turn, tool allow, tool deny, hook block, interrupt mid-tool, resume, image input, in-process MCP tool call, usage report, session list) and the event streams match golden traces recorded from the TS client with the same CLI version; the doc lists every control message used and which CLI version it was verified on.
- Tests: golden-trace replay, protocol-version guard test (fails loudly on unknown control messages), live smoke test gated by an env flag.

### WP5: Browser spike (crate `browser-spike`), decision D1 input
- Goal: prove or kill the "downloaded Chromium + CDP from Rust + screencast pane" design. Produces numbers, not production code.
- Files in: `src/backend/browser-cdp*.ts`, `browser-host*.ts`, `browser-screencast-pacing.ts`, `src/main/browser-view-*.ts`, `src/main/browser-profile-service.ts`, `docs/architecture/browser.md`.
- Files out: `crates/browser-spike/` (Chrome-for-Testing downloader with hash pinning, launcher with profile dirs and proxy flags, async CDP client, ports of 5 core operations: navigate, snapshot (AX tree to the existing snapshot format), click/type, screenshot, screencast), `docs/rust-migration/browser-spike-report.md`.
- Done: on mac, Windows and Linux: launch, profile persistence, proxy per profile, snapshot output diff vs the TS snapshot on 10 fixture pages (list differences), screencast at the target fps with input latency measured, cold start time, disk size. Report says go/no-go and also evaluates CEF (cef-rs) and WebView2-only-CDP as alternatives with the same metrics where possible.
- Tests: fixture pages served locally; snapshot diff test; a 30-minute soak (memory, zombie processes).

Phase 2 (next 5): S4 OS services, S5 leaf services (split in 2), S10 computer-use client, Tauri shell spike (load current renderer with a preload shim, check Monaco/dockview/Kobalte on WKWebView/WebKitGTK), then flip decisions for S1-S2.

## 5. Risks and decisions for the user

Decisions:
- D1 Browser: downloaded Chromium + screencast pane (recommended default) vs bundle CEF (big again, ~150-250 MB, true embedding) vs WebView2-only CDP (Windows only) vs keep Electron just for the browser (defeats size goal). Decide after WP5.
- D2 Claude: accept hand-implemented control protocol with CLI version pinning, or keep a compiled SDK sidecar (+60-90 MB) as fallback.
- D3 Type source of truth: TS-generated Rust types until a section is done, then Rust-generated TS (recommended).
- D4 WhatsApp (66k TS, Baileys-style protocol): rewrite (whatsapp-rust, immature), keep as an optional Node sidecar downloaded on demand, or drop the connector.
- D5 Platform scope: is Linux (WebKitGTK) a first-class target? It is the weakest Tauri platform; also does the app need parity on all three before the shell swap?
- D6 Auto-update: Tauri updater uses a different manifest/signature; existing installs need one last Electron release that downloads the Tauri build (or ship it as a new app id).
- D7 Effect 4.0 service patterns (shutdown order, scopes) must be recreated with tokio (JoinSet, CancellationToken); agree on the runtime pattern once in WP1.

Risks:
- Claude control protocol is undocumented and moves; mitigate with pinned CLI version, golden traces, upgrade test.
- Renderer on WKWebView/WebKitGTK: Monaco, dockview, Kobalte, CSS tokens, `safeStorage`/Chromium-only APIs may misbehave. Run the compat sweep (Tauri shell spike) early, not at the end.
- Behaviour drift from rewriting 50k LOC of agent runtime: use recorded-trace conformance tests per section; do not rewrite S6 until S1 and S2 are stable.
- DB dual-writers: only one host may own `codebot.db` at a time; migrations must stay forward-compatible while both exist (the repo already has a schema parity test and a "released-schemas" folder; keep both).
- Security model: `trusted-ipc` sender checks, SQL authorizer, process confinement and redaction rules must be ported as tests first.
- Team protocol v1..v10 compatibility with phones and older servers: Rust must keep every version until a retirement decision.
- Memory: parallel cargo builds are heavy and the repo history shows crashes from parallel checks. Limit `CARGO_BUILD_JOBS`, shared `CARGO_TARGET_DIR` per agent, run `cb_wait_for_memory 12` before builds.
- Size expectations: A gives a large win on the app itself, but sidecars (Sunshine/Moonlight, cua-driver, downloaded Chromium) are separate downloads; measure honestly.
- Time: this is a multi-quarter effort even with 5 agents; the strangler order lets you stop at any step (after S1-S2 the app is already on a Rust DB and providers, Electron still shipping).
