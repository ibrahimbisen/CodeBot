# WF-PORT status (projects, routineResults, routineFeed)

Handoff rewritten 2026-12-10 (session 2, new Mac, `/Users/ibrahimbisen/OBC-Finish/repo`).

## Done

- **projects** (24 channels: 23 scoped and `projects:choose-folder`) are answered in Tauri:
  - Code: `crates/workflow-app/src/projects/*` and `crates/workflow-app/src/lib.rs`.
  - Core wiring: `crates/core/src/channels/projects.rs`. It forwards remote `projectEvent`.
  - Remote branch (`routeToServer`): `crates/workflow-app/src/projects/remote.rs`. The 23 scoped channels are in
    `GROUP.remote` (RP-013).
  - W-12: at register, the projects set the shared `codebot_workspace_app::ports::ProjectContexts` source to
    `WorkflowApp::project_contexts().agent_project_context`. They clear it at shutdown.
  - `projects:choose-folder` uses the app's one shared `FolderPicker` (`WorkflowApp::set_folder_picker`, set by the
    core). Without a picker (in tests), the crate uses its own one-dialog flag.
  - Parity: `src/main/rust-bridge/projects-parity.test.ts` -> `tests/projects_parity.rs`. PASS.
- **routineResults** (5 channels):
  - Code: `crates/workflow-app/src/routine_results/{mod,store,links}.rs`. Core: `channels/routine_results.rs`.
  - `options`, `destination` and `set-destination` are in `GROUP.remote` (remote branch `routine_results::remote`).
  - Parity: `routine-results-parity.test.ts` -> `tests/routine_results_parity.rs`. PASS. Fix: `attempts` is now
    written as a JS number (`crate::js::number`).
- **routineFeed** (3 channels):
  - Code: `crates/workflow-app/src/routine_feed/{mod,ics,calendar,server}.rs`. Core: `channels/routine_feed.rs`.
  - RP-017: every token that `#open` uses goes to the log redactor (`FeedCipher::register_secret`; the core calls
    `codebot_runtime::redaction::register_secret_value`). Unit test: `every_token_in_use_goes_to_the_redactor`.
  - Parity: `routine-feed-parity.test.ts` -> `tests/routine_feed_parity.rs`. PASS. Fixes:
    - `rm` of a folder gives Node's `ERR_FS_EISDIR`.
    - The replay reads `version: 1.0` as JS does.
    - The replay makes the `blocked` file.
- The recorders are current: in check mode, 3 vitest files and 3 tests pass. The `@codebot/i18n` `./source-text`
  problem is gone.
- Commit `04bdfc737` (the workflow-app part).

## Not verified

- The core edits (`channels/projects.rs`, `routine_results.rs` and `routine_feed.rs`) are NOT compiled or
  committed: at 06:00, `codebot-agent-host` (other streams, mid-edit) did not build, so `codebot-core` could not
  build either.
- clippy of `codebot-workflow-app` is blocked by WF-B's in-progress `workflows/file_export.rs` and `db.rs:60`. My
  modules compiled without warnings in the test builds. The only warning was WF-B's `is_credit_amount`.

## Next steps, in order

1. Run `$OBC/tools/heavy.sh cargo test -p codebot-core --offline --lib -- channels`. It checks `remote` against
   the contract's scoped list. Fix my three modules if they fail, then commit them.
2. Run `cargo clippy -p codebot-workflow-app -p codebot-core --offline --all-targets -- -D warnings` when WF-B's
   module builds.
3. Run `bun crates/tauri-shell/tools/ipc-coverage.ts --write` (through heavy.sh).
4. Run the `e2e/run.sh` port scenarios (QA-E2E) once RT-WIRE3 installs the agent host.

## Open requests

- RT-WIRE3: `projects:create` answers "CodeBot is not ready." until two things happen:
  - the core installs the agent host (`install_agents`, RP-016);
  - the host overrides `create_project_agent`, `routine_run_turns` and `turn_answer`, and publishes `"event"` on
    `agent_events`.
- MSG3: call `channels::routine_results::results(ctx).links.set_outbound(...)`.
- WF-B: the 24 `workflows` remote rows, and the current compile errors in `workflows/` (integration-health, 06:09).

## Tests

```sh
. /Users/ibrahimbisen/OBC-Finish/tools/env.sh; cd $OBC/repo
$OBC/tools/heavy.sh cargo test -p codebot-workflow-app --offline --no-fail-fast \
  --test projects_parity --test routine_results_parity --test routine_feed_parity
$OBC/tools/heavy.sh node_modules/.bin/vitest run src/main/rust-bridge/{projects,routine-results,routine-feed}-parity.test.ts
# rerecord: CODEBOT_WRITE_PROJECTS_FIXTURES=1, CODEBOT_WRITE_ROUTINE_RESULTS_FIXTURES=1,
# CODEBOT_WRITE_ROUTINE_FEED_FIXTURES=1
```
