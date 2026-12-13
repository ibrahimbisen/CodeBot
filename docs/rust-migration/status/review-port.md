# REVIEW-PORT: parity review of the Tauri IPC port

Kept by REVIEW-PORT (independent reviewer). Each bug has a failing test, marked `#[ignore = "<id>"]`, in a
`qa_review_*` test file next to the owner's tests. Run one with
`$OBC/tools/heavy.sh cargo test --offline -p <crate> --test <file> -- --include-ignored` (after `. $OBC/tools/env.sh`). A fixed bug: the owner removes the
`#[ignore]`, the test passes, and the owner writes "fixed" and the date in the row.

Severity: critical (trust boundary, data loss, secret leak), high (wrong data written or a boot channel broken), medium
(wrong result or event that the user sees), low (edge case, text, order).

## Handoff (REVIEW-PORT, 2026-12-10 06:32)

- New this session (code read, no test): RP-024 (high, security, AGENT-PROV: a lock-enforced Kimi agent runs
  unconfined; fail closed), RP-025 (medium, RT-WIRE3: 8 change notifications are silent no-ops in the host), RP-023
  (medium, SHELL-FEAT, run-time updater key), W-20 (SRV2: `/v1/events` has no agent access store; routes now have it),
  W-21 (AUTH-B, CORE3: live pages are child web views of `main`, so the window capability lets a page listen to every
  app event; plus no public-network filter; both before `CODEBOT_TAURI_LIVE_PAGES` is on), W-22 (RT-WIRE3, low:
  `CODEBOT_PORT_TRACE` not redacted), W-23 (AGENT-ATTN, AGENT-TOOLS: MCP agent redaction masks only secret-named
  values until `service_parts/mcp.rs` lands). RP-017 new parts: WS local servers (child secret, machine token) and
  SVC2 `bw_host.rs` (saved record, unlock key, `secret_for`).
- Fixed or passing: RP-003, RP-021; RP-013 (a) un-ignored; RP-017 CATALOG and the CONN Bitwarden connect inputs
  (`f6221600c`); W-13 closed; W-18 HEADLESS part fixed (`2e70417cd`). W-18 still open: no test-mode gate in the app.
- Still failing in runs: RP-013 (c) 66 rows, RP-009, RP-017 MSG3. RP-016: test cannot tell; HEADLESS confirms the
  child never starts its agent service (ask RT-WIRE3).
- Not yet re-run: RP-013 (b) after CONN `f6221600c` and WF-PORT's 26 rows; the reshaped RP-009 test
  (`core/tests/qa_review_crm.rs`, uncommitted, connects a renderer first). Runs `rp013-6`, `crm-qa-2`, `core-qa-4`
  stopped on other streams' uncommitted files (`instance-transfer` manifest, `agent_view.rs`, `muse_protocol.rs`);
  `core-qa-5` is queued.
- Waiting on commits: RP-017 routine feed (core `routine_feed.rs`), W-17 item 6 (`spike_report`, CORE3), W-6 (b)
  (`main.rs:427`-`:429`, CORE3; the e2e sign-in scenario needs it), the app's Team API access adapter
  (`core/src/channels/host/team_routes.rs`).
- Security, needs a user decision: W-17 (renderer file paths; TS and Rust alike; reads hardened by REV-BD).
- Next: the `git log` sweep (last: 06:35; monitors re-armed each 30 min). Logs: `$OBC/logs/review-port/`.

## Open

