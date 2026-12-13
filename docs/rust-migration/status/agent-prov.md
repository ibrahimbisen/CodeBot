# AGENT-PROV handoff (2026-12-10, third session)

Owner: AGENT-PROV (the agent-facing provider runtime in `crates/agent-host`: `providers/`, `status.rs`). Lead:
RT-WIRE3 (`agent-host.md`).

## Confinement and folder lock (2026-12-13)

Status of the port of `src/backend/process-confinement.ts`, `src/backend/lock/*` and the lock part of
`claude-client.ts`. Checked with `cargo check` on macOS only. Linux and Windows are not tested.

| Part | Rust | State |
| --- | --- | --- |
| Own confined process of a Workspace only agent (`#ownProcessFor`, `#confinedKey`, `#startConfined`) | `agent-host/src/providers/runtime/accounts/own_process.rs` | done (33d09e435) |
| Seatbelt profile (macOS), bubblewrap (Linux), Strict read rules, state paths of each provider | `agent-host/src/providers/confinement.rs` | done (33d09e435, faa9b6f79) |
| Providers with a confined process | Pi, Inception, DeepSeek, OpenRouter, Muse, Kimi, Grok, Cursor, Antigravity, custom agents (`status.rs` `CONFINEMENT_PORTED`) | done. OpenCode, Cline, Hermes, Devin, Copilot and Mistral refuse Workspace only until their Rust clients exist |
| Claude folder lock: lock sandbox, lock hook, sandbox check, ask flow | `claude/src/agent/lock_gate.rs` | done (2c4323196) |
| `lockStrategy`, `providerLock`, `lockRefusalMessage` (the refusal in `ensureAgentClient`) | `confinement.rs` `lock_strategy`, `own_process.rs` `provider_lock` and `refuse_lock` | done |
| Container driver (`CODEBOT_LOCK_CONTAINER=auto\|always\|never`, `CODEBOT_LOCK_CONTAINER_IMAGE`, Docker or Podman) | `claude/src/container.rs` | done. It also looks in the macOS install folders of Docker, OrbStack, Rancher Desktop and Podman, because an app that the Finder starts has a short `PATH` |
| Container for Claude (`spawnClaudeInContainer`, shell gate `container`) | `lock_gate.rs` `lock_plan`, `agent/mod.rs` `start_thread` (`Launch::Container`) | done |
| Container for the confined providers (`containerExecTarget` in `confineSpawnTarget`, `ensureProjectContainer` before the start) | `confinement.rs`, `own_process.rs` | done |
| Policy `always` with Strict and no container tool | `error.lock.containerMissing` | done. A failed `docker run` gives `error.lock.containerFailed` |
| `causeLine` of a confined custom agent (`isDeniedWriteLine`) | `providers/src/process.rs` `SpawnSpec.cause_line`, `acp.rs` `AcpClient::with_cause_line`, `acp_client.rs` `Confine::with_cause_line` | done |
| Workspace only hint of a custom agent (`#deniedWrite`, `#explain`, `#publicError`) | `custom_agents_client.rs` | done |
| Pi `providerStateDirectory` (`<userData>/provider-state`, folder mode 0700) | `ProviderContext::provider_state_directory`, `pi_client.rs` | done. A confined Pi can read this folder (Strict hides the home area) |
| Muse private temp folder | none | the old app gave Muse no private temp folder. `privateTemp` was for Antigravity on Windows only |
| Approvals of a confined agent | `attention/ports.rs` `client_respond` | checked: an approval keeps the id of the client that sent the request (`ClientIds`), and the answer goes to that client. The own process of the agent gets it, not the shared process |
| Container on macOS | - | as in the old app, the container runs the CLI of the host in a Linux image. A macOS CLI does not start there, so on a Mac the container mode is for a Linux server setup, not for daily use |
| `privateTemp` (Windows) | none | not ported |

## Done (in `crates/agent-host/`)

Earlier sessions: `providers/runtime.rs` (`ProviderRuntime`), `providers/client.rs` (`RuntimeClient`, Codex client),
`providers/ports.rs`, `providers/failover.rs`, `providers/sign_in_waits.rs`, `providers/model_choice.rs`,
`providers/service.rs`, `status.rs`, `providers/agent_update.rs` (`#applyAgentUpdate`), `providers/host_hooks.rs` (the
`hooks:` block of `new ProviderRuntime` in agent-service.ts), the `CliLookup` seam, `tools/record-agent-update.ts` +
`tests/agent_update.rs` (TS replay and the identity test).