| Id | Severity | Owner | Channels | Where | Test |
| --- | --- | --- | --- | --- | --- |
| RP-005 | low | CORE3 (`app_prefs.rs`) | `app:set-remote-session-reuse` | `crates/core/src/app_prefs.rs:610` | `crates/core/tests/qa_review_app_prefs.rs` `rp005_turning_session_reuse_off_removes_the_saved_sessions`. Recheck 03:48: still open; no Rust code reads or removes `codebot-remote-sessions-v1.bin` (grep finds only this test), and `crates/servers` keeps no session cache Run 04:34 (working tree, `core-qa-2.log`): still fails ("the saved remote sessions stay after the reuse was turned off"). Recheck 05:31: unchanged (grep: no Rust code outside my test names `codebot-remote-sessions-v1.bin`; `team/src/auth.rs:198` keeps remote sessions in memory only). |
| RP-006 | low | PREFS | `agent:instructions:reveal` (Windows) | `crates/core/src/prefs/instructions.rs:69`, `:79` | `crates/core/tests/qa_review_prefs.rs` `rp006_reveal_gives_explorer_a_path_without_the_verbatim_prefix` (Windows only; not run here). Recheck 03:48: code fixed (PREFS): `find_file` (`instructions.rs:68`) now uses `codebot_workspace::paths::real_path` (`dunce::canonicalize`), so `reveal_path` gives `C:\...`. Still `#[ignore]`; needs one Windows run, then Fixed |
| RP-009 | medium | RT-WIRE3 (`AgentHost`), CATALOG (rows) | all 10 `crm:*` (flipped TAURI) | `crates/core/src/channels/crm.rs:56`, `crates/app-services/src/agents.rs:911` | `crates/core/tests/qa_review_crm.rs` `rp009_a_crm_change_reaches_the_app_windows`. Leftover part fixed 2026-12-10 03:05 (CATALOG-B): when `emit_event` gives false, `LeftoverHost` sends `agent:event` `{serverId: "local", event}` through `Context::emit` for the events of `leftoverEventForLocal` (`leftover::host::tests`). Recheck 03:48: the CRM part is still open: `channels/crm.rs:56` calls `notify_crm_changed`, and the only `fn notify_crm_changed` in the tree is the no-op default (`app-services/src/agents.rs:917`) Recheck 04:08: unchanged; the no-op default moved to `app-services/src/agents.rs:1050`, and RT-WIRE3's `AgentHost` (working tree) has no `notify_crm_changed` (grep of `crates/agent-host/src`). Run 04:34 (working tree): still fails, no `crm-changed` reaches the windows (only auth, host, servers, bitwarden events). Recheck 05:09 (`crm-qa-1.log`, tree with RT-WIRE3 `173c49d49`): still fails, no `crm-changed` reaches the windows. 05:52: cause unchanged: the host installed by `channels/agent.rs:122` does not implement `notify_crm_changed`, so the trait default no-op answers (`app-services/src/agents.rs:1056`; TS `agent-service.ts:3019` emits `crm-changed`). Owner: whoever owns `agent-host/src/service.rs` (RT-WIRE3). |
| RP-013 | high | CORE3 (shell limit), PREFS (`agentAdmin`, `agentInstructions`, `replies`); since 02:48 also WF-PORT, WS, REV-BD, CONN | 138 TAURI rows (26, then 112 at the 02:48 flip; see below) | `crates/core/src/channels/agent_admin.rs`, `agent_instructions.rs`, `replies.rs` (`remote: &[]`); `crates/tauri-shell/src/contract.rs` `require_local_server` | `crates/core/tests/qa_review_remote_routing.rs` `rp013_flipped_channels_with_a_remote_branch_route_other_servers`, `rp013_b_the_rows_flipped_at_0248_route_other_servers`. Recheck 03:48: committed tree unchanged (138 refused). Working tree, uncommitted at 03:48: `projects` (23) and `routineResults` (3) list their channels in `remote`; their remote code is committed (`workflow-app/src/projects/remote.rs`, `routine_results/mod.rs` `remote`) and matches `project-handlers.ts` / `routine-result-handlers.ts` (routes, `{input}` body vs. raw body, capability checks, `error.project.serverTooOld`, `error.team.routineResultsUnsupported`). So 112 stay: PREFS 26, workflows 24, explorer 15, REV-BD 28, CONN 19. In progress, untracked: `core/src/prefs/remote.rs` (PREFS), `connectors/src/vault/remote.rs`, `password_managers/remote.rs` (CONN), `core/src/agent_groups/remote.rs` plus groups with `remote` lists (REV-BD). `explorer:*` is in no `Group`, so `routes_remote` cannot see it (as W-13): WS must move it into a group. 03:56: RP-013 (c), 66 more rows, 74 at 04:06 (see below): `agent:*` 56 (64 at 04:06) and `background-processes:*` 2 (RT-WIRE3), `workflows:*` runs 7 (WF-B), `agent:admin:preview-template` 1 (PREFS); test `rp013_c_the_local_only_rows_of_0344_route_other_servers` Run 04:34 (working tree, `core-qa-2.log`): (a) 26 and (b) 112 pass, so every row of those lists routes another server on the working tree (PREFS `prefs/remote.rs`, WF-PORT `workflows/remote.rs`, WS explorer in `channels/mod.rs`, CONN vault are partly uncommitted); (c) 66 of 74 still refused: the 7 `workflows:*` run rows and `agent:admin:preview-template` route now, the 64 `agent:*` and 2 `background-processes:*` rows (RT-WIRE3) do not. Recheck on the committed tree before closing (a) and (b). Recheck 05:06 (`rp013-5.log`, working tree with RT-WIRE3 `173c49d49`): (a) passes; its 26 rows need only PREFS `ba4bbf744` (committed), so its `#[ignore]` is removed. (b) passes on the working tree but needs uncommitted parts (WS `routes_remote` explorer line, WF-PORT `workflows/remote.rs`, CONN vault), so its `#[ignore]` stays. (c) still 66 refused: 64 `agent:*` (the committed `agent` group has `remote: &[]`, `channels/agent.rs:100`) and 2 `background-processes:*` (RT-WIRE3). 05:16: the explorer line is committed (`e50273e02`); (b) now waits only for WF-PORT `workflows/remote.rs` (untracked) and CONN's vault files (staged). 05:41: PREFS `bb7247896` commits the (c) pilot, `prefs/agent_remote.rs` (9 rows: sidebar layout, pins, hidden agents, notification levels; replayed against TS, `agent-remote-parity.test.ts`). It is not hooked into the `agent` group yet (RT-WIRE3), so (c) is still 66 at HEAD. 05:53: WF-B `605a70d47` commits `workflow-app/src/workflows/remote.rs`, but the core's `workflows` group in HEAD still has `remote: &[]` (`channels/workflows.rs:42`; the `workflows::remote::REMOTE` line is uncommitted). (b) waits for that line and CONN's vault files. 05:55: WF-B `d7906c851` commits the core `workflows` remote line (`channels/workflows.rs:49`); (b) now waits only for CONN's vault files (staged, not committed). |
| RP-014 | medium | CATALOG-B | `agent-import:apply`, `agent-import:apply-hermes` (Windows; group not wired yet) | `crates/app-catalog/src/import/archive.rs:510` | `crates/app-catalog/tests/qa_review_import.rs` `rp014_written_files_stay_on_the_drive_of_the_workspace` (fails on Windows only). Fixed 2026-12-10 03:00 (CATALOG-B): on `RootDir`, `resolve` pushes the root and so keeps the drive; `#[ignore]` removed, passes here (the Windows case needs a Windows run); the import feature is gone, the group is wired 04:05: passes again on the committed code (macOS). |
| RP-015 | low | CATALOG-B | `agent-import:apply`, `agent-import:apply-hermes` (Windows; group not wired yet) | `crates/app-catalog/src/import/archive.rs:557` | `crates/app-catalog/tests/qa_review_import.rs` `rp015_a_second_copy_keeps_its_folder_and_name_style` (fails on Windows only). Fixed 2026-12-10 03:00 (CATALOG-B): `extname` splits at `std::path::is_separator`; `#[ignore]` removed, passes here (the Windows case needs a Windows run) 04:05: passes again on the committed code (macOS). |
| RP-016 | high | RT-WIRE3, CORE3 (no `install_agents` in the app core); rows of CATALOG, WF-PORT, PREFS | every TAURI row that uses `services.agents()` (projects, custom agents, templates, leftover, CRM events, import) | `crates/app-services/src/agents.rs` not-ready defaults; no non-test `install_agents` call in `crates/core` | `crates/core/tests/qa_review_agent_service.rs` `rp016_a_project_agent_can_be_made` (compile and failure NOT yet confirmed: other crates did not build at 03:05). Recheck 03:48: still open by code read: every `install_agents` call is in a test (`agent_groups/mcp_servers.rs:772`, `routines.rs:242`, `prefs/tests.rs`, `local-server/src/working.rs:97` test); `codebot-agent-host` is not a dependency of `crates/core` or `crates/tauri-shell`. Test run at 03:48 not possible: `codebot-core` lib does not compile (AUTH-B working tree, `channels/cloud_sync.rs:49` `on_secret`) Recheck 04:08: fix in progress in RT-WIRE3's working tree (uncommitted): `crates/core/Cargo.toml` adds `codebot-agent-host`; `core/src/channels/agent.rs:105` `host()` calls `install_agents` once per app (`:108`) and stops it at `TEARDOWN_ORDER`. `on_secret` now exists (`cloud-sync/src/service.rs:143`). Test run queued (`$OBC/logs/review-port/core-qa-2.log`). Lands with RP-018 (project lock). Run 04:34 (working tree, `core-qa-2.log`): still fails, now at `projects:create`: "CodeBot is not ready." The host is installed, but (my reading) its store loads only at the service start (`agent-host/src/host.rs:393` `store.ready()?`), and only the first renderer call of an agent channel starts it (`HostHooks::start_on_first_call`, `channels/agent.rs:108`-`:112`). Electron starts the agent service at launch (`agentInitialization.start()`), so a core with no renderer agent call first (headless host, Team API members, routines, this test) stays not ready. Ask RT-WIRE3: start at launch, or at the first `services.agents()` use. Recheck 05:08 (`core-qa-3.log`, tree with RT-WIRE3 `173c49d49`): still fails, `projects:create` answers "CodeBot is not ready.". The service starts only in `AgentHost::remember` (`agent-host/src/host.rs:620`-`:631`), which only agent IPC handlers call, and only when `start_on_first_call` (false for a run that is not packaged and has the account's own `HOME`, `channels/agent.rs:171`). In the app the renderer's `agent:list` at launch likely starts it (not verified). Open question for RT-WIRE3 and HEADLESS: the local server child (`7a6a241ed`) has no renderer, so nothing calls `remember`; does its agent service ever start for Team API members? Electron starts `AgentService.initialize` at launch in both. RP-009 not run this time (cargo stopped after this binary). Correction 05:28: the test cannot tell anything now. In a run that is not packaged, with the account's own `HOME`, `start_on_first_call` is off (`channels/agent.rs:151`-`:157`, `:176`), so the service never starts in the test, whatever the app does. The `#[ignore]` stays; RP-016 is by code read only until the test makes an agent call first in a setup that may start the service without real providers. 05:48: HEADLESS confirms the child part (integration-health, HEADLESS → REVIEW-PORT): Electron's local server child runs `agentInitialization.start()` and `AgentService.initialize` at launch; the Rust child (`7a6a241ed`) has no renderer, so nothing calls `AgentHost::remember` and its agent service never starts (code read; Team API agent routes are not served in the host yet, so not seen in a run). Ask RT-WIRE3: start the service at core launch when `local_server_child` is set. |
| RP-017 | high | CONN (vault, Bitwarden, password managers), CATALOG (custom agents, CRM key), SRV2 (event webhook secrets), WF-PORT (routine feed token), VOICE (voice API key), AUTH-B (cloud sync password); since 03:48 MSG3 (messaging bot tokens) | secret redaction of the flipped ports | e.g. `crates/connectors/src/vault/service.rs:531` (`load`), `crates/app-catalog/src/custom_agents` (save) | `crates/app-catalog/tests/qa_review_secrets.rs` `rp017_custom_agent_environment_values_are_redacted` (confirmed failing 03:04); `crates/connectors/tests/qa_review_vault.rs` `rp017_saved_vault_secrets_are_redacted` (compile NOT yet confirmed: connectors did not build). Recheck 03:48: the process-wide registry exists (`codebot_runtime::redaction::register_secret_value`, `redact_text` read `process_registry()`, `redaction.rs:640`-`:660`). Done in the working tree, uncommitted: WF-PORT routine feed token (`routine_feed/server.rs:278`, in `#open`, as `routine-feed-server.ts:155`); VOICE API key (`voice/src/prefs.rs` `load` and `set`, as `voice-api-key-store.ts:44`, `:66`; wired in `core/src/channels/voice.rs:92`); AUTH-B cloud sync is in progress (`channels/cloud_sync.rs:49`, does not compile yet). Still missing (no `register_secret` call): CONN vault, Bitwarden, password managers (Proton); CATALOG custom agent env values, CRM Stripe key; SRV2 event webhook secrets (`crates/host`). Also in Electron and not in this list before: `local-servers.ts:587`, `:644` (machine token, secret; WS `localServers`), `automation-server.ts:151`, `ingress-queue-key.ts:27`, `messaging-credential-store.ts:25` (messaging-app registers: check), `voice-server-service.ts:195` (covered by the VOICE sink if the server uses it) Recheck 04:05 (working trees, uncommitted; run `$OBC/logs/review-port/crates-qa-2.log`): registered now: CATALOG custom agent env (`custom_agents/mod.rs:178`, `:308`; `rp017_custom_agent_environment_values_are_redacted` passes) and CRM Stripe key (`crm/mod.rs:446`); CONN vault (`vault/service.rs:524`, same values and groupings as `vault-service.ts:57`; `rp017_saved_vault_secrets_are_redacted` passes); SRV2 webhook secrets (`core/src/channels/events.rs:71`); AUTH-B cloud sync password (`cloud_sync.rs:50`); prov-admin secrets committed (`09000a918`). Still missing: MSG3 messaging tokens (private `Redactor`, `messaging-app/src/app.rs:116`; `crates/messaging-app/tests/qa_review_secrets.rs` `rp017_saved_messaging_tokens_are_redacted_in_the_process` fails, committed `8a26b6254`; Slack `xoxb-` and Telegram tokens are caught by the built-in patterns anyway, Discord tokens and signing secrets are not); 04:11 Bitwarden: saved record at load and unlock session key not registered (CONN, SVC2; see the RP-017 update); 1Password and Proton match. 04:33: committed: SRV2 webhook secrets (`97e6e5733`, `3b8aeb82b`), VOICE (`ad118523b`, `75d0d8125`, test passes), cloud sync (`ef3d7313b`), prov-admin (`09000a918`); still in working trees: CATALOG custom agents and CRM, CONN vault; open: MSG3 (04:52: `63e269b78` wires the messaging group in the core, so the bot tokens are live, but they still go only to the private `Redactor::new()` at `messaging-app/src/app.rs:116`-`:120`), Bitwarden (04:40: CONN's staged `bitwarden.rs:60`-`:62`, `:151` now registers the connect key and the API-key connect input as `registerRecord` does, `:825`; still not: the saved record at load `:319`, the unlock session key `:599`, the `secretFor` values `:498`, `:518`). Closes when these commit and the tests pass on the committed tree. Recheck 05:09 (`msg-qa-2.log`): `rp017_saved_messaging_tokens_are_redacted_in_the_process` still fails (the saved Discord test token is not redacted in the process) after MSG3 `63e269b78`. 05:28: CATALOG custom agent environment values fixed by test (`catalog-secrets-1.log`: `rp017_custom_agent_environment_values_are_redacted` 1 passed, no `#[ignore]`). The CRM part of `2bc230a70` stays code read only. 05:41: WF-PORT routine feed token: the hook is committed (`04bdfc737`, `FeedCipher::register_secret`, called on create and start as `routine-feed-server.ts:155`; its unit test checks the calls), but the app's side, `core/src/channels/routine_feed.rs:39`-`:42` (`register_secret_value(token, false)`), is in the working tree only; HEAD uses the default that does nothing. Closes when CORE3/WF-PORT commit it. 05:59: CONN `f6221600c` commits the Bitwarden connect registrations (`connectors/src/bitwarden.rs:60`-`:62`, `:151`). Still missing, all in `services/src/bw_host.rs` (no registration in the file, grep): the saved record at `load` (`:313`; TS `registerRecord` `bitwarden-connector-service.ts:824`-`:828`), the unlock session key (`:549`; TS `:599`), the `secret_for` answers (`:628`; TS `:498`, `:518`, `allowShort`). The agent host's `passwordVault` port is still a stand-in answering `None` (`agent-host/src/attention/ports.rs:316`). Owner: SVC2 (crate `services`). 06:04: new part, WS `648baa29c` local servers (`workspace-app/src/local_servers/service.rs`): neither the child's secret after decrypt (`:671`; TS `local-servers.ts:643`-`:644` `registerSecretValue(secret)`) nor the machine token before the publish (`:607`-`:613`; TS `:580`-`:587`) is registered, and `LocalServersOptions` has no hook for it (`:135`-`:152`). The core wiring (`core/src/channels/local_servers.rs`) is uncommitted, so not live yet. |
| RP-018 | high (security, once the agent channels run) | AGENT-ENGINES (read the source), RT-WIRE3 (pass it) | the agent host's sandbox and lock (`agent:*` turns, `background-processes`, failover) | `agent-host/src/engine_routes/workspace.rs:67` (`project_context` is always `None`, code); the stand-ins named in `providers/failover.rs:11` and `workspace_files.rs:11` (module text: the lock follows `access`); `engine_routes/boot.rs:64` `set_project_workspace` exists but nothing in `agent-host` calls it (grep) | by code read, no test yet; the fix adds a project source and its test |
| RP-019 | low | WF-PORT (WF-B owns the group) | `workflows:folders`, `workflows:folder-action` on a joined server without `workflow-folders-v1` | `crates/workflow-app/src/workflows/remote.rs:112` (working tree, uncommitted): the folders capability goes through `need`, so the error is `error.workflow.serverTooOld` | by code read, no test (the file is not committed; a test now could break the build when its API moves). Electron: `remoteFolders` (`workflow-handlers.ts:179`) throws `error.team.workflowFoldersUnsupported` ("Workflow folders are not supported by this connection."); the text is already in `workflows/text.rs:123` and unused Recheck 05:31: unchanged, still uncommitted (`remote.rs:105`, `:112`, `:119`-`:120`). 05:53: now committed unchanged in WF-B `605a70d47` (`remote.rs:105`, `:112`), so the wrong text ships once the group's remote line commits. Owner now WF-B. |
| RP-020 | low (was medium; API keys and browser session fixed) | AGENT-STORE (`lifecycle/removal.rs`), with BROWSER-PORT (agent browser session), MSG3 (messaging lanes), the API key part's owner | `agent:delete` | `crates/agent-host/src/lifecycle/removal.rs:235`-`:247`, `:276` (committed `ab771dee0`): the steps are seams that assume the part has no data | `crates/agent-host/tests/qa_review_agent_delete.rs` `rp020_a_deleted_agent_leaves_no_api_key_files`. 04:26: the API key part passes (`agent-delete-1.log`, 1 passed); 04:32: committed by AGENT-STORE in `c9c0ebd6a` (`removal.rs:312` `remove_api_keys`), my test is no longer ignored; still seams: `browser.clearAgentSession` (`:276`), `messaging.deleteForAgent` (`:235`), channel contexts (`:242`) 04:36: the browser session part is fixed too (`8c9c2b15e`: removes `<userData>/Partitions/codebot-browser-agent-<sha256(id)[:32]>`, as `browser-state.ts:25`, `:49`). Left: the seams of messaging lanes, channel contexts, approval automation, step details and library folders (their owners MSG3, AGENT-TASKS; low once the host runs) Recheck 05:28 after AGENT-STORE `f745d4b99`: the provider process stop and folder release now run (`removal.rs:283`-`:295`); messaging has a port (`set_messaging`), but only tests set it (grep), so the app still skips it (`:42`). Seams left: messaging (until MSG-DB sets the port), step details `:135`, routines `:170`/`:187`, channel members `:196` and contexts `:280`, approval automation `:220`, memory review `:252`/`:317`. Severity stays low. |
| RP-022 | high (raised 05:01: the agent channels run turns now) | RT-WIRE3 (`agent-host/src/engines.rs`), runtime engines owner, CLIENT (`providers/src/acp_facade.rs:382`) | the turn engine's finish-check texts, tool results, step facts, traces; the ACP prompt's instructions file text | `crates/agent-host/src/engines.rs:53` (no `register_redaction`), `crates/runtime/src/turn_lifecycle.rs:332` (private `Redactor`) | by code read, no test (see the detail) Recheck 05:01: RT-WIRE3 `173c49d49` wires the `agent` group in the core (`agent:send-message` runs a turn end to end, `tests/send_turn.rs`). Its new delivery prompt uses the process registry (`delivery_ports.rs:153`, `host.parts().redactor()`), but the turn engines are unchanged (`agent-host/src/engines.rs:55` `RuntimeService::new()`, private redactor at `runtime/src/turn_lifecycle.rs:332`, nothing calls `register_redaction`), and `providers/src/acp_facade.rs:382` still uses `Redactor::new()`. |
| RP-023 | medium (security, packaged app) | SHELL-FEAT (`tauri-shell/src/update.rs`) | the app update: which key may sign an update | `crates/tauri-shell/src/update.rs:2114`-`:2116` | code read, no test. A run-time `CODEBOT_UPDATER_PUBKEY` replaces the key built into the app, and the feed can come from `CODEBOT_UPDATE_URL` or the Settings URL. So whoever can set the app's environment (for example `launchctl setenv`) can make the packaged app install an update signed with their own key. Electron has no such switch: macOS updates must carry the app's own code signature (Squirrel.Mac), Windows updates the build's publisher names (`update-service.ts:100`, `windows-update-signature.ts:112`-`:123`). Fix: a packaged app uses only the built-in key; the run-time key only in a build that is not packaged (the mock feed tests). Not verified: whether the Tauri updater also checks the macOS code signature (I believe it does not). |
| RP-024 | high (security: an agent locked to its folders can write anywhere) | AGENT-PROV (`agent-host/src/providers/`) | agent turns of a Kimi agent whose workspace lock is on (`access: "workspace"`) | `agent-host/src/providers/runtime.rs:1044`-`:1046` (`runs_on_own_process` is always false: no own, confined process); `providers/acp_client.rs:12`-`:15` ("Not here: ... confinement"); `failover.rs:123`-`:125` refuses only when the computer cannot confine (`status.rs:379`-`:381`: true on macOS), so nothing refuses | code read, no test (05:28). Since AGENT-PROV `0f285a38d` Kimi starts in Rust (before: `nativeNotStarted`). TS gives a lock-enforced agent of a `confined-process` provider its own process inside the sandbox (`provider-runtime.ts:2801`-`:2825` `#ownProcessFor`; Kimi's `confine` at `provider-drivers.ts:1266`-`:1275`; the TS facade launch confines too, `rust-bridge/providers.ts:1420`-`:1424`). Rust runs every Kimi agent on the shared, unconfined `kimi acp` process. Codex is not affected (its own sandbox mode, `engine_routes/workspace.rs:98`). Ask: fail closed now (refuse a provider with no Rust confinement for a lock-enforced agent, as `workspace_only_unavailable` does when the computer cannot confine), then port `confineSpawnTarget`. Not filed: `redactValues` (TS Kimi passes none) and the private temp folder (TS Kimi passes none). The test (`tests/provider_switch.rs`) uses a fake CLI by an explicit path; the host reads no Kimi usage, so no real network. |
| RP-025 | medium (settings do not apply until a restart) | RT-WIRE3 (`agent-host/src/service.rs`, the installed `AgentService`) | reply style, skills, memory limit, host turn limits, browser profiles, provider settings, provider instances, routine records | `agent-host/src/service.rs` does not implement these `AgentService` methods, so the trait's silent no-op defaults answer (`app-services/src/agents.rs:101`, `:107`, `:110`, `:113`, `:116`, `:119`, `:133`, `:792`; and `notify_crm_changed` `:1056`, RP-009) | code read, no test (05:53; method: the trait's method names minus the ones in `service.rs`). The callers run today (`host-admin/src/handlers.rs:276`, `:461`, `host-admin/src/providers.rs:444`, `:868`, `prefs/browser_profiles.rs:566`, `:603`). TS: `responseStyleChanged`, `skillRevisionChanged`, `memoryLimitChanged` unload every agent's threads so the next turn uses the new setting (`agent-service.ts:2438`-`:2444`, `:2637`-`:2639`); `turnLimitsChanged` wakes waiting turns and sends `host-turn-limits-changed` (`:2629`-`:2635`); `notifyBrowserProfilesChanged` and `notifyProviderSettingsChanged` send `browser-profiles-changed` and a new `status` (`:3031`, `:3059`); `providerInstanceChanged` goes to the provider runtime (`:5835`). The other unimplemented methods mostly fail with "not ready" (visible), these are silent. |

### RP-001: a page chooses the explorer's root folders (read, write, rename, trash of any file)

`ipc_invoke` sends the renderer's first argument to the core unchanged (`core.request(&channel, first)`). The
workspace service takes the roots from `params.folders` when the params have them (`folders_for`); only without them it
asks the agent's folders (`config_folders`). The Electron adapter adds `folders` in the trusted main process. In Tauri a
page adds them. Electron: the roots are always `explorerScopeFolders` of the agent; `parseAgentRequest` keeps only
`serverId` and `payload`, so a renderer field `folders` has no effect.

Repro (test): roots = one project folder; `explorer:read` and `explorer:write` with
`{serverId: "local", payload: {scope, path: "<other folder>/secret.txt", ...}, folders: ["<other folder>"]}`. Today
the read answers the file's text and the write changes it. Expected: the refusal "This path is not in the folders of the
project." With the same call a page can write `~/.zshrc` or `~/Library/LaunchAgents/*.plist`.

Fix idea: for a renderer call the shell keeps only the contract's fields (`serverId`, `payload`) of a scoped channel, and
the core never reads trusted fields from a renderer call. Every new renderer method of the port has the same risk: a
port must not read a field that only the main process may set (folders, paths, `searchPath`, ids of the caller) from
the params of a renderer channel.

### RP-002: a page chooses the `git` program that the core starts

Same path as RP-001: `explorer:git-status|log|commit-files|diff` take `params.searchPath` as the `PATH` of the `git`
child (`Git::new(..., params.get("searchPath"), ...)`, then `command.env("PATH", path)`; Rust looks the program up in
the child's `PATH`). A page names a folder with its own `git` file, and the core runs it as the user.

Repro (test): a folder with an executable `git` script that writes a marker file; `explorer:git-status` with
`searchPath: "<that folder>"`. Today the script runs (the marker file is written; the answer is "Git reported an
error: "). Expected: the core uses its own `PATH` (Electron: the main process's login-shell `PATH`).

### RP-003: one window's `explorer:unwatch` stops the watch of every window

Electron keeps one watch per window: `subscriber(event.sender)` is the web contents id, `explorer.unwatch(String(
event.sender.id), ...)` removes only that window's watch, the watch ends when that window reloads or closes, and
`explorer:changed` goes only to the window that watches. The Rust handler uses one subscriber for every call
(`WATCH_SUBSCRIBER = "main"`). In Tauri every window (main and `chat-*`) calls the same core, so: (1) when the main
window and a chat window show the same agent's files, the window that closes its file panel (`dispose` sends
`unwatch`) stops the watch of the other one, and its file tree and Git panel stop updating; (2) each `watch` replaces
the other window's expanded folders; (3) a watch is never released when its window closes or reloads.

Repro (test): `watch` agent-1 as "main" (expanded `sub`), `watch` agent-1 as "chat-agent-1", `unwatch` as
"chat-agent-1", then write `sub/new.txt`: no `explorer:changed` comes. The test names the window `subscriber` in the
params (a proposal: the shell sets it from the web view label after it drops the page's own fields, see RP-001). A
control run without the `unwatch` gets the event.

### RP-004: `app:open-url` ignores the saved external link setting

Electron opens the link with `ExternalLinkOpener.open` (`openLink` in `application-services.ts`): when the setting
`codebot-external-link-preference-v1.json` names an app (`{target: {kind: "app", path}}`), the page opens in that
browser, with the fallback to the default browser and the `onFallback` notice; on Linux the default is `xdg-open`.
`native.rs` calls `app.opener().open_url(link, None)` and never reads the setting, while Tauri already saves it
(`app:set-external-link-preference` is TAURI). Repro: in Settings choose another browser for links, then click a link
in a chat: the default browser opens. Test: the shell is a binary crate and `native::call` needs an `AppHandle`, so a
test needs a seam (a function that maps the link and the setting to the opener call); the owner adds it with the fix.

Update 2026-12-10 02:15: the working tree has the fix (`links.rs`, untracked): `app:open-url` calls `Links::open`,
which reads `external_link.get()` of the core's `AppPreferences`, launches the chosen app (`open -a`, or the command
words on Windows and Linux), falls back to the default handler and sends `app:external-link-fallback` `{name}` to the
focused (else main) window. `open_with` has the seam (`Launcher`). Code read matches `ExternalLinkOpener.open`; moved
to Fixed when `links::tests` pass.

### RP-005: turning the remote session reuse off keeps the saved sessions

Electron's handler saves the preference and then runs `remoteSessionCache.setEnabled(saved.keepBetweenRuns)`. With
`false` the cache removes `codebot-remote-sessions-v1.bin` (the encrypted session ids of the joined servers, see
`remote-session-cache.ts` `#write`/`#remove`), and the next start does not read it. The Rust handler writes only the
preference file. Repro (test): a data folder with `codebot-remote-sessions-v1.bin`; `app:set-remote-session-reuse`
`{keepBetweenRuns: false}`: the file stays. Low today (the Tauri app has no remote client yet), but a user who turns
the reuse off expects the sessions to go, and the file stays from the Electron app.

### RP-006: on Windows the instructions file is revealed with a `\\?\` path

`find_file` uses `std::fs::canonicalize`, which gives a verbatim path on Windows (`\\?\C:\Users\...\AGENTS.md`).
`reveal_instructions` gives that path to `SystemDesktop::reveal`, which runs `explorer /select,\\?\C:\...`. Explorer does
not read verbatim paths: it opens its default folder and selects nothing. Electron: `realpath` gives `C:\...`, and
`shell.showItemInFolder` selects the file. The read and save work (file calls take verbatim paths). Fix idea:
`dunce::canonicalize` (as `crates/workspace/src/paths.rs`) or `strip_verbatim` (as `crates/workflows`). Repro (test,
Windows only): a workspace with `AGENTS.md`, `agent:instructions:reveal`: the revealed path starts with `\\?\`.

### RP-007: after "full access" the agent list in the renderer keeps the old access

`agentPermissionUpdate(agentId, "full")` sends `{access: "full", autoApprove: true}` (the usual permission change).
Electron, access is not `workspace`: the grant is written first; its listener `notifyAgentsChanged()` sends
`agents-changed` at once (with the old access), then `updateAgent` sends the agent's own events (new access). The last
list the renderer gets has `access: "full"`. Rust: `set_approval` builds the same `agents-changed` before the access
update, but `Prefs::call` sends it only after the whole call, while the agent host sends its own events at once
(`AgentDirectory::update_agent`: "The host sends its own events"). So the stale list (old access) comes last and the
renderer shows the old access. Latent until the agent host attaches (`RosterAgents` refuses `update_agent`). Fix idea:
send the answer's events when they happen (a sink in `Answer`), or build the `agents-changed` list at the end of the
call. Repro (test): a directory that sends its events at once; `update-settings {access: full, autoApprove: true}` on
an agent with `workspace` access: the last `agents-changed` has `access: "workspace"`.

### RP-008: `app:open-url` input errors have other texts

Electron: `payloadHandler(stringPayload("URL", INPUT_LIMITS.browserUrl), (url) => openHttpLink(url, openLink))`.

| Input | Electron (`requireString`, `new URL`) | Tauri (`native.rs:126`, `http_link` `:61`) |
| --- | --- | --- |
| not a string | `URL is required.` | `The URL must be text.` |
| `""` or only spaces | `URL is required.` | `Invalid URL.` |
| over 8,192 | `URL is too long.`, UTF-16 units | `The URL is too long.`, Unicode scalars (`chars().count()`) |
| not a URL | `TypeError: Invalid URL` (Node's text, no period) | `Invalid URL.` |

So a URL of 4,097 emoji (8,194 UTF-16 units) opens in Tauri and is refused in Electron (checked with Node:
`new URL("not a url")` throws `TypeError: Invalid URL`; `"😀".repeat(4097).length` is 8194). The marketplace shows the
cause of a refused link (`marketplace-controller.ts:1683`). Fix: `require_string("URL", 8192)` with `js_length`, as
`app_prefs.rs` does, and `Invalid URL` for a parse failure; change the texts that `native::tests` pins. Test: the
shell is a binary crate, so the check goes in `native::tests` (owner file).

### RP-009: no `crm-changed` reaches the app windows

Electron: every CRM change calls `changed`, which is `agentService.notifyCrmChanged()`. The changes are
`setSettings` (on or off), `apply` (ok), the source actions, the end of every Stripe sync, and the 5-minute poll.
The call sends `agent:event` `{ serverId: "local", event: { type: "crm-changed" } }` to every app window
(`forwardAgentEvent`). The CRM page reloads on it (`crm-port.ts` `onChanged`, `crm-controller.ts` `reload`).

Tauri: `channels/crm.rs:56` passes `services.agents().notify_crm_changed()`. No `AgentService` overrides
`notify_crm_changed` (the trait default at `app-services/src/agents.rs:911` does nothing), and the core installs no
agent host. So the CRM page does not see the end of a background Stripe sync: the source stays "syncing" until the
user acts. A change in one window does not reload the other windows.

CATALOG asked RT-WIRE3 for the override (integration-health, CATALOG item 5), but the 10 rows are TAURI now. Fix: when
`AgentHost` is installed, override `notify_crm_changed` with `emit({ type: "crm-changed" })`. Until then, use the path that
`workflows/service.rs:161` (`agent_event`) already uses: call `services.agents().emit_event(event, None)`, and when
it returns false, send `agent:event` `{serverId: "local", event}` through `Context::emit`.
The same loss is in `leftover` (CATALOG-B, registered, rows PORT). `LeftoverHost::notify`
(`app-catalog/src/leftover/host.rs:278`) calls `emit_event` and ignores the `false`, so `leftover-changed` and the
reminders reach no window. Repro (test): start the core with a data folder
and an app-event sink. `crm:set-settings {enabled: true}` returns `{enabled: true}`, but no
`agent:event` with `crm-changed` arrives.

### RP-010: a sensitive provider variable can be removed while its secret value stays stored

The `hostAdmin` group is registered in the core, so the renderer reaches it now. The core installs no
`ProviderSecrets` (`channels/host_admin.rs` never calls `set_secrets`), so `HostAdmin` uses `NoSecrets`. Its
`set_secrets` refuses a write with "not ready", but a delete returns `Ok` and does nothing (`ports.rs:88`). The result:

- `get-provider-environment` shows every sensitive variable as `stored: false`.
- Every save that keeps a sensitive variable (`value: null`) is refused (`customAgentEnvValueMissing`).
- A save with a new value is refused ("not ready").
- The only save that works removes the sensitive variables. Electron then deletes their values from the provider
  credential store (`setSecrets([[name, null]])`). Tauri writes the file without the names and deletes nothing.
  So the API keys stay in the credential file, and no name points to them.

`set-provider-instance` has the same path (`codebot:provider-env:<provider>@<account>:<name>`).

Fix: install the real store in the core. `codebot_provider_admin::credentials` already has `secret` and
`set_secrets`; call `host_admin(context).set_secrets(...)`. Until then, `NoSecrets::set_secrets` must refuse a
delete too, so that the file and the store stay in step.

Repro (test): the file lists `API_TOKEN` as sensitive, with no secrets installed.
`set-provider-environment {provider: claude, variables: []}` succeeds, and the file loses `API_TOKEN`.

### RP-011: turning browsing memory off keeps the user's browsing history

Electron: `browsingMemory.onChange(({ enabled }) => { if (!enabled) userBrowsing.clear() })`. `clear` removes
`codebot-browsing-steps-v1.json`, which holds the hosts and paths of the pages that the user opened. The handler
in `handlers.rs:230` calls `self.user_browsing().clear()`, but the core installs no `UserBrowsing`, and
`NoUserBrowsing::clear` does nothing. So the user turns "learn from browsing" off, the answer is `{enabled: false}`,
and the history stays on disk. This is a privacy promise that is not kept. Fix: install a `UserBrowsing` that removes
the file (and its write path), as `UserBrowsingLog.clear` does. At minimum, the default must delete the file in the
data folder. Repro (test): with memory on and a steps file present, `set-browsing-memory false` returns
`enabled: false`, but the file stays.

### RP-012: the voice model of this computer answers "not ready"

Electron `getVoiceModel` (local) is `voiceModel.snapshot()` of `HostVoiceModelService`, over the voice service
that also answers `voice:*`. The core registers the `voice` group (`codebot_voice`, `dictation.get_model_statuses`),
but `channels/host_admin.rs` never calls `host_admin(context).set_voice(...)`. So `HostAdmin` keeps the default
`VoiceModels`, and every method answers `error.app.notReady`. Settings > Server > Voice model shows an error, and
"download" or "remove" fails. Fix: install a `VoiceModels` adapter over the shared voice service of the `voice` group.
Repro (test): start the core with a data folder; `host-admin:get-voice-model {serverId: "local"}` answers an error.

### RP-013: flipped channels refuse every other server, now that servers are live

The core now registers `servers` (`channels/servers.rs`: the manager reads `codebot-remote-servers-*.json`, installs
itself with `services.install_servers`, and starts the event sockets). So the user's joined servers are listed and
can be selected in Tauri.

For another server, Electron sends these 26 TAURI channels to the host (`remoteServers.request(serverId, ...)`).
They are 19 `agent:admin:*` (host settings, backup models, new chat, plan card, builtin memory, fast mode, agent
defaults, default choice, browser computer sharing, settings), `agent:instructions:read` and `:save`, and 5
`replies:*`. Their groups have `remote: &[]`, so the shell refuses them with "Remote server not found."
(`require_local_server`). The settings, the instructions and the reply rules of every agent on a joined server do not
open.

"Limits of the TAURI rows" in `tauri-ipc.md` says that the shell has no server client yet. That is no longer true.

Fix: each group routes another server itself, through `services.servers()`, with the capability checks and texts of
the TypeScript `remote*` helpers (`error.agent.settingsLocalOnly`, ...). Then list the channels in `remote`. Until
then, mark these rows as local-only in `tauri-ipc.md`. The same gap is in the PORT groups that are registered now
(`workflows` 30, `projects` 23, `vault` 5, `password-managers` 4, `bitwarden` 3, `routines` 14,
`routine-results` 3): they must route, or stay off, before their rows flip. Repro (test): `routes_remote` is false
for all 26 channels.

Update 2026-12-10 02:52: the checkpoint at 02:48 flipped 372 rows to TAURI (581 now). 112 of them are scoped, have a
real Electron `remote` branch (no branch is a plain refusal), and are in no `GROUP.remote`. None of the Rust ports has
remote code (no `servers()` call in `workflow-app/src/{workflows,projects,routine_results}` or
`connectors/src/{vault,password_managers,bitwarden,onepassword}`), and `agent_groups` answers "Remote server not found."
for every other server.

| Owner | Group | Rows |
| --- | --- | --- |
| WF-PORT | `workflows` | 24 |
| WF-PORT | `projects` | 23 |
| WF-PORT | `routineResults` | 3 |
| WS | `explorer` | 15 |
| REV-BD | `agentRoutines` (with `agent:automation-run-command`) | 8 |
| REV-BD | `agentMemories` | 7 |
| REV-BD | `channelRoutines` | 6 |
| REV-BD | `channelMemories` | 5 |
| REV-BD | `sharedTables` | 2 |
| CONN | `vault` (`host-*`) | 8 |
| CONN | `passwordManagers` (`host-*`) | 5 |
| CONN | `bitwardenConnector` (`host-*`) | 3 |
| CONN | `onePasswordConnector` (`host-*`) | 3 |

Some Electron queries answer a server without the capability with an empty value, not an error (`shared:list-tables`
gives `[]`). Tauri gives an error for every server that is not `local`, so these views show an error on every joined
server. Repro (test): `rp013_b_the_rows_flipped_at_0248_route_other_servers`, `routes_remote` is false for all 112.

Update 2026-12-10 03:56, RP-013 (c): the coverage of 03:44 (`cc7156220`, CORE3's new "local server only" mark) lists
66 TAURI rows as local-only that the two lists above missed. Every one has a real Electron `remote` branch (each
`remote:` of the handler read; list in `$OBC/logs/review-port/local-only-remote-branches.txt`), none is a plain
refusal:

| Owner | Rows | Electron |
| --- | --- | --- |
| RT-WIRE3 | 64 `agent:*` (8 added 04:06 from `84ed93f5a`: update, delete, send-message, delete-conversation-message, acknowledge-failed-turn, clear-context, delete-history, compact-context): status, list, models, sidebar layout and pins, hidden, notification levels, avatar, conversation read and search, message links, reads, queue, waits, pins, the 21 `agent:tasks:*`, prompts, approvals, browser secret and takeover | `agent-handlers.ts` (`remoteServers.request`, `readRemoteAgentStatus`, `remoteTaskRequest`, capability fallbacks such as `{ agents: [] }`, `[]`, `null`) |
| RT-WIRE3 | `background-processes:list`, `:stop` | `background-process-handlers.ts` (`requireRemoteSupport`, `BACKGROUND_PROCESSES_ROUTES`) |
| WF-B | `workflows:start-run`, `run-step`, `stop-step`, `stop-run`, `retry-step`, `decide`, `github-run-last-event` | `workflow-handlers.ts` (`remote`, `remoteGitHub`) |
| PREFS | `agent:admin:preview-template` (in progress: the working tree's `prefs/remote.rs` `AGENT_ADMIN` has publish, unpublish and the two adds, not preview) | `agent-admin-handlers.ts:369` (`remotePublish`, `error.team.agentPublishUnsupported`) |

On a joined server the agent list, chats, threads, queue, prompts and approvals, and workflow runs do not open in
Tauri; 74 rows in all. Test: `rp013_c_the_local_only_rows_of_0344_route_other_servers`. CORE3: add
`LOCAL_ONLY_AT_0344_WITH_A_REMOTE_BRANCH` to the lists that `ipc-coverage.ts` reads for the RP-013 mark.

### RP-014: on Windows, imported files and skills go to the drive of the current folder (2026-12-10 02:57)

`resolve` (`archive.rs:502`) is the port of Node's `path.resolve`. On `Component::Prefix` it sets the target to
`C:`; then on `Component::RootDir` it sets the target to `\` (`PathBuf::from(component.as_os_str())`) and so drops
the drive. `resolve_root` gives this to `write_tree` (the skill staging folder `<workspace>/.codebot-skill-staging/
<slug>`) and to `write_imported_files` (`<workspace>/Imported files`, and the Hermes import). On Windows every file
then goes to `\Users\...` on the drive of the process's current folder. When the agent workspace is on another drive,
`create_dir_all` makes the folders on the wrong drive, the files go there, the library publish reads the right
(empty) folder and fails, the agent is deleted, and the cleanup (`remove_dir_all(target)`) removes the right folder,
so the files stay on the wrong drive. Node keeps the drive. Fix: on `RootDir`, `target.push(component)` (keeps the
prefix). The same function is used for the safety check, so that check stays right with the fix. Repro (test, on
Windows with the temp folder on another drive than the current folder, as on GitHub's Windows runners): the skill
file and the imported file are not in the workspace.

### RP-015: on Windows, a second copy of an imported file can get a wrong path (2026-12-10 02:57)

`extname` (`archive.rs:557`) looks for the last part after `/` only. `copy_name` gets the full target path, which on
Windows has `\`. Node's `path.extname` on Windows splits at both. So for a file with no extension in a workspace path
with a dot (`C:\Users\john.doe\...\notes`) the copy is `C:\Users\john (2).doe\...\notes`: that folder does not
exist, and the file is skipped with "the file notes is skipped". A dot file gets `... (2).bashrc`, not `.bashrc (2)`.
Fix: split at `std::path::is_separator` for the target path (the archive name in the warning keeps `/`). Repro (test,
Windows): the copies `notes (2)` and `.bashrc (2)` are missing.

### RP-016: the app core installs no agent service (2026-12-10 03:05)

`AppServices::install_agents` is called only in tests; `crates/agent-host/src/service.rs` says the core installs the
host, but no core code does. So every TAURI row that uses `services.agents()` gets the not-ready defaults:
`list_agents` is `[]` and every change fails with "CodeBot is not ready.". Effects: `projects:create-agent`,
`agent:admin:add-template-agent`, templates and marketplace installs fail; `projects:delete` keeps the agents that
the project made (Electron deletes them); `custom-agents:delete` does not move the agents that use the custom agent
to a built-in model (Electron `CustomEndpoints.removeCustomAgent`), so they keep a removed model; `custom-agents:save`
always answers `restart: "not-running"`; `leftover:start-job` fails; CRM and leftover events are lost (RP-009).
Projects' `reconcile` is safe (it waits for `agents_loaded`). Fix: install the agent host in the core, or keep these
rows PORT. Next session: run the test first (it was not built yet).

### RP-021: a template with a saved secret goes to the marketplace (2026-12-10 04:29)

Electron checks the template snapshot before the upload with `containsSecret` of `@codebot/logging`, the process
registry that holds every secret the app registered (vault items, agent and provider API keys, custom agent values,
CRM keys, ...): `assertNoSecrets` (`src/main/agent-template-service.ts:198`, `:432`) refuses with
`error.marketplace.secretInName`/`Title`/`Instructions`/`Routine`/`Skill`. The Rust `assert_no_secrets`
(`crates/app-catalog/src/templates/contract.rs:257`-`:264`, called by `templates/mod.rs:167` before the form is
posted) makes a new `codebot_runtime::redaction::Redactor::new()`, which knows only the built-in patterns. So a
saved password or key written into the instructions, a routine or an embedded skill passes and is uploaded. Fix:
`codebot_runtime::redaction::contains_secret(field)` (the process registry). Test: the file above (a neutral value
that the built-in patterns do not catch, registered in the process registry).

### RP-022: the turn engine of the Tauri host redacts without the registered secrets (2026-12-10 04:29)

The Rust turn engine redacts its texts with its own `Redactor` (`runtime/src/turn_lifecycle.rs:332`): tool results
for the finish check (`turn_lifecycle/notify.rs:761`), tool failure texts (`:701`), step facts and details
(`:752`, `:777`-`:787`), traces (`:764`, `turn_traces.rs:89`). That redactor gets secrets only from the
`runtime:redaction.registerSecretValues`/`registerPublicValues` calls of a TypeScript side (`runtime/src/rpc.rs:80`-
`:85` -> `host_ports/engines.rs:507`). The Tauri host makes the engines with no TypeScript side
(`agent-host/src/engines.rs:53` `Engines::with_data(RuntimeService::new(), ...)`), and nothing in `agent-host`,
`core` or `tauri-shell` calls `register_redaction` (grep). So only the built-in patterns apply. Electron's turn loop
uses the process registry: `redactText(hooks.redactMcp(text))` for the finish-check request and tool results
(`turn-lifecycle.ts:942`, `:2889`, `:3867`, `:3884`), `thread-items.ts:628`, `turn-traces.ts:74`. The finish-check
texts go to a model, so a registered secret in a tool result is sent. (Electron's `RustTurnRoute` does not feed the
engine either; the TS loop is the reference.) Fix: the host feeds its engines from the process registry (each
`register_secret_value*` also reaches `Engines::register_redaction`, or the lifecycle redacts with
`codebot_runtime::redaction` when there is no TypeScript side). Downstream re-redaction of the step details was not
traced end to end; the mailbox text uses the process registry (`agent-host/src/mailbox/mod.rs:37`).
Same family (04:30): the ACP client facade makes its own `Redactor::new()` (`providers/src/acp_facade.rs:382`,
CLIENT) and passes it to `TurnContext::take` (`acp_facade.rs:1737` -> `runtime/src/prompts/turn_context.rs:546`), so
the agent's instructions file text that goes into an ACP prompt is cleaned only by the built-in patterns; Electron
uses the process registry there (`developer-instructions.ts:154` `redactText(file.text)`, via `acp-client.ts:2581`).
The fix is the same: the process registry (`codebot_runtime::redaction::process_redactor()` at each use, or a
redactor that reads the registry).

### RP-020: deleting an agent leaves its API key files and browser session on disk (2026-12-10 04:17)

Electron's `AgentRemoval.deleteData` (`src/backend/agent/agent-removal.ts:235`-`:246`) removes the agent's messaging
lanes, channel contexts and its API keys (`AgentApiKeys.removeAgent`, `agent-api-keys.ts:156`: `rm -r
<userData>/agent-api-keys/<agentId>` and the agent's key folder), and after the record goes it clears the agent's
browser session (`:296` -> `browser-host.ts:3997` `clearTabSession`: the `persist:` partition's storage and cache,
so the agent's cookies and sign-ins). The Rust removal (`ab771dee0`) keeps these as seams that log at debug level and
do nothing: `messaging.deleteForAgent` (`removal.rs:235`), `channels.clearAgentContexts`, `apiKeys.removeAgent`
(`:243`-`:244`), `browser.clearAgentSession` (`:276`), also `approvalAutomation.deleteAgent` (`:182`),
`stepDetails.deleteAgent` (`:97`), `libraryFolders.removeAgent` (`:349`). The module text says each seam "does what
the TypeScript app does when that part has nothing for the agent", but the Tauri app opens the Electron data folder in
place (D6), so an agent made in Electron has these files. Result: after `agent:delete` in Tauri, the agent's saved
API key files and its browser cookies stay on disk, and its messaging and channel data stay in the database.
The workspace and avatar delete itself is safe (`store/mod.rs:793`: `validate_agent_id`, fixed roots). Fix: at least
`apiKeys.removeAgent` (a plain `remove_dir_all` of `<userData>/agent-api-keys/<id>` after `validate_agent_id`) and the
session partition delete before `agent:delete` goes live; the other seams with their parts. Test: an agent with a
`agent-api-keys/<id>/x` file in a temp data folder, `delete_agent`, the folder is gone.

### RP-018: an agent in a locked project runs without the project's folder lock (2026-12-10 04:05)

Electron: `agentLockLevel` (`src/backend/lock/lock-level.ts:14`) takes the project's `accessLevel` (`strict`, `normal`,
`edit`) before the agent's own access, so an agent with full access in a `strict` project is locked; the sandbox
(`workspace-sandbox.ts:34`-`:75`) also uses the project workspace as the working folder, adds the project folders, and
leaves the shared folder out of the writable roots when the lock holds. The source is `setAgentProjectContextSource`,
set when the projects start.

Tauri: the agent host never asks for a project (`engine_routes/workspace.rs:67` returns `None`; the module text calls
it a known difference until RT-WIRE3's projectContext part). `agent-host` does not depend on `workspace-app`, so the
shared `codebot_workspace_app::ports::ProjectContexts` that WF-PORT now sets (W-12) does not reach it. Result, once
RT-WIRE3's working tree installs the host in the core (`core/src/channels/agent.rs:105`): an agent with full access in
a `strict`, `normal` or `edit` project runs with lock level `open` (no folder lock, shared folder writable, no
excluded folders), in the agent's own folder instead of the project's, without the project's folders. Projects are
already live in Tauri (`projects:*` registered). Fix: RT-WIRE3 passes the shared `ProjectContexts` (or a
`Fn(agent_id) -> Option<Value>`) in `AgentHostConfig`; AGENT-ENGINES reads it in `project_context`, the failover and
workspace-files stand-ins, and calls `set_project_workspace` for the boot recovery, with a test: an agent with full access in a `strict` project gets `lockLevel` `strict`, no shared root in
the writable roots, and the project workspace as working folder. The `agent:*` rows are already TAURI; RP-016's fix (RT-WIRE3's working
tree) makes them live, so this fix should land with it or before it.
Recheck 04:40: unchanged (`workspace.rs:67`). AGENT-PROV's `6288d8711` says the same for the provider part:
`failover.rs:11`, `:128` (`lock_enforced` uses the agent's own access, no project) and `providers/host_hooks.rs`
(module text: `projectProviderUse().forcesOn` skipped, "no project provider use in the host"), so a project that
forces a provider on does not either. Same source fixes both.

### RP-017: the flipped ports do not register their secrets for redaction (2026-12-10 03:05)

Electron calls `registerSecretValue(s)` for: vault items (`vault-service.ts` `registerSecrets` after load and every
change), custom agent environment values (`custom-agent-store.ts`), the CRM Stripe key (`crm-inputs.ts`), event
webhook secrets (`host-events-service.ts`), the routine feed token (`routine-feed-server.ts`), the voice API key
(`voice-api-key-store.ts`), the cloud sync app password (`cloud-sync-service.ts`), Bitwarden and password manager
values (`bitwarden-connector-*.ts`, `password-managers-handlers.ts`, `proton-pass-driver.ts`). In Rust only
1Password, GitHub, messaging, MCP, provider-admin and the agent host call `codebot_runtime::redaction`. The Tauri shell
redacts its log lines and browser text with that registry (`features/logs.rs`, `browser.rs`), so these values stay
readable there. Fix: each port registers the same values at the same points.

Update 2026-12-10 03:48 (MSG3): the messaging app registers its tokens, but only in its own `Redactor`
(`crates/messaging-app/src/app.rs:122`: the `SecretSink` of `CredentialStore` writes to `redactor`, which only the
messaging ports read, `ports.rs:130`, `:135`). Electron's `messaging-credential-store.ts:25` calls the process-wide
`registerSecretValue` for every value but the display names. So a Slack, Discord or Telegram bot token in a main.log
line or a browser page stays readable in Tauri. Fix: the sink also calls
`codebot_runtime::redaction::register_secret_value(value, false)`. Test:
`crates/messaging-app/tests/qa_review_secrets.rs` `rp017_saved_messaging_tokens_are_redacted_in_the_process` (a saved
credential file, then `MessagingApp::with_stores`, which loads it; the process `redact_text` must hide the token). Run 04:05: fails as filed (Slack `xoxb-` and Telegram
`<id>:<35>` tokens are hidden by the built-in patterns anyway, so the test uses a value with no pattern). The same
sink carries the ingress queue private key (`messaging-app/src/queue_key.rs:45`, `:61`; Electron
`ingress-queue-key.ts:27` registers it process-wide), so the one fix covers both.


Update 2026-12-10 04:11 (CONN, SVC2: Bitwarden; checked against `bitwarden-connector-service.ts`): the connect
inputs register as in TS (`connectors/src/bitwarden.rs:60`-`:62` = `:826`-`:828` for the API key form; `:151` =
`:343`). Missing: (1) the saved record at load. TS `#loadTypeScript` calls `registerRecord(record)` (`:319`: client
id, client secret, master password with `allowShort`); `BwHost::load` (`services/src/bw_host.rs:313`) and
`Bitwarden::load` (`connectors/src/bitwarden.rs:126`) register nothing, so after a restart these values are not
hidden until the next connect. (2) The session key that the API key unlock prints (`:599`
`registerSecretValue(key)`): `bw_host.rs` has no registration at all (grep). (3) The secrets that `secretFor` returns
(`:498`, `:518`, `allowShort`): 1Password and Proton register theirs (`onepassword/mod.rs:832`,
`password_managers/proton.rs:983`); for Bitwarden, check when the agent host's `passwordVault` port is wired (today a
stand-in that answers `None`, `agent-host/src/attention/ports.rs:316`). 1Password (`onepassword/mod.rs:278`, `:389`,
`:632`) and Proton (`proton.rs:274`-`:275`, `:444`, `:465`-`:471`, `:688`, `:762`) match the TS sites by code read.
Severity of this part: medium (the values stay in memory and reach logs only through error texts). No test yet: a
test needs a saved Bitwarden record and `Bitwarden::load` on a temp folder; CONN can add it with the fix.

Update 04:14 (VOICE, AUTH-B, working trees): VOICE's `ApiKeyStore::with_secret_sink` (`voice/src/prefs.rs`) registers the
key at load and at save, and not a save that the cipher refuses, as `voice-api-key-store.ts:44` and `:62`-`:66`;
`channels/voice.rs` passes the process registry. Its test `prefs::tests::api_keys_reach_the_log_redaction` is queued
(`$OBC/logs/review-port/voice-shell-1.log`). AUTH-B: cloud sync registers the poll token and the app passwords
through `CloudSync::on_secret` (`core/src/channels/cloud_sync.rs:49`). 04:19: committed: cloud sync (`ef3d7313b`), the voice key stores
(`ad118523b`); still uncommitted: the voice hookup to the process registry (`core/src/channels/voice.rs`). 04:25:
`prefs::tests::api_keys_reach_the_log_redaction` passes (`voice-shell-1.log`, 1 passed).
## Watch (not a bug yet; check when the named part lands)

- W-23 (for AGENT-ATTN, AGENT-TOOLS; 2026-12-10 06:19, SECURITY, medium while it lasts): after `f28f40f56`,
  `redactMcpForAgent` in the host is `redact_secrets` (`agent-host/src/tools/host_env.rs`), which masks only the MCP
  values that were registered: secret-named variables and headers (`mcp/src/redaction.rs:61`-`:72`). TS masks every
  variable value, header value and URL query of the MCP configs (`mcpSecretValues`, `mcp/src/redaction.rs:76`;
  `agent-service.ts:2323`, `codebot-tool-router.ts:584`, `:2447`). So agent-facing text can show a non-secret-named
  value (a database URL, a `?key=` query). Closed when AGENT-ATTN commits `service_parts/mcp.rs` (`redact_for_agent`,
  `:271`, uncommitted) and host_env calls it again.