This session:
- `providers/acp_client.rs` (new): `AcpFacadeRuntimeClient`, the TS `RustAcpFacadeClient` (`src/main/rust-bridge/
  providers.ts`) over `codebot_providers::acp_facade::AcpFacade` in process. `DriverFactory` now makes it for the
  providers that TS sends to the Rust facade: Kimi (`kimi acp`, `KIMI_CLI_NO_AUTO_UPDATE=1`, the saved region of the
  Python CLI, `agentEnvironment`). Host failures keep their TS kind (timeout, session busy, turn active, exit).
- `ProviderContext::agent_environment()` (default: none; the shell must set it, CORE3/CONN).
- `tests/provider_switch.rs` (new), `tests/support/fake-acp-agent.cjs` (a small ACP agent, run by Node):
  1. a real switch Codex -> Kimi -> Codex where Kimi runs through `DriverFactory`, the facade and the fake CLI:
     initialize and model discovery seen by the CLI, Kimi `available` with its models, the same agent id and main
     thread, old sessions kept inactive, a `kill -9` of the CLI restarts it, the CLI ends when the providers stop;
  2. the host hooks: effects asserted for the query hooks (`isProviderAssigned`, `sharedRoot`, `isAgentBusy`,
     `isProviderBusy`, `isProviderBusyApartFrom` before and during a running turn; a gone host answers as an empty
     service) and for `onProvidersUnready` (a runtime snapshot only while a usage limit holds an agent). The mutating
     hooks are smoke-tested only: `onProvidersReady`, `onProviderResumed`, `onProviderHeld`, `onAccountsChanged`,
     `clearLoadedThreads` run without an error event; `onProviderLost` is seen only through the runtime's restart;
     `onClientStopped` is not called by a test;
  3. the queued-switch stall test: a busy agent queues a switch to Claude, Claude's process ends and its new start
     waits; the drain hook (`engine_routes::limits::start_pending_runtime`) follows the switch; meanwhile the agent
     list, another agent's update and the provider status answer within 5 s; when the start goes on, the switch ends
     on the same thread.
- `tools/record-agent-update.ts`: the REAL TS `UsageLimitGate` instead of the open stand-in, the glue's gate calls as
  in agent-service.ts (`mayDrain(agentId)`, `isSpent(usageLimitOf(..))`, `chosen(id, usageLimitOf(..))`), new steps
  `reach` / `fail` / `complete`, provider accounts per scenario. New scenarios: "held and spent balance" (a hold, a
  field and backup models while held, leaving the held model, a spent-balance failover, an error failover, a move onto
  the held model, the end of the limit) and "an account change" (an added account, an unknown one, back to the default
  while busy, leaving a limited account). Fixture: 8 scenarios, 83 steps.
- `tests/agent_update.rs`: replays the new steps on the host's gate (`usage_limits().reached/failed/completed`); the
  account scenario is an ignored test (`account_changes_match_the_electron_app`) until the host has ProviderAccounts.

## Provider matrix (what `DriverFactory` makes)

| Provider | Rust client | State |
|---|---|---|
| codex | `codebot_providers::codex` | wired |
| kimi | `acp_facade` (flavor `kimi`) | wired (this session) |
| acp (custom agents) | none: needs `custom-acp-agents-client.ts` (856 lines) | `nativeNotStarted` |
| claude | `codebot-claude` is the CLI/SDK layer only; `claude-client.ts` (4347 lines) not ported | `nativeNotStarted` |
| opencode, cursor, cline, devin, copilot, mistral, hermes, grok | the facade has their flavors, but TS sends none of them to it (turn path only) | `nativeNotStarted` |
| pi, inception, deepseek, openrouter, muse, antigravity | none | `nativeNotStarted` |

The ACP pipe (`codebot_providers::acp::AcpClient`) is the transport under the facade, not a client of its own. Every
facade agent still lacks the CodeBot MCP bridge (`local-mcp-bridge.ts`), the history store, `servesModel`, the image
fitter and confinement. No Cargo.toml change was needed (`codebot-providers` is already a dependency).

## Tests (how to run)