- W-22 (for RT-WIRE3; 2026-12-10 06:16, SECURITY, low; opt-in only): `CODEBOT_PORT_TRACE` (`611f02d58`) prints engine
  error texts and reply messages to stderr unredacted (`agent-host/src/ports/mod.rs:734`-`:738`, `turns.rs:406`, `:480`;
  also `conversation.rs:64`, `conversation/ports.rs:103`). Provider and port errors can carry keys or chat text. Ask:
  pass the texts through `codebot_runtime::redaction::redact_text`, and note that the local server child inherits the
  variable (`workspace-app/src/local_servers/lines.rs:185` drops only `ELECTRON_RUN_AS_NODE` and `CODEBOT_DEV_*`).
- W-21 (for AUTH-B, CORE3; 2026-12-10 06:14, SECURITY, none now (live pages are off by default and not in the mod tree),
  HIGH once `CODEBOT_TAURI_LIVE_PAGES` is on; code read only, Tauri ACL rule from the Tauri capability docs, not run):
  AUTH-B `2bd37cec2` puts each live page in a child web view of the main window (`tauri-shell/src/live_pages/mod.rs:246`,
  `:290` `window.add_child`). `capabilities/default.json` grants by `"windows": ["main", ...]`, and Tauri applies a
  window capability to every web view in that window; the `codebot-live` scheme counts as a local origin. The `guard`
  (`mod.rs:117`-`:130`) wraps only the app's invoke handler, not plugin commands, and the bridge keeps
  `__TAURI_INTERNALS__` and `webkit.messageHandlers.ipc` reachable (`bridge.js:8`, `:383`). So a page script (made by an
  agent or shared by another person) can call `plugin:event|listen` with an `Any` target or `AnyLabel main` and get
  every app event the main window gets (`shell.rs:255`-`:268`: a listener without a target passes the filter): chat
  text, agent events, settings. Electron's live page preload has no access to the app's IPC events. Fix proposal: grant
  `default.json` by `"webviews"` (the window's own web view has the window's label) so `live-page-*` gets nothing, and
  a test that a `live-page-x` web view in `main` is refused `plugin:event|listen`. Second gap (AUTH-B knows,
  `auth-b.md:80`): no request filter in WKWebView, and app pages have only `webrtc 'block'`
  (`cloud-sync/src/live/host.rs:33`), so a page can fetch loopback and LAN addresses; TS refuses every network request
  that does not reach the public network (`live-page-host.ts:258`-`:267`). Both must be closed before the flag is on.
  Read, no bug: permissions denied, new windows denied, previews in their own window with `connect-src 'none'`.
- W-20 (for SRV2; FYI HOST-SRV owners; 2026-12-10 05:29, SECURITY, low now, high once agent events are served): the Rust
  Team API host has no agent access store. SRV2 `2ac686665` `/v1/events` (`host/src/api_events.rs:7`-`:9`) treats every
  agent as `manage` for every member. TS passes `options.agentAccess` in the app (`application-services.ts:821`,
  `host-service.ts:542`), so a member with `none` for an agent cannot mark typing on it (`team-api-server.ts:2443`)
  and is kept out of its events, snapshots and routes (`:2839`-`:2862`, `:3300`). Today only typing is affected (a
  `none` member can show typing on that agent to the others). Check when agent events, runtime snapshots or agent
  routes land in the host: they must read the real levels (`agentAccess.levels(serverId)`;
  `codebot_team::auth::agent_access_level` exists, `team/src/auth.rs:113`), not the `manage` default.
  Read, no bug: the upgrade refusals and their order (426 without the v1 protocol, 401 for a bad or long token, 404)
  match TS (`api_server.rs:494`-`:533` = `team-api-server.ts:715`-`:765`); the tests and the recorder use loopback
  only.
  06:24: SRV2 `6344d5e8d` adds the agent view for routes (`host/src/api_routes/agent_view.rs`): `level` gives
  `manage` without the store, `#blockedAgentIds` skips admins, `require_level` answers 404 for `none` and 403 otherwise;
  all = `team-api-server.ts:2839`-`:2858` and `request-helpers.ts:278`-`:290`. The app's adapter that reads the real
  levels (`core/src/channels/host/team_routes.rs:78`-`:91`) is uncommitted. `/v1/events` still has no store
  (`api_events.rs:7`-`:9`), so W-20 stays open for typing and for agent events when they land.
- W-19 (for SHELL-FEAT; 2026-12-10 04:50, SECURITY, low; read of the uncommitted `tauri-shell/src/features/protocols.rs`):
  the headers match Electron (`Content-Security-Policy: sandbox` for `text/html`, `application/xhtml+xml`,
  `image/svg+xml` as `chat-visual-protocol.ts:37`; `nosniff`; inline `Content-Disposition`; ranges 206/416). One
  difference: `trusted_origin` (`:166`-`:176`) gives CORS read access to every `http://localhost:*` and
  `127.0.0.1:*` origin in a debug build, and always to the Tauri origins. Electron's `isTrustedRendererUrl`
  (`trusted-renderer.ts:1`-`:13`) trusts only the one dev server origin when `ELECTRON_RENDERER_URL` is set. All
  test and QA runs use debug builds, and agents' dev servers run on localhost ports. Ask: trust only the configured
  dev server origin (`devUrl`), as Electron does. Recheck when the file is committed.
  05:03: committed in `2d8af5d50`, `trusted_origin` unchanged (`protocols.rs:166`-`:175`).

- W-18 (for PROV-ADMIN and CORE3; FYI QA-E2E; 2026-12-10 04:46, TEST SAFETY, high): a shell started with a fresh
  test data folder downloads Bun from the real npm registry at start (OpenCode is not downloaded at start: `e2e.md:54`). `provider-admin/src/admin.rs:383`-`:389`
  starts `ensure_tool_runtimes` when setup is not completed (always true in a new test profile) or MCP servers are on;
  the core calls `start` whenever it has an app version (`core/src/channels/provider_admin.rs:150`-`:156`), and
  `provider-admin/src` has no test-mode check (grep, 04:56);
  the HTTP client uses `.no_proxy()` (`provider-admin/src/http.rs:107`). QA-E2E saw it happen in run `tp5`, which ran in test mode (`tauri-session.ts:187` sets `CODEBOT_SHELL_TEST`), and now runs
  the shell under a loopback-only `sandbox-exec` profile (`e2e/harness/shell.ts`, `da94a3171`). That covers only
  QA-E2E's macOS runs: a stream that starts the shell by hand with `CODEBOT_SHELL_TEST=1` (port-rules data folder, no
  proxy), and Linux or Windows CI, still reach npm. QA-E2E's env-proxy ask helps only where a proxy is set. Ask: in
  `CODEBOT_SHELL_TEST` mode, the tool-runtime installer makes no network call (refuse with the normal download error, or
  use a local registry address given by the test), and a test proves it (a test-mode start with setup not completed
  sends no request). Until then: do not start the shell by hand outside the e2e harness.
  04:48: QA-E2E `297e03315` runs the `browser` scenario without the sandbox (Chrome cannot start inside it) and
  blocks the runtime downloads by making `<user data>/provider-runtimes/.downloads` a file (`tauri-session.ts`). That
  run is then kept in only by the egress proxy: the other `.no_proxy()` clients (GitHub, voice, MCP fetch) are not
  blocked, and I did not check whether the test Chrome's own traffic goes through the proxy (not verified).
  05:13: HEADLESS `a28ef12e3` commits `smoke.sh` `SMOKE_REAL=1` (test mode, test keys, `HOME` in the run folder: the
  W-14 part is done) but does not sandbox the child. The child is a full core with an app version
  (`tauri-shell/src/main.rs` `run_local_server_child`, `7a6a241ed`), so it should start the provider runtimes and the
  Bun download like the app. HEADLESS's own 05:12 run used no sandbox (`headless.md`); QA-E2E-B wraps it in
  `sandbox-exec`. Not verified that this run reached npm. Ask (HEADLESS): on macOS, `smoke.sh` runs the real child under
  the loopback-only profile itself.
  05:28: verified. The 05:12 run's data folder has a full Bun download from npm:
  `$OBC/data/headless/run-41457/user-data/provider-runtimes/.downloads/bun-darwin-arm64-1.4.5.partial` (41036588 bytes,
  the `expectedBytes` of its `.partial.json`, URL `https://registry.npmjs.org/@oven/bun-darwin-aarch64/...`).
  05:48: the HEADLESS part is fixed: `2e70417cd` runs the real child under `sandbox-exec` with the loopback-only
  profile and refuses to run without it (not macOS: exit 2). Still open: the app itself has no test-mode gate on the
  Bun download (PROV-ADMIN, CORE3), so any other unsandboxed test-mode shell run still reaches npm.

- W-17 (for the manager and the user; 2026-12-10 04:45, SECURITY, trust boundary, high; not a parity bug: TS and
  Rust do the same): channels take file paths from the renderer, and the main side reads, uploads, grants or runs them.
  A compromised renderer (XSS in a page, a bad live page) could use them. Found by code read, no test.
  1. `agent:import-attachments`: the renderer sends `paths` (Electron preload `getPathForFile`,
     `src/preload/index.ts:623`). Local: the file is copied into a draft (TS `attachment-handlers.ts:146`; Rust
     `core/src/agent_groups/attachments.rs:380`-`:385` → `agent-host/src/mailbox/service.rs:46`). Joined server:
     the file is read and uploaded to that server (TS `uploadRemoteImports` `:147`, `:502`; Rust `upload_imports`
     `attachments.rs:502`-`:512` → `read_files` `:600`). Any file the app can read can leave the computer. REV-BD is
     hardening the reads (regular files, size first, bounded read); that does not limit which file.
  2. `agent:preview-workspace-file` and `agent:open-workspace-file`: for an agent without a folder lock, an absolute
     path outside its folders is allowed (TS `localWorkspaceAccess`, `agent-service.ts:8143`: `allowOutside:
     !lockEnforced`; Rust `agent-host/src/workspace_files.rs:729`). Preview sends the bytes back to the renderer
     (`attachment-handlers.ts:303`; Rust `attachments.rs:436`-`:450`). With RP-018, Rust also skips the project lock,
     so more agents count as unlocked.
  3. Folder grants: `agent:folders:add`, `agent:channel-folders:add`, `projects:add-folder` take a renderer path
     (drop: `src/preload/index.ts:1651`). The checks refuse only the disk root and folders around or inside the app data
     and CodeBot folders (TS `agent-folders.ts:92`-`:105`, `:149`-`:174`; Rust `workspace-app/src/agent_folders.rs:202`,
     `channel_folders.rs:125`). `~/.ssh` is accepted, and then `explorer:read` (limited to these roots,
     `workspace/src/paths.rs:104`) and the agent can read it.
  4. `browser:drop-live-view-files`: renderer paths go into the open web page as dropped files (TS
     `browser-handlers.ts:543`, preload `:1720`; Rust `tauri-shell/src/browser.rs:340` → `browser/src/app/mod.rs:1520`),
     so a file can be sent to whatever site is open. The decoders check only strings and length
     (`rust-bridge/browser-drop.ts:16`-`:24`); Rust `browser/src/app/pane.rs:547`-`:571` puts the paths into the page's
     file input (`upload_marked`).
  5. `app:set-external-link-preference` with `{ kind: "app", path }`: the app later runs that path to open links
     (TS `external-link-opener.ts:137`-`:148`: `open -a <path>` on macOS, the command words of the path on Windows and
     Linux; Rust `tauri-shell/src/links.rs:66`, `:165`). The input check is only length and no newlines
     (`ipc-external-links.ts:27`). This runs a program, not only reads a file.
  6. (Tauri only, low, test and dev runs) the `spike_report` command (`tauri-shell/src/main.rs:217`, registered at
     `:488` in every build) writes `<SPIKE_REPORT_DIR>/<kind>.json` with `kind` from the page and no name check, so
     `../` or an absolute `kind` writes a file anywhere while `SPIKE_REPORT_DIR` is set. Ask (CORE3): `check_name` as
     `test_render.rs` does, or remove the spike command.
  Checked, fine: shared files stay in the shared folder (`workspace-paths.ts:96`-`:125`; a link written inside it may
  point out, `:110`); exports, downloads, Velm save and instance transfer write only to a path from a save dialog the
  main side opened; storage uses file ids. Explorer has no copy-in from outside: every path resolves inside the roots
  (`workspace/src/paths.rs:104`-`:165`), rename takes a name only. Avatars and channel images take bytes, not paths.
  There is no browser file-chooser channel. `projects:add-folder` has the same protected check (TS
  `project-service.ts:544`, `application-services.ts:2904`; Rust `workflows/src/project_service.rs:506`).
  Live page shares take a cloud path (`/...name.live`, no `.` or `..` parts, `live-page-shares-inputs.ts:23`-`:31`),
  not a local file; AUTH-B's `f4ebe2eee` replays these inputs against TS (`tests/fixtures/live-share-inputs.json`).
  05:20: REV-BD `94cf539e8` hardens the Rust upload read (`attachments.rs` `read_bounded`: regular files only, size
  checked before and after open, read stops at limit + 1; a follow-up with `O_NONBLOCK` is uncommitted). The local
  import already checks regular file and size (`agent-host/src/mailbox/files.rs:253`-`:259`, `:615`-`:624`), as TS.
  Neither confines the path (any readable regular file, symlinks followed), so the user decision above still stands.
  05:28: the `O_NONBLOCK` follow-up is committed (REV-BD `2dcd994e1`).
  05:20: item 6 fixed in CORE3's working tree (`main.rs:221`-`:222`, `test_render::check_name`: no `/`, so the file
  stays in `SPIKE_REPORT_DIR`); not committed yet (`main.rs` is modified, the 3dff7b5fe note says done).
  Not swept: I searched the contract types for path-like field names (`path`, `paths`, `filePath`, `folder`,
  `sourcePath`) and the Tauri commands; a path in a field with another name would be missed.
  Proposal (a design decision for the user; nobody changes behavior yet): (A) opaque tokens: the main side gives an id
  for each path from its own open dialog or a native drop, and these channels take ids, not paths. Tauri already keeps
  the last native drop of each window (`tauri-shell/src/drops.rs:19`-`:34`, `:42`), so drops can be checked against it.
  This covers 1, 3, 4 and 5 (`chooseExternalLinkApp` is already a dialog). (B) An allow-list of roots (agent
  folders, workspace, shared folder, last drop). Weaker: 3 lets the renderer grow the roots. For 2: keep TS behavior,
  or allow outside paths only when they are in the agent's file history (the option exists:
  `agent-service.ts:5443`). (A) changes the renderer API in both apps, so the Electron side should change too, or
  parity tests will differ.
  (A) narrows file reads and uploads but does not close the boundary alone: the renderer can still save or test an MCP
  server with a stdio command (`servers:mcp:save`, `servers:mcp:test`) and can instruct an agent with full access.

State at 03:05 (wrap-up): open RP-003 (WS part, shell part likely fixed by CORE3 stamp; windows:: tests not run), RP-005, RP-006, RP-009, RP-013 (138 rows), RP-014, RP-015, RP-016, RP-017. Watch W-2, W-6 (b), W-10, W-11, W-12, W-13 open.