From `$OBC/repo` after `. $OBC/tools/env.sh`:
- `$OBC/tools/heavy.sh cargo test -p codebot-agent-host --offline --test agent_update --test provider_switch --test model_choice`
- `$OBC/tools/heavy.sh cargo test -p codebot-agent-host --offline --lib providers::`
- `$OBC/tools/heavy.sh cargo test -p codebot-agent-host --offline --test agent_update -- --ignored` (accounts; fails
  until ProviderAccounts)
- `$OBC/tools/heavy.sh cargo clippy -p codebot-agent-host --all-targets --offline`
- Re-record (never edit the fixture by hand): `$OBC/tools/heavy.sh bun crates/agent-host/tools/record-agent-update.ts`

Results (05:45, in a clean worktree at HEAD `$OBC/wt/agent-prov` with my files, because the shared tree had other
streams' WIP that did not compile: `lifecycle/removal.rs`, an untracked `analytics.rs`): `provider_switch` 3/3,
`agent_update` 2/2 + 1 ignored (the account scenario: 24 differences, not triaged; expected from the missing
ProviderAccounts),
`--lib providers::acp_client` 3/3. Clippy `--all-targets`: 0 warnings in my files after the `KimiReaders` fix.
Known deviation marked in the replay: `MARKER_NOT_STORED` (4 steps; RT-WIRE3 `append_in` passes no `commandId`, so a
second model-switch marker is not stored); remove the marks when it is fixed.

## Next steps, in order

1. Ports to assign (manager): the Claude client translation, the custom ACP agents client, the MCP bridge, Pi and
   Muse. Each lands as one more arm of `DriverFactory`; the switch test takes one more fake CLI.
2. The other ACP flavors through the facade, once PROVIDERS/CLIENT say the facade serves them (one `facade_spec` arm
   each: argv, env, sign-in text, flavor key).
3. ProviderAccounts in the host (then un-ignore `account_changes_match_the_electron_app`).
4. Switch the channel seams to AGENT-TASKS' functions once `channels.rs` is committed (`failover.rs`
   `channel_owns_waiting_work`, `note_channel_model_switch`; `agent_update.rs` `channel_context_threads`,
   `channels_wake`).
5. Host hooks still skipped (wait for owners): `channels.recover()`, `#channelRoutines.reconcileAll()`,
   `#boot.backfillProviderHistory()` + `compactThreadEvents()`, `#queue.wakeAfterEditHold`,
   `#warmGenerations.ownerStopped`, the custom-endpoint hooks, `onAgentClientLost`.
6. `agent:get-usage`, `agent:get-analytics`, `host:get-analytics`; `update_provider_cli`, sign-in flows, confined
   agents; a provider runtime parity recorder (start/restart/backoff texts).

## Open problems

- Bug (RT-WIRE3, data loss): `conversation.rs` `append_in` passes no `commandId`, so later model-switch markers are not
  written (filed: `agent-host.md` AGENT-STORE list, integration-health 04:40). The replay marks the steps
  (`MARKER_NOT_STORED`).
- RT-WIRE3's uncommitted `Cargo.toml` puts `codebot-catalog` under `cfg(unix)` (breaks Windows; integration-health
  05:10).
- Not asserted: the effects of the mutating host hooks (`onProviderLost` orphans, attention and turn interrupts,
  `onClientStopped`, `onProvidersReady` drains). A real probe needs a turn started through the runtime: a turn seeded
  in the database is not in the turn registry, so `interrupt_turns_of` has nothing to end.
- Not recorded yet: the account pool moves and the task-thread handover branches of `#applyAgentUpdate`.
- Unverified: the facade adapter on Windows (the Kimi test is unix-only: it needs Node and a runnable script) and with
  the real Kimi CLI; `agentEnvironment` is empty in the app until the shell sets it; Kimi's region env for the Python
  CLI is unit-tested only through `facade_spec`.

## Open requests to other agents (also in `integration-health.md`)

- Manager: assign the Claude, custom ACP, MCP bridge, Pi and Muse ports (05:10).
- CORE3 / CONN: a `ProviderContext` from the shell with `agent_environment`.
- RT-WIRE3: `commandId` in `append_in`; `codebot-catalog` to `[dependencies]`; `client_reader.rs`
  `next_reader_event` + `tools::on_request_cancelled`.
- AGENT-TASKS: `channels.recover()` and the channel functions; AGENT-ENGINES: `backfillProviderHistory` /
  `compactThreadEvents`; AGENT-MAILBOX: `wakeAfterEditHold`.