- W-15 (for CORE3 and QA-E2E; 2026-12-10 03:48, TEST SAFETY, critical): an Electron e2e run with a Rust profile
  opens the user's real Keychain item. The harness starts Electron with `--use-mock-keychain`
  (`e2e/harness/electron-app.ts:196`, `environment.ts:111`), which covers only Electron's own `safeStorage`. With
  `CODEBOT_RUST_CORE=1` (every Rust profile of `e2e/harness/flags.ts:36`-`:274`) the app starts the sidecar with
  `systemKeyStore: true` hard-coded (`src/main/index.ts:1766`; also `rustRuntimeForApp` at
  `application-services.ts:2404`), so `codebot-core --system-key-store` runs `use_system_keys()`
  (`crates/core/src/main.rs:18`) and opens "OpenBot Code Safe Storage" (`channels/mod.rs:209` `APP_NAME`), the real
  app's item; a temp `HOME` does not isolate the login keychain. Result: a Keychain prompt for the user, and with
  "Always Allow" a test binary holds the real key. Parity side effect: in such a run Electron seals with the mock key
  and the sidecar with the real one, so values written by one side do not open on the other. Ask: (1) CORE3: pass
  `systemKeyStore: true` only when Electron's `safeStorage` is the real one (not with
  `app.commandLine.hasSwitch("use-mock-keychain")`, not in an e2e or test run), else start the sidecar with the test
  keys (`CODEBOT_SAFE_STORAGE_TEST_PASSWORD`, as the shell's test mode); (2) QA-E2E: until then, run no Electron
  profile with `CODEBOT_RUST_CORE` / `CODEBOT_RUST_RUNTIME` on this Mac. Repro by reading: `sidecarArguments
  ({systemKeyStore: true})` is `["--system-key-store"]` (`src/main/rust-bridge/app-wiring.test.ts:50`) and both
  call sites pass `true` without a condition.
  Update 04:00: QA-E2E stopped the risk on this Mac (`1512f86f4`, `e2e/run.ts`: a Rust-flag Electron profile is refused
  while `OBC` is set, unless `CODEBOT_E2E_RUST_PROFILES_OK=1`); the Tauri runs were already safe
  (`e2e/harness/tauri-session.ts:182`-`:188`: own `HOME`, `CODEBOT_SHELL_TEST=1`). The CORE3 fix (1) stays open.
- W-14 (for CORE3, every stream that runs the shell, and the manager; 2026-12-10 03:48, TEST SAFETY): a debug shell
  started without `CODEBOT_SHELL_TEST` opens the user's real key store. Outside the test mode `main` calls
  `use_system_keys()` (`tauri-shell/src/main.rs:357`-`:360`), the core gets `with_system_key_store(!test_mode)`
  (`main.rs:244`), and the start's migration keeps the system keys (`migration.rs:144`, `KeySource::Skip` only in test
  mode). The item is "OpenBot Code Safe Storage" (`os/src/secrets.rs:273`; D6 keeps the real app's name), and this
  Mac has the real app's data (`~/Library/Application Support/CodeBot`). `env.sh` sets `CODEBOT_USER_DATA` but not
  `CODEBOT_SHELL_TEST`, and port-rules allows a debug `cargo run` of the shell for QA. So a manual QA run reads the
  real key (a Keychain prompt for the user; "Always Allow" gives a debug binary the real key). The e2e harnesses are
  safe (`e2e/webkit/shell-host.ts:251`, `e2e/velm/tauri-app.ts:627` set it). Latent part: once the agent host is
  installed (RP-016), its agent root is `<HOME>/CodeBot` (`agent-host/src/host.rs:206`) and the provider CLIs read the
  logins under `HOME`; a manual run then writes into the real `~/CodeBot/Agents` and can spend real tokens unless
  `HOME` points into `$OBC/data/<stream>/` (the e2e harnesses set `HOME`: `e2e/harness/tauri-session.ts:182`). Ask:
  (1) CORE3: a debug build (`cfg(debug_assertions)`) uses test keys unless an explicit opt-in such as
  `CODEBOT_SHELL_SYSTEM_KEYS=1`; (2) manager: every manual shell run sets `CODEBOT_SHELL_TEST=1` and
  `HOME=$OBC/data/<stream>/home` (port-rules or env.sh).
  Recheck 04:51: (1) still open: `main.rs:258`, `:384` `with_system_key_store(!shell::test_mode())`, `:406`
  `use_system_keys()`, no debug-build guard; (2) `env.sh` and port-rules still set neither. HEADLESS's `smoke.sh`
  test-mode part is in its working tree (not committed). A by-hand shell run now also reaches npm (W-18).
  05:01: the latent part is answered by RT-WIRE3 `173c49d49`: a run that is not packaged and whose `HOME` is the
  account's own home keeps the agent folder in `<userData>/home` and starts no provider by itself
  (`core/src/channels/agent.rs:140`-`:147`, `:171`; `agent-host/src/startup.rs:24` reads the passwd home). Not on
  Windows (`is_account_home` is false there). The key store part (1) is still open.
  Update 03:56: the latent part is handled in RT-WIRE3's working tree (`core/src/channels/agent.rs` `agent_home`): a
  run that is not packaged and whose `HOME` is the account's own keeps the agent root in `<userData>/home` and starts
  no provider by itself. Gap: `startup::is_account_home` is always false on Windows (`agent-host/src/startup.rs:32`),
  so a Windows development run still writes `%USERPROFILE%\CodeBot`. The Keychain part (1) stays open.
- W-16 (for SHELL-FEAT, WF-B, RT-WIRE3; 2026-12-10 03:55, redaction on send and export paths not ported yet): check
  each when it lands. (a) Desktop notification previews: Electron shows `redactText(text)` only when previews are on,
  else a fixed text (`renderer-forwarders.ts:253` channel replies, `:435` agent replies, `:500` workflow notices). The
  Tauri producers are not there yet (`tauri-shell/src/features/notifications.rs` says so); WF-B already publishes
  `("notice", [WorkflowNotice])` (`workflows/engine.rs:467`), so the consumer must redact. (b) `workflows:export-file`
  (PORT): the export marks a file with secrets by `redactSecrets(text) !== text` (`workflow-file-export.ts:32`, `:76`);
  the port must use the process registry (`codebot_runtime::redaction::redact_secrets`). Checked, no gap:
  `background_processes.rs:604` redacts the command with the process registry (`service_parts.rs:20`), as
  `background-processes.ts:204`.
  (c) 04:20: phone pushes, not ported yet (no Rust sender found): the title and body go through `redactText`
  (`push-notifications.ts:268`-`:269`, the reply `:377`), the live activity too (`live-activity-push.ts:316`).
  Checked 04:20, no gap: the diagnostic log lines (`tauri-shell/src/features/logs.rs:85`, `redactText` then the
  `token=` rule, as `remote-diagnostics.ts:41`) and the Hermes installer output (`provider-admin/src/hermes.rs:332`,
  home to `~`, process registry, last 2000, as `hermes-installer.ts:237`).
  (d) 04:58: instance transfer export (AUTH; not ported: `core/src/channels/instance_transfer.rs` has no channel):
  Electron keeps only API key names, not values (`instance-transfer-preferences.ts:55`-`:70`), and redacts MCP server
  args and URLs and provider base URLs (`instance-transfer-service.ts:659`-`:693`). Check when ported.
  (e) 05:00: opening files (not ported: no `agent:open-attachment`, `agent:open-shared-file`, `agent:open-workspace-file`,
  `agent:download-attachments` handler in the crates). Electron opens a file with its app only when
  `isOpenableAttachmentName` allows it, else shows it in the folder (`attachment-handlers.ts:419`-`:422`); a file from
  a joined server is cached as `<sha256>-<safeFileName>` with mode 0600 (`:393`-`:433`). Check both when ported (a
  joined server picks the file name).
- W-13 (for AGENT-ATTN and CORE3, 03:01): `agent_groups/mcp_servers.rs` (19 `servers:mcp:*`, not wired yet) routes
  another server itself (`services.servers()`, the relay). But the shell lets a scoped call for another server reach
  the core only when `codebot_core::channels::routes_remote` is true, and that reads only `GROUPS[..].remote`. The
  `agent_groups` methods (`domain_endpoints::RENDERER_METHODS`) are in no `Group`. So when these rows go TAURI, every
  call for a joined server is refused by `require_local_server` before the remote code runs. Ask: wire them as a
  `Group` with `remote`, or make `routes_remote` read a list of `agent_groups`, and add a shell test with a remote
  `serverId`.
  Recheck 03:48: in REV-BD's working tree (uncommitted), the memory and table channels leave
  `domain_endpoints::RENDERER_METHODS` for the groups `agentMemories`, `channelMemories`, `sharedTables`, and
  `domain_endpoints` tests now assert `routes_remote` for every `agent_groups::METHODS` (the first option). The same
  holds for `explorer:*` (WS): it is in `RENDERER_METHODS`, so `routes_remote` is false for its 15 RP-013 rows until it
  is a `Group` with `remote`.
  Recheck 04:58: MCP part done: `channels/mcp_servers.rs:23`-`:67` (group `mcpServers`, all 19 in `remote`, in `GROUPS`
  at `mod.rs:166`, committed). Explorer part: `routes_remote` also reads `SCOPED_EXPLORER` in the working tree
  (`mod.rs:460`-`:463`), not in the committed tree (HEAD `mod.rs:458`-`:460`). Closes when that commits.
  05:16: committed (CORE3 `e50273e02`, HEAD `mod.rs:460`-`:463`). W-13 is closed.
- W-11 (for CORE3 and every agent that writes a core test, 02:28, TEST SAFETY): `Services::register_with` with a
  `user_data` folder registers every channel group, and the `vault` group starts the connectors at once
  (`channels/vault.rs` `tokio::spawn(started.start())` -> `VaultService::load` -> `cipher.can_persist()` ->
  `SecretStorage::key_for_write` / `is_encryption_available`). In an integration test (`crates/*/tests/*.rs`)
  `cfg!(test)` is false for the core, so `Context::new` does not choose the test keys, and the key source is
  `KeySource::System`: the macOS Keychain item "OpenBot Code Safe Storage" of the user's real app (`create: true`).
  So any core integration test that starts the core with a data folder reads the user's real key store. REVIEW-PORT's
  own RP-005 test was one; it now calls `codebot_core::channels::use_test_keys(None)` first (02:28). Ask (CORE3): make
  the safe choice the default. For example, the core uses the system key store only when the shell says so (a
  `ServicesConfig` field that only `tauri-shell` sets outside test mode); every other start uses test keys.
  Fixed (CORE3, 03:10; for REVIEW-PORT to check): two locks.
  1. `codebot_services::secret_cipher` has no system default any more: a process that chooses no source gets
     `KeySource::Test(None)` (no key), without `cfg!(test)`.
  2. A new process permission, `codebot_os::system_key_store`, is off by default. Every key store call of
     `codebot_os` checks it before the store opens (Keychain `SystemKeychain`, `KeyringStore`, the Electron and Claude
     items, Credential Manager, Secret Service, KWallet, kernel keyring). Without it the call fails with "This process
     may not use the system key store.".
  Only `codebot_core::channels::use_system_keys()` turns the permission on, and only the app's entry points call it:
  - the Tauri shell's `main` outside test mode;
  - the core sidecar and the OS host with `--system-key-store` (the Electron app's two `startRustBridge` calls pass
    `systemKeyStore: true`);
  - `codebot-migrate --keys system`.
  Tests: `crates/os/tests/system_key_store_guard.rs` (3 passed: every store refuses before it opens) and
  `crates/core/tests/test_keys_by_default.rs` (2 passed: a core with a data folder and no opt-in has the test keys and
  a closed key store; a source scan lists every place that opens it and fails on a new one). The opt-in keyring tests
  (`CODEBOT_OS_KEYRING_TESTS=1`, throwaway names) turn the permission on themselves. Grep of `crates/*/tests`, tools
  and recorders: no other path reaches `keyring`, `security-framework` or `SecretStorage` without the permission.
  REVIEW-PORT check 03:48 (code read; the two test files not run yet: `codebot-core` does not compile at 03:48):
  `secret_cipher::key_source` defaults to `KeySource::Test(None)` (`services/src/secret_cipher.rs:44`); every key store
  call in `crates/os` checks `system_key_store::check()` first (`secrets.rs:303`-`:467`, `safe_storage/keychain.rs:71`
  -`:84`, `linux.rs:45`, `windows.rs:166`); a grep of all crates for `keyring::`, `security_framework`,
  `find-generic-password`, `Command::new("security")`, `CredReadW`, `secret_service` finds only `crates/os` and
  `services/src/secret_cipher.rs`; the opt-ins are only the shell's `main`, `core/src/main.rs:19` (`--system-key-store`),
  `codebot-migrate`, and the `CODEBOT_OS_KEYRING_TESTS=1` tests. `with_system_key_store(` is called only at
  `tauri-shell/src/main.rs:244`. The Electron app passes `systemKeyStore: true` only from the app itself
  (`application-services.ts:2404`, `index.ts:1766`). Start-up work of a test core with a data folder (auth `start`
  with no account URL configured, leftover, feed, vault, servers with no joined servers) makes no outside call. Holds
  for tests; one gap for manual shell runs: W-14.
- W-12 (for WF-PORT, WS, CORE3, 02:43): `agentFolders` and `projects` are both registered now, but nothing sets the
  source of the shared `codebot_workspace_app::ports::ProjectContexts` (`channels/agent_folders.rs:51`). Electron sets
  it at the start of the projects (`setAgentProjectContextSource`). So for an agent in a project, Tauri sees no project:
  - `agent-folders:add`: a project folder is "added" as an own folder, where Electron says "covered".
  - The coverage uses the agent's workspace, not the project workspace, and the shared folder even when the
    lock is enforced.
  - `agent-folders:exclude` of a subfolder of a project folder is refused "outside".
  - The effective folders lack the project folders.
  This was already asked in integration-health (item at line ~159). It becomes a bug when the `agent-folders:*` rows
  flip. Fix: `set` it to `projects(context).0.project_contexts().agent_project_context(id)` in the `projects` register,
  and `clear` it at the stop.
  Recheck 03:48: in WF-PORT's working tree (uncommitted): `channels/projects.rs` `register` sets the shared
  `ProjectContexts` to `app.project_contexts().agent_project_context` and clears it at the projects' stop, as asked.
  Check again when committed (and a test that `agent-folders:add` of a project folder answers "covered").
- W-1 (for CORE3 `agent_groups` and RT-WIRE3, high when turns run in Tauri): the core's `agent:*-memor*` channels
  write `codebot_db::memory::AgentMemoryStore` directly. Electron goes through `AgentMemories`
  (`src/backend/agent/agent-memories.ts`): `clear` raises the agent's epoch, so a `remember` of a running turn that is
  still pending is dropped at the turn's end (`finishTurn` skips a mutation of an older epoch); every change runs
  `stateChanged`, which unloads the agent's threads (`unloadAgentThreads`) so the next turn reads the new essential
  memories. The Rust runtime has the same logic (`codebot_runtime::memory::agent_memories::AgentMemories`, `clear`
  epoch, `state_changed`), but the core channels do not call it. When the agent host keeps an `AgentMemories` for its
  turns, the memory channels must go through that instance, or a cleared memory comes back after a running turn ends.
  Update 02:05: `codebot_app_services::AgentService` now has `list_memories`, `create_memory`, `update_memory`,
  `delete_memory`, `clear_memories`, `set_memory_inclusion` (REV-BD); `agent_groups/memories.rs` still writes the
  store. When the agent service is installed, the channels must call it.
- W-3 (for PREFS and CORE3, 02:05, work in progress): the working tree moved the `agentAdmin`, `agentInstructions` and
  `replies` channels into `channels::GROUPS` and out of `domain_endpoints::RENDERER_METHODS`, and removed
  `app:approval-automation` from `RENDERER_EVENTS`. The shell still allows only `domain_endpoints::renderer_may_call`
  (`crates/tauri-shell/src/core.rs:82`, `Core::has_method`) and `renderer_may_receive` (`core.rs:36`), which read only
  the old lists. If it lands like this, every PREFS channel answers "not implemented" and the approval event never
  reaches a window. `channels::tests::the_app_answers_every_request_of_the_lists` fails then. Check at the next pass. Resolved 02:08: `renderer_may_call` and `renderer_may_receive` now also read `channels::GROUPS`.
- W-4 (for PREFS and the owner of `app:get-approval-automation`): `prefs::agents::wait` runs `Handle::block_on`; it is
  safe on the blocking thread of `Prefs::call`, but a call of `Prefs::approval_automation()` (or any helper that lists
  agents) from an async handler panics ("Cannot start a runtime from within a runtime"). Call it in `spawn_blocking`. Resolved
  02:20: `wait` uses `block_in_place` on a multi-thread runtime (the core's); a current-thread runtime still needs a
  blocking thread, as its comment says.
- W-5 (for PREFS, RT-WIRE3 and the coverage tool, 02:10): the PREFS channels now read the agents from
  `AppServices::agents()`; nothing installs the agent host yet (`codebot_agent_host` is not a dependency of the core or
  the shell), so `NotReadyAgents` gives no agents and every `agent:admin:*` read, `agent:instructions:*` and
  `agent:admin:update-*` answer "Agent not found." / the "gone" text. At the checkpoint (`RosterAgents`) the reads came
  from `codebot.db`. The rows are TAURI in `tauri-ipc.md`; they work only when the host is installed. Not a code bug
  of PREFS; check the rows again when `install_agents` runs in the app.
- W-6 (for AUTH, 02:20, `auth` group now registered in `channels/auth.rs`; rows still PORT): two parts of the
  Electron account start are not wired yet. (a) The profile refresh: `application-services.ts:1332-1370` runs
  `centralAuth.refreshProfile()` every `REMOTE_ACCOUNT_CHECK_INTERVAL_MS` (15 min) while the main window has focus
  (start on `focus`, stop on `blur`, `stopProfileRefresh()` at teardown `TEARDOWN_ORDER.updater`), one run at a time
  with one queued. `CentralAuth::refresh_profile` exists; nothing calls it, so a name, avatar or chat color changed on
  another device never shows until restart. (b) `signInPageOpener` deletes `CODEBOT_E2E_SIGN_IN_PAGE_FILE` from the
  environment after it reads it (child processes do not get it); `AccountConfig::from_env` keeps it. (c) Electron
  sends `auth:owner-transfers-changed` (no payload) to the main window only (`renderer-forwarders.ts:721`); Rust sends
  every account event through `Context::emit` to all app windows (`channels/auth.rs` `set_emitter`); use
  `emit_to_main_window` for it. `auth:event` goes to the chat windows and the main window, as Rust does. Check when the
  `auth:*` rows go TAURI.
  Update 02:44: (a) and (c) are done. `channels/auth.rs` starts `profile_refresh` on the shell's `mainWindowFocus`
  (`tauri-shell/src/windows.rs:135`) and stops it at the teardown; other account events go to `emit_to_main_window`.
  (b) stays open: `AccountConfig::from_env` reads `CODEBOT_E2E_SIGN_IN_PAGE_FILE` but does not remove it (test builds
  only, low).
  05:44: (b) half done. SRV3 `b5f7e869f` adds `codebot_account::take_sign_in_page_file` (removes the variable, keeps
  the value for `AccountConfig::from_env`; test `account/tests/sign_in_page_file.rs`, alone in its binary), re-exported
  by `core/src/channels/auth.rs:61`. Nothing in `tauri-shell/src` calls it yet (grep), so the app still passes the
  variable to its children. Ask CORE3: call it first thing in `main()`.
  06:31: called at `tauri-shell/src/main.rs:427`-`:429` in CORE3's working tree, not committed. QA-E2E-B `5e24c9942`
  now relies on it (the sign-in scenario reads the page from `CODEBOT_E2E_SIGN_IN_PAGE_FILE` and opens it with fetch,
  not a browser), so a shell built from HEAD alone would open the real browser at the loopback mock. Ask CORE3: commit.
- W-7 (for CORE3 `features/logs.rs` and every owner of a `registerSecretValue` call site, 02:20): Electron registers
  the secrets that a page sends (21 call sites in `src/main/ipc/`: `crm-inputs.ts` Stripe key, `vault-handlers.ts`,
  `password-managers-handlers.ts`, `bitwarden-`, `onepassword-connector-handlers.ts`, `provider-handlers.ts` API keys)
  in the process-wide list of `@codebot/logging`, and every `redactText` of the main process (main.log, agent traces,
  step labels, provider status) then hides them. Rust has no process-wide list: `codebot_runtime::redaction::redact_text`
  makes an empty `Redactor` at each call, and `logs.rs:86` uses it for main.log. So a secret that a group gets from a
  page and that then shows in a log line or an error text goes to `main.log` as is. No live channel logs one yet
  (`crm:source-connect` is registered but logs nothing). Ask: one process-wide registry (for example
  `codebot_runtime::redaction::register_secret_values` on a global `Redactor`, read by `redact_text`) before the vault,
  password manager and provider key groups go TAURI.
- W-8 (for SRV2 `channels/host.rs:56` and SRV1 `servers`, 02:20): Electron's `forwardHostStatus`
  (`renderer-forwarders.ts:632`) sends two events to every app window for each new host status: `host:event` with the
  status, then `servers:event` with `withLocalHostSummary(remoteServers.list(), status)` (the local server's name,
  logo, appearance, API URL, remote desktop, state and role). The Rust `on_status` sends only `host:event`. So after a
  rename (`host:update-identity`), a new logo, a start or a host error, the server list of the sidebar keeps the old
  local server until the next `servers:event`. `codebot_host_admin::identity::with_local_host_summary` exists. Check
  when the `servers` group is registered. The `host:*` parsers and the service calls (`start(false)`, `stop(true)`,
  `configure(.., false)`, `requestedBy: None`) match `team-handlers.ts` and `server-inputs.ts` (read 02:20).
- W-9 (for VOICE-B `crates/voice/src/live.rs` and CORE3 shell, 02:20, `voice` group registered, rows not TAURI):
  the live voice sessions belong to a window. Electron keeps them per `event.sender` (`voice-handlers.ts:98-115`) and
  stops them on `destroyed`, `render-process-gone` and a main-frame `did-start-navigation`. Rust reads the window from
  the call's params (`live.rs:39` `SENDER_FIELD = "sender"`, `sender_of(input)` at `:91`, "set by the shell"), but
  the shell does not set it: `dispatch` passes the page's params unchanged, and no shell code calls
  `voice:live.release` or `voice:live.destroyed`. Results in the Tauri app: (1) every session has the owner `""` (or
  the label that the page writes, against the rule of RP-001: a handler never reads a main-process field from the
  page); (2) a window that closes, reloads or loses its web view keeps its live sessions on the agent service (local)
  or on the joined server (remote) until they end by themselves. Ask: the shell writes `sender` (the web view label)
  over the page's value for `voice:start-live` and `voice:stop-live`, and calls `voice:live.destroyed {owner}` on a
  window's close and `voice:live.release {owner}` on its reload and renderer loss. Not in `voice.md`'s CORE3 asks.
  File it as a bug with a test when the rows go TAURI without it.
- W-10 (for PREFS `prefs/browser_profiles.rs` and REV-BD, 02:25): the 12 `agentAdmin` browser profile and proxy
  channels are registered (`channels/agent_admin.rs`) with `NoSessions` (the Tauri browser keeps every tab in one Chrome
  profile; `p4-browser.md` lists per-agent profiles and proxies as not in the Tauri app yet). In Electron a profile
  gives its tabs their own cookies and its proxy. In Tauri a person can make a profile with a proxy, give it to an
  agent, and the agent's tabs then use the shared cookies and no proxy, and nothing says so. Ask: until the browser
  has tab sessions, refuse the proxy and profile assignment, or show that they have no effect, before the rows go
  TAURI.
  Also (02:45): `agent:admin:clear-browser-data` answers success with `NoSessions`. `close_and_clear` closes no tab
  (`tab_ids_in_session` is empty), and `clear_tab_session` returns `Ok(())` with nothing cleared. Electron clears the
  partition's storage and cache, and drops its proxy. When a Tauri browser keeps per-profile cookies, this must clear
  them, or the channel must refuse; a silent success is a privacy bug.
- W-2 (for CORE3, RT-WIRE3, every port that sends `data.name`): `contract::rejection` reads only `data.reference`.
  Electron sends `error.toString()`, so an error without a reference shows its name (`AgentLifecycleFailed: ...`,
  `TypeError: ...`); the shim shows `Error: ...` for every such error. Today `agent_groups` sends a name only with a
  reference (same text as Electron). Check each new port that sends a name without a reference.

### WS fix of RP-001, RP-002, RP-003 (2026-12-10 01:50)

- `crates/workspace/src/handlers.rs`: a workspace with its own folder source (`WorkspaceConfig::folders`, every core of
  the Tauri shell) never reads `folders` or `searchPath` from params: the roots are its own folders of the agent, `git`
  runs with the core's own `PATH`. Without a folder source (the Electron sidecar) the trusted TypeScript main process
  still sends both. `subscriber` (identifier, at most 128) names the window of `explorer:watch` / `explorer:unwatch`
  (default `main`); each `explorer:changed` carries `subscriber`; new main-only `workspace:explorer.release
  {subscriber}` ends every watch of a window (Electron `unwatchAll(sender.id)`). The TS adapter drops `subscriber`
  before a change reaches a page.
- Tests: `crates/workspace/tests/renderer_params.rs` (5: page folders ignored with the exact refusal, the main
  process's folders kept, a page's `git` never runs while the main process's PATH is used, per-window watches and the
  release, bad `subscriber` refused), `qa_review_explorer_watch.rs` (un-ignored), `qa_review_renderer_params.rs` (both
  pass with `--ignored`), `src/main/rust-bridge/workspace.test.ts`.
- Open for CORE3 (shell): keep only `serverId` and `payload` of a scoped renderer call and set `subscriber` to the web
  view label for `explorer:watch` / `explorer:unwatch`; send `explorer:changed` only to the window named by
  `subscriber` (and drop the field); call `workspace:explorer.release {subscriber: label}` when a window closes or
  loads another page.

## Read, no bug found (with what was compared)

- 2026-12-10 06:33 client `a9e1e04a3` OpenCode gate (Electron path): the stdio MCP relays reuse TS
  `startStdioMcpRelay` as `acp-client.ts` does (`src/main/rust-bridge/stdio-relays.ts`); the OpenCode key goes to the
  provider host only inside `open` (`providers.ts`, `opencode.apiKey`); no new log line carries it (grep of the diff).
- 2026-12-10 06:32 TEAM-RTC `b744c1481` hidden WebRTC page (not wired): its own window `team-webrtc`
  (`tauri-shell/src/team_webrtc.rs:27`), which no capability file names, so no plugin command; the `guard`
  (`:208`-`:220`) lets that page call only its two commands and no other web view call them; each command checks the
  label again (`check_label`). Unlike W-21 it is a separate window, not a child of `main`.
- 2026-12-10 06:32 client `0cef1f620` OpenCode on the ACP facade: the tests read the Go usage through a stub
  (`GoUsageStub`, no request to `opencode.ai`) and a temp `XDG_DATA_HOME` with a recorded `opencode.db`, not the
  user's OpenCode files. Neither TS `opencode-usage.ts` nor Rust registers the OpenCode key (grep both).
- 2026-12-10 06:27 SRV2 `6344d5e8d` Team API workflow routes: `agents_visible` = TS `workflowAgentsVisible`
  (`host/src/api_routes/workflows.rs:344`-`:346` = `team-api/workflow-visibility.ts:35`-`:41`: hidden agents never,
  others only if listed unless admin); the graph check adds the peer-hidden providers; a run of a graph needs `chat`
  on each agent (`:507`-`:511`); folder writes need admin (`:405`, `:411`). Replayed from the TS recorder
  (`team-api-workflows.json`). QA-E2E-B `db3f5e505` vault scenario: the e2e shell runs with `CODEBOT_SHELL_TEST=1`
  (`e2e/webkit/shell-host.ts:258`), so the vault uses test keys; the saved key is a fake `sk-qa-e2e-b-...`.
- 2026-12-10 06:20 CLIENT-B `bf7ec4b54` local model servers and provider detection: the tests reach only their own
  127.0.0.1:0 mock; `OnlyMock` refuses every other origin, so the default probes (`127.0.0.1:11434`, `:1234`, `:8000`,
  `scan.rs:126`-`:128`) never touch a real Ollama or LM Studio on this computer (`scan.rs:630`-`:637`,
  `local_model_servers/tests.rs:147`-`:152`); binaries come from a lookup table, not PATH. Neither TS nor Rust
  registers secrets in these services (grep both).
- 2026-12-10 06:15 SRV1 `020314b98` remote pictures: every folder and file name is a SHA-256 prefix of the account,
  server, key and version (`servers/src/pictures.rs:50`-`:77`, `:97`), so no name from a server reaches a path; writes
  go to a temp file then rename (`:145`-`:146`); only png, jpeg, webp (`:16`). QA-E2E `18d93d7d9` (W-18): the
  unsandboxed browser run is skipped when the sandboxed run's shell log names an outside URL (`e2e/loop.sh`); WebKit's
  network process stays outside the sandbox (QA-E2E notes it). WS `d31c38500` local servers tests: temp folders, a
  recording spawn port, `api.example.test`; no real child or network.
- 2026-12-10 06:03 SRV3 `e00de0c13` Team API vault routes (`host/src/api_routes/vault.rs:125`-`:167` =
  `team-api/route-vault.ts:91`-`:130`): POST only, capability check before `require_admin`, admin before the body is
  read, the v1 API-key delete refusal, reset only when `unreadable` (409), `codes` only on v3/v4, `reveal` gives
  `{{ value }}`. Recorded against TS (`tests/fixtures/team-api-vault.json`). CORE3-B `8f3903d56`: the new trait
  defaults fail with "not ready" (visible), not silent no-ops.
- 2026-12-10 05:48 TEAM-PROTO `d11576c61` host key handovers (`team/src/client/host_key_handover.rs:97`-`:119`) =
  `packages/team-client/src/host-key-handover.ts:17`-`:36` step by step (same host only, chain from the trusted
  fingerprint, both keys must sign, any bad signature stops with false). Its lax base64url tail bits match Node and
  do not weaken an ed25519 check. HEADLESS `2e70417cd`: the real smoke child is sandboxed (W-18).
- 2026-12-10 05:41 AGENT-PROV `d26005e43` `tests/provider_switch.rs` (now committed): Codex and Claude are scripted
  clients, Kimi is the fake ACP agent by an explicit path; no real CLI, no real login, no network. PREFS `bb7247896`
  `agent:notification-levels:*` remote = `agent-handlers.ts:633` (`remoteServers.notificationLevels`), decoders shared
  with the host.
- 2026-12-10 05:39 CORE3 `2d328bea2` changed an approval test to expect `{}` overrides with no agents: TS-correct
  (`approval-automation-store.ts` `current()` keeps only known agents). Checked the risky side: `auto_approves` needs
  the agent in the known list (`prefs/approval.rs:179`-`:181`), and with the host installed but not started
  `list_agents` fails (`agent-host/src/service.rs:274`, `lifecycle.rs:215` `host.store()?`), so an empty list cannot
  turn on auto-approval or drop a denial in the v1 migration. Without a host the default service answers `[]`
  (`app-services/src/agents.rs:48`-`:50`); a v1 file read then would be migrated to `defaultAutoApprove: true` with
  no denials (`approval.rs:112`-`:133`, same code as TS, which always has the agent list). Correction 05:40: not
  "only denies". Not reachable in the app as far as I can see: the core installs the host while it registers the
  groups (`channels/agent.rs:122`) and the approval file is read lazily on the first call (`approval.rs:162`-`:170`).
- 2026-12-10 05:38 SRV2 `4a3eab384` account routes through `HostApp` (`host/tests/app_account.rs`: a mock
  `CentralAuth`, loopback only). SHELL-FEAT `83916283d` clippy fixes leave RP-023 (`update.rs` key) and W-19
  (`protocols.rs` debug origin) as they were. Keychain guards still hold: `core/tests/test_keys_by_default.rs` lists
  the only places that open the system key store, `os/tests/system_key_store_guard.rs` checks the refusal.
- 2026-12-10 05:33 WS-B `f63042446` Computer Use diagnostics log (`channels/computer_use.rs:248`-`:282`): process
  registry `redact_text`, then the token rule, the same as `remote-diagnostics.ts:40`-`:42`
  (`/token[=: ]+[A-Za-z0-9._-]{8,}/giu`); hand-checked the backtracking cases (fewer separators never match). Only
  difference: `/iu` also folds the Kelvin sign to `k`; not filed.
- 2026-12-10 05:32 test safety of new reader crates: client `957eb1d2e` Claude transcript scan (test passes an explicit
  `config_directory` in a temp folder; the recorder uses `mkdtemp`), client `468850ff5` OpenCode usage (scripted HTTP
  per key, `/nohome` home, temp `XDG_DATA_HOME`; the recorder replaces `fetch`). No real `~/.claude`, no real
  `auth.json`, no network. AGENT-PROV `0f285a38d` test: a fake Kimi CLI by an explicit path, no usage read (RP-024 is
  about the app, not the test).
- 2026-12-10 05:21 PREFS `580b69465` `browser_profile_proxy` (`prefs/browser_profiles.rs`): same shape as TS
  `browserProxyConnection` (`browser-profile-service.ts:90`-`:105`), the password goes only to the browser. Neither app
  registers the opened proxy password for redaction (TS registers only the MCP/GitHub proxy secrets); equal, not filed.
  p4-db `cc5ef82de` folder mode: new folders 0700, existing kept, as TS `mkdir(..., { mode: 0o700 })`.
- 2026-12-10 05:06 CORE3 `7a6a241ed` local server child in the shell binary (`main.rs` `run_local_server_child`):
  one child per data folder (folder lock, exit 0 when held, as Electron), keys follow `!shell::test_mode()` like the
  app (so W-14 applies to it too). SHELL-FEAT `2d8af5d50` updater tests use a local mock feed on 127.0.0.1 with a
  test key (`update/tests.rs:871`-`:876`).
- 2026-12-10 05:02 RT-WIRE3 `173c49d49` test safety: `tests/send_turn.rs` runs a turn on an in-process fake Codex
  in a temp folder (no real CLI, no server); a dev run with the account's own `HOME` starts no provider
  (`channels/agent.rs:140`-`:147`). New delivery prompt redacts with the process registry (`delivery_ports.rs:153`).
- 2026-12-10 05:02 auth `c9ee8e8a6`: `redeem_team_auth_ticket` sends no session of the host's own user, an empty
  ticket and a 401 are `null`; tested on a fake HTTP service (`account/tests/central_auth.rs`).
- 2026-12-10 05:00 island-dock `389d2c528`: the dock calls check the sender window first, then the input
  (`overlays/mod.rs` `dock_call`, as `authorizedHandler`).
- 2026-12-10 04:59 SRV2 `1a621a2f8` Team API account routes (`host/src/api_server.rs:607`-`:628`): the ticket is
  redeemed by the control plane for this server's id, a host without identity or redeemer answers 401
  `error.team.signInRequired`, the rate check uses the account email, and joining needs an `inviteToken`. Tests and
  recorder use a local fake redeemer (`tests/api_server.rs:346`-`:401`, `tools/record-team-api.ts:119`-`:153`).
- 2026-12-10 04:59 AGENT-TASKS `997755756` test safety: the replay test runs in a `tempfile` folder with its own
  `userData` and `home` (`agent-host/tests/agent_tasks.rs:111`-`:112`, `:445`); the recorder uses `mkdtemp`
  (`tools/record-agent-tasks.ts:770`).
- 2026-12-10 04:57 PREFS `ba4bbf744` remote branches (`core/src/prefs/remote.rs`, 48 scoped channels): spot check of the
  capability refusals (`error.agent.settingsLocalOnly`, `skillsLocalOnly`, `addLocalOnly`, `joinedServerUpdate`,
  `ultrafast` local only) against `agent-admin-handlers.ts:156`-`:180`, `:472`; the rest is covered by the recorded TS
  replay (`prefs-parity.test.ts`, `tests/fixtures/prefs.json`). RP-013 (a): the PREFS part is now committed.
- 2026-12-10 04:57 QA-E2E-B `af80c2c30`: the HEADLESS child run uses `SMOKE_REAL=1` under the loopback-only sandbox;
  new `qab-*` scenarios are opt-in and use the per-run data folder.
- 2026-12-10 04:49 SRV2 `f856a4941` Team API direct messages (`host/src/api_server.rs`): every route uses the
  signed-in member as one side of the conversation and checks the other with `require_direct_recipient`; the event
  carries `memberIds` of the two members only (`:200`-`:209`). Wire shapes are checked by the TS replay
  (`tests/fixtures/team-api.json`).
- 2026-12-10 04:49 AGENT-TOOLS `65902e42e` `HostService` defaults before the team store is ready
  (`app-services/src/host.rs`): `agent_visible_to_members` false, `channel_person_is_remote` true for every person but
  `local`, `person_can_administer` only for a local person. All fail closed (a remote person gets no admin right).
- 2026-12-10 04:47 REV-BD `283ec07c6`: MCP remote helpers (`agent_groups/mcp_servers.rs:450`-`:488`: capability order
  and texts `error.mcp.unsupported`, `error.mcp.signInAppUnsupported`, as `mcp-server-handlers.ts:130`-`:177`);
  remote routines `error.team.routinesOnceUnsupported` (`remote_routines.rs:483`-`:491`, as team-client
  `team-admin-requests.ts:672`) and `routineRunCommandUnsupported`; shared tables `sharedDataLocalOnly`
  (`remote.rs:366`-`:369`, `shared-table-handlers.ts:55`); preview page assets (`preview_pages.rs:185`-`:205`: real
  path inside the page folder, dot segments, `\` and `:` refused, as `file-preview-pages.ts:50`-`:53`, `:112`-`:139`).
- 2026-12-10 04:47 MSG3 `63e269b78` GitHub relay (`messaging-app/src/github.rs`): the route ticket is issued with the
  GitHub connector token to the account service, as `github-relay.ts:67`-`:72`; delivery failures log no token.
- 2026-12-10 04:41 CONN password managers remote (staged, `connectors/src/password_managers/remote.rs`): the
  `password-managers-v1` check before each POST (`error.team.connectorsUnsupported`), `hostOpenSignIn` opens only a
  page that passes `allowed_sign_in_page` with Proton's hosts (`mod.rs:199`-`:204`), so a joined server cannot make
  the app open another address, as `password-managers-service.ts:77`-`:81` (only Proton has `signInHosts`).
- 2026-12-10 04:37 CONN vault IPC (staged, `connectors/src/vault/ipc.rs`): `import-csv` takes no path from the
  renderer (dialog only), refuses a folder (`csvInvalid`) and a file over the limit (`csvTooLarge`) before reading;
  the remote import checks `vault-import` first, the UTF-16 length, registers the passwords (short ok) and two-step
  secrets, then POSTs, as `vault-handlers.ts:100`-`:125`; `copy` writes the revealed value to the clipboard as
  Electron does (no clear timer there either).
- 2026-12-10 04:36 `3b8aeb82b` (SRV2 Team API server): binds `Ipv4Addr::LOCALHOST` only (preferred port, else
  any; `team/src/server.rs:116`-`:120`), as `listen-loopback.ts:19`; routes it does not serve answer 404 and their
  capabilities are not advertised; webhook secrets go to the process registry (`97e6e5733`). `ebfb2f1e2` (VOICE-B
  live voice): the tool replies, the agent name and the relayed answer go through `host.redact_mcp`, as
  `live-voice.ts:217`, `:518`, `:522` with `#mcp.redact` (`agent-service.ts:899`). The local server child of the shell
  (working tree, `tauri-shell/src/main.rs`) uses `with_system_key_store(!shell::test_mode())`.
- 2026-12-10 04:32 `46fd5f770` (CLIENT): `acpRegistry` (2 of the 6 TS rows: `installed`, `status`),
  `providerDetection` 2, `slashCommands` 3 are all in `GROUP.remote`, and each has a TS remote branch
  (`acp-registry-handlers.ts:37`-`:43`, `provider-detection-handlers.ts`, `slash-command-handlers.ts`); the 27
  `providers` rows have none in TS (`provider-handlers.ts`, 0 `remote:`), and Rust lists none. The OpenCode server
  password stays in the provider credential store (`codebot:opencode-server-password`, process registry since
  `09000a918`); its tests use a scripted `ServerHttp`, no network.
- 2026-12-10 04:25 provider sign-in links (working tree, `core/src/channels/providers.rs:96`-`:130`): `connect`
  and `connectProviderAccount` open only an `https:` link (`error.provider.httpsSignInLinkOnly`, `Invalid URL`
  before), `signInPages.opened` only for `connect`, after `ensureKeyProviderCli` and `forget`, as
  `provider-handlers.ts:62`-`:77`, `:145`-`:151`.
- 2026-12-10 04:24 WS explorer remote branch (working tree, uncommitted: `workspace-app/src/explorer_remote.rs`,
  `workspace/src/handlers.rs` `SCOPED_EXPLORER`): the 15 scoped channels as `explorer-handlers.ts:124`-`:177`;
  `reveal` refuses with `clientUnsupported` (`unsupportedRemote`), `watch`/`unwatch` answer nothing, the rest need
  `explorer-v1` and POST with the route's decoder; a recorded parity test comes with it
  (`tests/explorer_remote.rs`). When it commits, the 15 WS rows of RP-013 (b) can leave the list.
- 2026-12-10 04:22 `45982df97` host direct messages (`host/src/chat.rs`): `send_message` trims, checks empty, the
  20 000 UTF-16 limit and self in the TS order with the same texts, same thread id, command id
  `direct-message:<sender>:<id>` and `sequence: 0` (`team-chat-store.ts:168`-`:198`). Test safety of the new
  recorders and tests: `record-engine-ports.ts` (`500e996c9`), `record-gateway.ts` (`f361c6509`; the probes use
  the stdio mock, the `mcp.example.com` server is saved but never called), `record-store.ts` (`ab0f81bd2`) and
  `agent-host/tests/lifecycle.rs` work in `mkdtemp`/`tempdir` folders; `165c8cdc1` moves the service test host
  off the shared temp folder. CI (`6d0eb376f`) runs the keyring tests only on its own Linux runner.
- 2026-12-10 04:21 `ef3d7313b` (AUTH-B live page previews): the drawn page's policy `PREVIEW_POLICY`
  (`cloud-sync/src/live/previews.rs:40`) is the same 14 rules as `LIVE_PAGE_PREVIEW_POLICY`
  (`live-page-preview-page.ts:3`, `connect-src 'none'`, `webrtc 'block'`), sent with the same answer headers
  (`drawing.rs:116`); `localStorage` is memory only. No shell draws previews yet (`NoViews::draw_preview` fails), so
  the preview is text or none until the native side lands.
- 2026-12-10 04:19 `ad118523b` (VOICE tests, test safety): the recorders and `rpc_wire.rs` send every voice host
  (`huggingface.co`, `api.groq.com`, `api.x.ai`, `api.elevenlabs.io`, the only hosts in `crates/voice/src`) to a
  `127.0.0.1` mock; keys are test values with `FakeCipher`; no model is downloaded for real.
- 2026-12-10 04:17 CONN remote lists (staged, uncommitted): `vault` 8, `passwordManagers` 5, `bitwardenConnector` 3
  in `GROUP.remote`; the rows left out are the unscoped `request` channels (local by contract,
  `ipc-endpoints.ts:1498`-`:1533`). `vault/remote.rs` `save` registers the login password (short ok), the two-step
  secret, the card number and the API key (short ok) before the POST, and `reveal` registers the answer except a
  security code, as `vault-handlers.ts:158`-`:164` and `:82`-`:86`. REV-BD `agentRoutines` `remote: GROUP_REQUESTS`
  (working tree): all 8 have a TS remote branch (`routine-handlers.ts:87`-`:207`).
- 2026-12-10 04:15 `workflows` remote branch (WF-PORT working tree, `workflow-app/src/workflows/remote.rs`, uncommitted):
  `REMOTE` lists all 31 requests of the group (the 24 of RP-013 (b) and the 7 run rows of (c)); `workflows-v1` before
  every route, the extra capabilities of setPaused, step-settings, keep-picture and GitHub with `serverTooOld`
  (`workflow-handlers.ts:170`-`:177`, `:232`, `:317`, `:350`), create's `paused` only with the pause capability
  (`:222`), media-price v2, v1, else `{ credits: null }` (`:369`). One gap: RP-019 (folders text). Recount RP-013
  when it commits.
- 2026-12-10 04:14 `448f75a8c` (CORE3, not compiled yet per its message): `storage:get-disk` = `storage-handlers.ts:128`
  (local `diskSpace(roots.data)`; remote user-files route, else disk route, else `null`; POST `{}`; `decodeStorageDisk`
  texts); `storage:open-location` = `:220` (`parseOpenStorageLocationInput` texts "Invalid location request.",
  "Invalid agent.", 128 UTF-16 units, `workspacePath`, `openPath` error text as the error); `app:get-approval-automation`
  and `app:get-sent-message-stats` are plain reads (`app-handlers.ts:183`, `:242`). `8c07314bf` (shell effects):
  test mode opens nothing and logs the effect without the path; Downloads is the test folder in test mode.
- 2026-12-10 04:06 `providerAdmin` remote branch (prov-admin, `provider-admin/src/remote.rs:558`, rows flipped in
  `84ed93f5a`): all 45 TS handlers have a `remote` branch (direct, or through the wrappers `hostSignIn`,
  `accountsQuery`, `accountsRequest`, `usageResetRequest`, `relaySignIn`, `runtime(...)`, each read: capability check
  with `error.team.providersUnsupported`, POST) and all 45 are in `GROUP.remote`. Compared: `account-usage` posts
  `{}` (`accountsQuery`); `runtime_routes` order v8, v5, v4, runtimes v2, admin (`runtimeRoutes`); relay status
  ended / running / done answers (`relaySignInStatus`); `submit-code-login` capability chain v8, v4, sign-in v3 then
  `error.provider.localOnly`; `host-default-provider` local refusal and `{ provider, model }` body (`parseSetup` keeps
  `preferredModel` present); `provider-use` refusal `error.team.providerUseUnsupported`; the crate's own remote tests
  cover route choice and refusals before a request.
- 2026-12-10 04:03 `e29da5709` (AGENT-ATTN, MCP gateway without sign-ins): `redact`/`redact_for_agent`
  (`mcp/src/gateway.rs:566`, `:571`) = `mcp-gateway.ts:651`/`:655` (server secret values, then the process
  registry's `redactText`/`redactSecrets`); `register_mcp_secret_values` is called where TS calls it
  (`store.rs:350` = `mcp-server-store.ts:354`). Recorder and replay use `127.0.0.1` mocks only
  (`mcp.example.com` is a mock argument, never reached). Read only: the crate is behind feature `mcp-wip` and not
  compiled yet (AGENT-ATTN, integration-health).
- 2026-12-10 04:03 Team API auth (`crates/team/src/auth.rs`, committed `6c72e444e`): `bearer_token` = the TS regex
  (`request-helpers.ts:227`), `agent_access_level` = `agent-access-store.ts:38` (owners and admins manage, creator
  manages, best of everyone and roles), `require_agent_level` = `request-helpers.ts:278` (404 for an unseen agent,
  403 texts by required level), the sign-in limiter = `team-api-server.ts:1753` (5 in 15 min, capacity refusal only
  for a new key); the 9 `error.team.*` texts equal `packages/i18n/src/messages/en/error/team.ts`. The Team API
  server itself (`crates/team/src/server.rs`) is not committed yet.
- 04:03 provider use file (`provider-admin/src/admin.rs:75` `read_provider_use`, read by RT-WIRE3's agent host):
  same decode as `provider-use-settings-store.ts:13` (version 1, `off` without `acp`, any bad item drops the file,
  `installed` filtered to the 13 `MANAGED_RUNTIME_PROVIDERS`, a non-list `installed` drops the file).
- 2026-12-10 04:00 migration safety (`crates/migrate`, committed): every write is inside `<data>/migration/`
  (journal, report, renderer exports `renderer.rs:111`/`:197`/`:294` with fixed names `NN.bin`, snapshot
  `electron-snapshot`); the only renames are a damaged journal (`engine.rs:229`, kept as `.damaged-<ms>`) and the
  user's restore (`engine.rs:1121`, moves the current files aside, never deletes). Keys: tests use `KeySource::Given`
  or `Unavailable` (`tests/common/mod.rs:155`, `failures.rs:328`); the shell's test mode uses `Skip`
  (`tauri-shell/src/migration.rs:147`); `KeySource::System` reaches the Keychain only through
  `safe_storage/keychain.rs:71`-`:84`, which checks the W-11 permission. Gap noted under W-14 only (a manual
  shell run outside test mode reads the real item, read only).
- 04:00 `0d9939403` (AUTH, avatar bytes): only `{"$bytes"}` is bytes now, as Electron's `instanceof Uint8Array`
  (a list or an index-key object is refused with `TEAM_LOGO_INVALID`); the relay route calls default to
  `error.auth.hostCredentialUnavailable`. Test transport is a fake with `example.com` (no network).
- 04:00 `f41601c4b` (HEADLESS, `crates/local-server/tools/smoke.sh`): runs in `<root>/run-<pid>` with a fake-services
  probe; the probe reads no `HOME` and no key store. Watch: the script passes the real `HOME` and `env -i` drops
  `CODEBOT_SHELL_TEST`; when it runs the Tauri shell binary (its comment plans that), set `HOME=$RUN/home` and
  `CODEBOT_SHELL_TEST=1` first (W-14). 04:39: done in HEADLESS's working tree (`smoke.sh` uncommitted; I first wrote `f09f37167`, wrong): with `SMOKE_REAL=1` (the shell binary) it sets
  `HOME=$RUN/home`, `CODEBOT_SHELL_TEST=1` and a test key password; the probe run keeps the real `HOME` but reads none.
- 2026-12-10 03:48 `671bc315b` (CORE3, shim bytes, `tauri-shell/web/src/ipc-bytes.ts`): `encodeBytes` follows
  `JSON.stringify` (`toJSON`, boxed values, non-finite numbers to `null`, dropped `undefined`/functions, `BigInt` and
  cycles throw) with bytes as `{"$bytes"}`; `decodeBytes` keeps own `__proto__` keys. Same wire as before (Tauri's
  `invoke` is JSON). Known Electron difference, not new: structured clone keeps `NaN`, `Infinity`, `Date`, `Map`, cycles.
- 03:48 `projects:*` remote branch (WF-PORT, `workflow-app/src/projects/remote.rs`, committed): the 23 routes equal
  `PROJECTS_V1_ROUTES`; `projects-v1` plus the extra capability for `setProviderUse`, `addAgent`,
  `setAgentWorkspace` (checked in the other order; same text `error.project.serverTooOld`); body `{input}` or `{}`;
  `projects:choose-folder` stays local (Electron: `payloadHandler`). Remote project events: `servers/src/events.rs:220`
  `projects_wire_event` checks only the list shapes (`is_array`), where `projectsWireEvent` runs the full guards
  (`isProjectSummaryList`, `isProjectChat`, page limits). Not a bug: the Tauri page runs the same preload decoders
  (`decodeProjectsChangedEvent`), so a bad event is still dropped before the UI.
- 03:48 `routine-results:options|destination|set-destination` remote branch (WF-PORT, `routine_results/mod.rs:555`):
  routes equal `ROUTINE_RESULTS_ROUTES`, raw `input` as body (not `{input}`), `routine-results-v1`,
  `error.team.routineResultsUnsupported`; `deliveries` and `resend` stay unscoped (`payloadHandler`).
- 03:48 `custom-agents:list|save|delete` remote branch (CATALOG, `custom_agents/mod.rs:379`): routes, `{id}` body for
  delete, `custom-agents-v1`, `error.provider.customAgentsUnavailable`.
- 03:48 the 15 groups with a non-empty `remote` list (the shell skips `require_local_server` for them): each has
  remote code (`servers()` / `RemoteServers`) in its crate: `agentImport`, `agentFolders`, `channelFolders`, `events`,
  `hostBorrow`, `hostAdmin`, `leftover`, `crm`, `githubConnector`, `customAgents`, `projects`, `routineResults`,
  `providerAdmin`, `servers`, `voice`.

- `host:*` (21, SRV2, `crates/host/src/rpc.rs`, registered 02:15): every decoder against `server-inputs.ts` and
  `avatar-inputs.ts` (texts, check order, UTF-16 lengths, `email` trim, `permanent: true` only, appearance color
  `^#[0-9a-f]{6}$`), every service call and its defaults against `team-handlers.ts` and `host-service.ts`. Gap: W-8.
- `crm:*` (10, CATALOG, registered, rows PORT, parity fixtures not yet in `crates/app-catalog/tests`): scope parsing
  (`parseAgentRequest`), decode before the remote branch, `serverTooOld` text, `sourceConnect` (trim, check, lock,
  key then insert, key removed on a failed insert, `slice(-4)` hint), `sourceDisconnect`, `sourceSync`, `setSettings`
  and `apply` `crm-changed` rules, the sync and the 5-minute poll (`ensuring(changed)`), the settings and Stripe key
  files (`version: 1`, atomic write). Gap: W-7 (the Stripe key is not registered as a secret).
- `app:open-url`, `app:list-external-link-browsers`, `app:choose-external-link-app` (CORE3, `links.rs`):
  `ExternalLinkOpener.open` and `listBrowsers`, `decodeMacBrowsers`, `commandWords`, `externalLinkAppName`,
  `startProgram` (detached, `MM_NOTTTY`, 3 s exit watch on Linux), the dialog options. Gap: RP-008 (input texts).
- `app:set-external-link-preference` (`app_prefs.rs`): `isExternalLinkAppPath` (trim, 1..1024 UTF-16, no NUL/CR/LF).
- `browser:drop-live-view-files`, `browser:window-model-publish`, `browser:window-action`, `browser:window-model-get`
  (REV-BD, `tauri-shell/src/browser.rs`): `decodeLiveViewDrop` limits and texts; the sender checks of
  `authorizedHandler(fromMainRenderer | fromBrowserWindow)` come before the payload decoder, as in Electron.

## Fixed

| Id | Severity | Owner | Fixed | Checked by REVIEW-PORT |
| --- | --- | --- | --- | --- |
| RP-021 | high | CATALOG | 2026-12-10 04:46 `1b07fa0ba`: `templates/contract.rs:260` checks the fields with the process registry (`codebot_runtime::redaction::contains_secret`), as `containsSecret` in `agent-template-service.ts:198`, `:432` | 04:48: `rp021_a_template_with_a_registered_secret_is_refused` passes without `#[ignore]` (1 passed, `logs/review-port/templates-2.log`) |
| RP-003 | medium | WS, CORE3 (shell) | WS 2026-12-10 01:50 (`workspace/src/handlers.rs` per-window watches); shell 02:48 checkpoint (`tauri-shell/src/windows.rs` `stamp`, `addressed`, `release_calls` on close, page load and renderer loss) | 04:46: WS `rp003_one_window_unwatch_keeps_the_other_windows_watch` passes (04:05); shell `windows::` 5 passed, 0 failed (`CODEBOT_SHELL_TEST=1 cargo test -p codebot-tauri-shell --bin codebot-tauri-shell -- windows::`, `logs/review-port/shell-3.log`) |
| RP-001 | critical | WS | 2026-12-10 01:50: a workspace with its own folder source (every core of the shell: `services_config` always sets one) never reads `folders` from params | 02:10: `rp001_renderer_cannot_choose_the_explorer_roots` passes; `#[ignore]` removed. The shell part (keep only `serverId` and `payload`) stays a hardening item under RP-003 |
| RP-002 | critical | WS | 2026-12-10 01:50: `git` runs with the core's own `PATH`; `searchPath` from a page is never read | 02:10: `rp002_renderer_cannot_choose_the_git_program` passes; `#[ignore]` removed |
| RP-007 | medium | PREFS | 2026-12-10 ~02:00: `Prefs::answer` takes an `emit` that sends each event at once; `set_approval` calls the agent service's `notify_agents_changed` (it sends its own event) | 02:10: `rp007_last_agents_changed_event_shows_the_new_access` passes (test rewritten for the `AppServices` API, no `#[ignore]`) |
| RP-004 | medium | CORE3 | 2026-12-10 ~02:15: `links.rs` `open_with` reads the saved external link setting (`Launcher`, `decode_mac_browsers`) before `app:open-url` opens a link | 02:40: shell `links::` 14 passed, `native::` 5 passed (`cargo test -p codebot-tauri-shell --bin codebot-tauri-shell`). The shell is a binary crate, so there is no REVIEW-PORT test; the owner tests pin it |
| RP-008 | low | CORE3 | 2026-12-10 02:21: `native.rs` `url_payload` (`requireString("URL", 8192)`, JavaScript blank and UTF-16 length, the Electron texts) and `http_link` (`TypeError: Invalid URL`) | 02:40: `native::` 5 passed, among them `the_url_argument_has_the_checks_and_texts_of_electron` (emoji limit, U+0085, U+FEFF) |
| RP-012 | medium | HOSTADMIN, VOICE-B | 2026-12-10 ~02:45: `channels/host_admin.rs` installs `HostVoice` (`VoiceModels` over the voice service) with `set_voice` | 03:04: `rp012_the_local_voice_model_answers` passes (`cargo test -p codebot-core --test qa_review_host_admin_wiring`); no `#[ignore]` |
| RP-010 | medium | HOSTADMIN | 2026-12-10 02:50: without an installed store (`ProviderSecrets::installed()`), a change that deletes a stored value is refused before the file is written | 03:05: passes (`cargo test -p codebot-host-admin --test qa_review_host_admin`) |
| RP-011 | medium | HOSTADMIN | 2026-12-10 02:50: default `UserBrowsing` is `browsing::BrowsingStepsFile` (the steps file and its write path are removed) | 03:05: passes (same run) |

## Passes

Spot runs of owners' tests, with the command and the result.

- 2026-12-10 04:05 REVIEW-PORT files on the working tree (lane 1): `cargo test --offline --no-fail-fast -p
  codebot-messaging-app -p codebot-app-catalog -p codebot-connectors -p codebot-workspace -p codebot-host-admin --test
  qa_review_secrets --test qa_review_import --test qa_review_vault --test qa_review_explorer_watch --test
  qa_review_host_admin -- --include-ignored`: 8 passed (RP-003 WS, RP-010, RP-011, RP-014, RP-015, RP-017 custom
  agents and vault), 1 failed as filed (RP-017 messaging). Log `$OBC/logs/review-port/crates-qa-2.log`.
- 2026-12-10 02:10 WS: `cargo test -p codebot-workspace --test qa_review_explorer_watch --test renderer_params`: 6
  passed (RP-003 window watches; page folders ignored, main-process folders kept, page `git` never runs, per-window
  watches and release, bad `subscriber` refused). Matches the WS note.
- 2026-12-10 02:10 REVIEW-PORT files: `cargo test --no-fail-fast -p codebot-core --test qa_review_prefs --test
  qa_review_renderer_params --test qa_review_app_prefs -- --include-ignored`: RP-001, RP-002, RP-007 pass; RP-005 fails
  (open, as expected).
