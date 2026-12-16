p4-db: the main database `codebot.db` moves into Rust one area at a time (memory, roster, usage, threads). Design: `main-db-plan.md` ("Sync bridge", "Sharing the file", rule "threads go to Rust only outside TS save steps"). Rust migrates first (`db:init` before TS `CodeBotDatabase.initialize`); TS keeps its own connection to the same WAL file (busy_timeout 5000) for everything not yet ported.

Phase 4 (threads) is DONE: in Rust and routed from TS behind `CODEBOT_RUST_DB_THREADS` (off by default) under the named rule below; `THREADS_AREA_PORTED` stays false.
Phase 5 (routine storage) is DONE and routed behind `CODEBOT_RUST_DB_ROUTINES` (off by default).
Phase 7 (this file was rewritten for it): part 1 DONE (the rest of the routine store in Rust: webhook route store, run queries, hidden-agent pause, channel delete with routine cleanup; commit 2d786e039a); part 2 batch 2: plan committed (7c3d87d930), area 1 MCP DONE (c55d303e74), area 2 WORKFLOWS DONE (store dd7946a4b1, run store 7962363695, GitHub store + composite startRun in the batch 3 commit), area 3 CHANNELS DONE (reads and writes behind CODEBOT_RUST_DB_CHANNELS, DB-A `p4-db-a.md`; `rebuild` and `commit` with a caller `written` callback stay TS), area 4 MAILBOX DONE (`db:mailbox.q`, DB-A; `mailbox-store.ts` has no other SQL), area 5 AGENT STATE DONE (`CODEBOT_RUST_DB_AGENTSTATE`, DB-A), areas 6 PROJECTS, 7 ROUTINE EXTRAS, 9 BROWSER DONE and area 8 MESSAGING DONE except the CRM (DB-B `p4-db-b.md`), area 10 CLIENTS is not a DB area (no `codebot.db` SQL), area 11 SHELL is the guard lift (not done, by instruction).
Status 2026-12-10 (P4-DB): the one store left with its own SQL on `codebot.db` is the CRM (`crm/crm-store.ts`, `crm-source-store.ts`, `crm-agent-view.ts`); see "CRM" below.
Phase 6 is DONE: (1) memory, roster and usage have the same outside-save-step guard as threads (`area-route.ts`: `outsideTsTransaction`, `routedBackend`; `memoryGoToRust`, `rosterGoToRust`, `usageGoToRust`; composite calls fall back to the whole TS path inside a transaction), tests in `db-areas-routing.test.ts` (a) outside tx goes to Rust and equals TS, (b) inside tx falls back, no hang, rollback works, (c) off stays TS; (2) routine webhooks `saveRecord` and `receiveWebhook` in Rust (commit before 5ffcc55752); (3) `importRuns` and `skipMissed` in Rust (5ffcc55752), routing tests in `db-routines-routing.test.ts`.
Reused from p4-workflows: `receipts::receipt_cutoff`, `events::webhook_mismatch`, `events::webhook_run_instruction`, `routines::missed_occurrences`, `schedule::*`. Its twin `routes.rs` is a memory-only fake, so `crates/db/src/routines.rs` is the single SQL source.

## REV-BD polish round (2026-12-09): sync bridge and QA fixes
- **Sync bridge (`src/main/rust-bridge/db-sync.ts`, rewritten):** request ids (a late reply is dropped, QA 2); replies
  through a `MessageChannel` + `receiveMessageOnPort` while the caller waits on an `Atomics` counter (no 16 MiB buffer,
  QA 3); supervised restart of a dead helper on the next call, replaying the last `db:init` (5 a minute, then
  `HELPER_GONE`, logged by `db-startup.ts`, QA 4); error replies with the SQLite extended code become `RustSqliteError`
  (`code` `ERR_SQLITE_ERROR`, `errcode`), so `DeltaBuffer` retries a busy save as on the TS path (QA 5).
- **Line reading (`crates/db/src/line_json.rs`, used by `codebot-main-db` and the agent db host `protocol.rs`):** a
  lone surrogate escape becomes U+FFFD (node:sqlite parity); an unparseable line with an id gets an `INVALID_PARAMS`
  reply; invalid UTF-8 is read lossily (QA 1).
- **Locale lowercasing (`crates/db/src/case.rs`):** `codebot_lowercase` and the query normaliser follow ICU special
  casing for tr/az (dotted/dotless i), lt (dot above) and final sigma. TS sends `caseLocale` ("tr", "lt" or none, from
  probing its own `toLocaleLowerCase`) with each request; `CODEBOT_CASE_LOCALE` sets the helper's default (QA 11).
  Not covered: the Rust core's own MainDb (no `caseLocale` there yet; it does no title search today).
- **`EndpointError.sqlite_code`** (`endpoints.rs`, `sqlite_code(&DbError)` walks the error sources); core only reads
  the existing fields.
- **Start and time-outs (after CAT's e2e finding):** the worker starts with `execArgv: []` (under `--inspect-brk` it
  waited for a debugger and the app froze 60 s at `db:init`); a call waits at most 5 s for the worker, then fails at
  once from then on; `startRustMainDb` is async (`callAsync("db:init")`, 5 min, the thread keeps running) and logs
  through the app logger. A timed-out call stops that helper (next call: a new helper, `db:init` replayed); a second
  time-out stops the helper for good. Reply lines end at "\n" only (U+2028/U+2029 cut them before; QA-WT #4).
  Tests: `db-sync.test.ts` (worker flags, U+2028, time-out rules, non-blocking `callAsync`, a worker that never runs).
- New dependency edge: `codebot-db` -> `unicode-normalization` (already in Cargo.lock).
- Clippy: the 18 warnings `cargo clippy -p codebot-db --all-targets` showed in older db files are fixed (slices
  with `from_ref`, collapsed `if`, type aliases, `allow` with a reason for row-shaped argument lists; the routine
  schedule comparison keeps comparing JSON texts on purpose).

## POLICY: TS fallbacks stay (decided by the user, Phase 7 batch 3)
No TS path is deleted until the release AFTER all areas are on. Every ported area keeps its unchanged TS code behind the switch and behind the outside-save-step guard (`*GoToRust`). Deleting the TS fallbacks, the guards and `THREADS_AREA_PORTED`-style flags is the last step of the lift list (see "Remaining and decisions"), done one release after every `CODEBOT_RUST_DB_<AREA>` is on by default.

## Done
Switches (all off by default): `CODEBOT_RUST_DB_MEMORY`, `_ROSTER`, `_USAGE`, `_THREADS`, `_ROUTINES`, `_MCP`, `_WORKFLOWS`, `_CHANNELS`. A method of an area that is off is refused; core registers `db:*` only if any area is on.

- Bridge: `src/main/rust-bridge/db-sync.ts` (worker thread owns helper `codebot-main-db`, main thread blocks with `Atomics.wait`; request ids, replies over a `MessageChannel`, 60 s limit; see "REV-BD polish round" for restarts and time-outs), `db-startup.ts`, `db-main.ts`, `db.ts`.
- Memory (0d5c49ee9e, b15fd09159, 75e66edc0f), roster (428e6df45f), usage and thread summaries (473f33a2e6): in Rust and routed from TS. The usage REPORT stays TS by decision.
- Catalog (47adaf7ec3): `codebot-catalog` depends on `codebot-db`; `memory_reads_and_search` runs on `AgentMemoryStore`.
- Threads, Rust side, every piece checked against fixtures recorded from the TS code (`db-slices-parity.test.ts` -> `crates/db/tests/slices/fixtures.json`, replayed through `MainDb::call` with table dumps). `serde_json` has `preserve_order` + `float_roundtrip` so stored JSON keeps `JSON.stringify` key order:
  - `thread_messages.rs` (077e957796) order keys, pins, deletions; `thread_misc.rs` (49bd8377a9) provider sessions, storage queries, agent history, turn trace; `conversation_writer.rs` (e1f4625878) every TS write transaction is ONE endpoint; `conversation_queries.rs` (df5b81ddf0) reads, pages, search; `thread_replay.rs` (5bae3cf58e) rebuild and event compaction; `mailbox_projection.rs` + `provider_history.rs` (990363046e).
  - Step 1, `hosted_site.rs` (bf5c333797): hosted-site-event-log with the `url` crate (`url = "2.5"` in `crates/db/Cargo.toml`, same version as in the lock). Fixture scenario `hosted-site` includes non-ASCII and `xn--` hosts, `localhost` hosts, bad schemes/credentials/ports, empty `?`/`#`; Rust equals TS on all.
  - Step 2, validators (06518822ea, done by a helper agent): `crates/db/src/validators.rs` ports the whole `isConversationMessage` (nested fields, ui-blocks, trace) and `isConversationTurnTrace`; `withoutInvalidTrace` drops an invalid trace from an otherwise valid message. Reactions mirror `emoji-regex` 10.6.0 exactly with NO new dependency: `crates/db/tests/gen-emoji-pattern.mjs` writes `src/emoji_pattern.rs` (re-run it if `emoji-regex` is upgraded). Scenario `validators`: about 430 cases (90 reaction strings: 61 accepted, 29 rejected, equal to TS).
  - Step 3, routing (this commit): see the rule.

## RULE "threads go to Rust only outside TS save steps"
- Helper: `threadsGoToRust(core)` in `src/backend/database/threads-route.ts` returns the Rust caller only if the switch registered one (`setThreadsRust`, set by `useRustThreadsBackend` in `db-threads.ts` when `CODEBOT_RUST_DB_THREADS` is on) AND `!core.connection.isTransaction`. Every routed threads method begins with it and falls through to the unchanged TS code when it returns null.
- Why: a TS save step (`withDatabaseTransaction`, `workflowTransaction`, channel/routine/crm/messaging stores, `persistMailboxChangesWith(write)` with an arbitrary TS callback) holds a write lock; a Rust call made then would wait on that lock (deadlock until the busy timeout) and its write would escape the TS transaction. Inside a transaction TS runs the same SQL on the same file, so atomicity is kept and it sees its own uncommitted rows.
- Routed: all of `conversation-queries`, `conversation-writer`, `thread-replay`, `thread-event-compaction`, `agent-history-queries`, `provider-sessions`, `mailbox-projection`, `provider-history-store`, `hosted-site-event-log`, `thread-summaries` (backend used only when the guard passes), and in `codebot-database.ts` pins, `threadMessageIds`, `deletedConversationMessageIds`, `importProviderHistoryMessages`, `persistConversationAndMailbox`, `persistConversationChangesAndMailbox` (new endpoints `db:threads.composite.conversationAndMailbox` and `conversationChangesAndMailbox`: mailbox write then conversation write in one Rust transaction; `importMessages` already existed). `persistMailboxChangesWith(write)` stays TS (arbitrary callback).
- Lifted when: the 44 TS modules outside `src/backend/database/` that use `.connection` (channel, routine, workflow, project, mailbox, team-chat, crm, messaging, conversation-read, mcp-server, webhook stores, ...) are ported, so no TS code opens a transaction on `codebot.db`.
- `THREADS_AREA_PORTED` decision: stays FALSE. The rule makes Rust handle only calls outside TS transactions, and the 44 stores still read and write this file through TS, so TS must keep opening it (`DatabaseCore` still opens the file; `rustOwnsMainDatabase` stays false). Setting it true would need those stores ported.
- Tests (`src/main/rust-bridge/db-threads-routing.test.ts`, real `codebot-main-db` on temp folders, skipped if the helper is not built): (a) switch on outside a transaction: calls reach Rust (persistConversation, appendMessage, queries.read, pin) and results plus `orchestration_events`/`projection_thread_messages` equal a TS-only copy; (a2) the two composite saves call exactly one composite endpoint each and match TS (incl. mailbox state); (b) switch on inside a TS `withTransaction`: no Rust call, no hang (under 2 s), the uncommitted row is visible to TS reads, a thrown error rolls the thread write back, a committed TS save step is visible to the next Rust call; (c) switch off: no Rust call at all.

## Routine storage API (Phase 5; commits 363ec01b5c Rust + fixtures, 395268e89a TS routing)
`crates/db/src/routines.rs`, ports of `routine-store.ts`, `agent-routine-store.ts` and the channel store on the agent tables (`projection_agent_routines`, `projection_routine_triggers/webhooks/runs`) and the channel tables (`projection_channel_routine*`). `crates/db` now depends on `codebot-workflows` (schedule math: `next_occurrence`, `once_instant`, `missed_occurrences`).
```rust
let store = codebot_db::routines::RoutineStore::new(&db, "agent")?;   // or "channel"; RoutineStore::for_tables(&db, &AGENT)
store.due(now_iso, &excluded_owner_ids)?                 -> Vec<Value>   // [{ routine, triggerId, nextRunAt, schedule }], ordered by next_run_at, trigger_id
store.next_due_at(&excluded)?                            -> Option<String>
store.get(owner, routine_id)? / get_record(..)? / list(owner)? / list_records(owner)?
store.active_runs(owner, routine_id)? / list_runs(owner, routine_id, limit, with_skipped)? / pending_runs()?
store.run_by_id(run_id)? / run_for_handle(handle_id)? / skipped_before(owner, routine_id, run_id, created_at)?
store.create_run(&routine, trigger_id: Option<&str>, start /* "scheduled" | "test" | "script" | "webhook" */, scheduled_for, run_id, command_suffix, now)?
store.attach_handle(run_id, handle_id, command_suffix, now)? / update_run_status(run_id, status, error: Option<&str>, command_suffix, now)?
store.advance_trigger(routine_id, trigger_id, next_run_at, now)? / complete_trigger(routine_id, trigger_id, now)? / mark_paused_by_run(routine_id, scheduled_for, command_suffix)?
store.skip_occurrences(&routine, due, scheduled_for, next_run_at, reason, run_id, now)? / record_missed(&routine, first, until, count, next_run_at: Option<&str>, reason: Option<&str>, run_id, now)?
store.create(&input)? / update(&input)? / delete(owner, routine_id, command_suffix, now)?   // input = the JSON of db:routines.create / update
```
Times are ISO strings (`toISOString` form), the clock and ids are arguments, results are the owner-neutral TS shapes (`ownerId` and `handleId`; map to `agentId` / `deliveryId` for the timer's `Routine` JSON). The same calls are `db:routines.<op>` endpoints with `kind: "agent" | "channel"` plus the same fields in camelCase (`ownerId`, `routineId`, `triggerId`, `runId`, `handleId`, `commandSuffix`, `now`, `excluded`, ...); see `RoutineStore::call` in the source and the scenario `routines` in `db-slices-parity.test.ts` for every shape.
- TS keeps input validation (names, limits, schedule texts with their i18n messages, once-ahead check) and sends the final values; Rust computes the first `next_run_at`, the missed-occurrence counts and the skipped-row merge. `delete` also revokes the webhook routes and forgets their receipts, as `revokeRoutineWebhooks(forget: true)`. The agent `hardDelete` cleanup of routines already lives in Rust `roster.rs` (not changed).
- Routing: `RoutineStore` (TS base class) methods `listRoutines`, `listRecords`, `getRecord`, `getRoutine`, `createRoutine`, `updateRoutine`, `delete`, `listRunRows`, `skippedRowsBefore`, `pendingRunRows`, `activeRunRows`, `dueRoutines`, `nextDueAt`, `advanceTrigger`, `markPausedByRun`, `completeTrigger`, `skipOccurrenceRow`, `createRunRow`, `attachHandleRow`, `updateRunRow`, `runForHandleRow`, `runRow` ask `routinesGoToRust` (`database/routines-route.ts`): Rust only when the switch is on and `!connection.isTransaction`, else the unchanged TS code (same named rule as threads, same lift condition). Wiring: `db-routines.ts` (`useRustRoutinesBackend`), `db-startup.ts`, area `routines` in `db.ts` and `Areas.routines` in `endpoints.rs`.
- Phase 6 moved to Rust (`save`, `receiveWebhook`, `importRuns`, `skipMissed`; scenarios `routine-webhooks`, `routine-startup`). Phase 7 part 1 moved the rest (`crates/db/src/webhook_routes.rs`: `routeFind|routeList|routeSetUrl|routeReplaceId|routeRotateSecret|routeHasWorkflow|routeRotateWorkflowSecret|routePendingRevocations|routeClearRevocation|routeListReceipts`; `routines.rs`: `queuedRuns|openRuns|failedRunsForHandles|ownersWithOpenRuns|pauseHiddenAgents|deleteChannel`; scenario `routine-extras`; routing tests in `db-routines-routing.test.ts`). `duplicate` stays composed of routed `list` + `create`. Formerly listed as TS (now Rust, kept for history): `WebhookRouteStore`, `duplicate` and `pauseForAgentsHiddenBeforeWork` (build on the routed methods or are one-off), `queuedRunRows`, `openRunRows`, `failedRunRowsForHandles`, `ownersWithOpenRuns`, the channel store's own routine cleanup in `channel-store.ts` (runs inside a TS channel-deletion transaction, so it does not fit the rule).
- Tests: scenario `routines` (TS-recorded, 70+ steps: create four schedule kinds, list/get/getRecord incl. a webhook-only routine, update/pause/reactivate, due with excluded owners, next due, scheduled and manual runs with duplicate command replay, attach handle, status changes incl. no-op and unknown run, advance/complete/pause-by-run, skipped rows then extension then a different reason, skippedBefore, delete with webhook revocation and receipt cleanup, and the channel kind) matched by `routine_storage_matches_typescript` (results and table dumps incl. events). Routing: `src/main/rust-bridge/db-routines-routing.test.ts` (a) on outside a transaction equals a TS-only copy, (b) inside a TS transaction no Rust call and rollback works, (c) off.
- Known differences: Rust-written routine events use the Rust wall clock for `occurred_at` of non-thread events (fixtures mask it); stored enum checks use the same messages as TS; not ported errors for a corrupt stored schedule differ in text only when JSON is not an object.

## Tests (final run, all green)
```
export CARGO_TARGET_DIR=/Users/ibrahimbisen/CodeBot/cargo-target/shared
/Users/ibrahimbisen/CodeBot/Shared/heavy-lock.sh cargo test -p codebot-db -p codebot-core --lib --bins --test registry --test slices --test endpoints --test memory --test parity --test behaviour --test golden
  # db: behaviour 9, endpoints 3, golden 1, memory 8, parity 2, slices 16; core lib 3 (+1 ignored), registry 2
/Users/ibrahimbisen/CodeBot/Shared/heavy-lock.sh cargo test -p codebot-catalog   # behavior 13, conformance 2
PATH=~/.nvm/versions/node/v24.22.2/bin:$PATH /Users/ibrahimbisen/CodeBot/Shared/heavy-lock.sh node node_modules/vitest/vitest.mjs run src/main/rust-bridge/db-threads.test.ts src/main/rust-bridge/db-threads-routing.test.ts src/main/rust-bridge/db-routines-routing.test.ts src/main/rust-bridge/db-usage.test.ts src/main/rust-bridge/db-roster.test.ts src/main/rust-bridge/db-memory.test.ts src/main/rust-bridge/db-main.test.ts src/main/rust-bridge/db-slices-parity.test.ts src/main/rust-bridge/db-parity.test.ts src/main/rust-bridge/db-roundtrip.test.ts src/backend/codebot-database.test.ts   # 11 files pass, 1 skipped; 131 tests pass, 2 skipped (11 files, adds db-areas-routing.test.ts)
CODEBOT_DB_WRITE_SLICE_FIXTURES=1 node node_modules/vitest/vitest.mjs run src/main/rust-bridge/db-slices-parity.test.ts   # regenerate fixtures
```
Build the helper before the vitest files that use it: `cargo build -p codebot-db --bin codebot-main-db` (a stale binary answers "Unknown method" for new endpoints). Lint: `node node_modules/@biomejs/biome/bin/biome check <files>`. TS typecheck (`bun run typecheck:node`, `typecheck:rust-bridge`) is clean for all db files; remaining errors in the tree belong to browser files of another agent. Temp folders only; the user's real codebot.db was never opened. Commits use `--no-verify`.

## Remaining
- Storage usage: `storageThreads`/`storageThreadSize`/`storagePlacementPage` direct calls take `.connection` (storage-usage-queries) and stay TS.
- Small TS methods still on TS: `threadHasEvent`, `readStagedTurns` helper callers go through `readStagedTurnPage` (routed). Generic stores that use `.connection` directly (the 44 modules).
- The TS routine store has no direct tests of its own in `routine-store.test.ts` form; parity is the recorded `routines` scenario.
- Memory, roster and usage now have the guard (Phase 6); their per-method behaviour inside transactions is the unchanged TS path.
- Non-thread events written by Rust (mailbox) use Rust wall-clock `occurred_at`, not TS `now` (fixtures and the routing test mask it).

Deliberate gaps (documented in code): V8 legacy `Date.parse` forms in `autoAnswer.at` (`"2026-1-1"`, `"07/01/2026"`) are accepted by TS and rejected by Rust; numbers beyond f64 and lone-surrogate escapes in stored rows fail to parse in Rust where `JSON.parse` succeeds; `queries.messages`/`queries.read` use the same `decode_message_json` but have no direct fixture; numeric item ids in provider history staging are not supported (TS stores `5.0`); JS error texts from `JSON.parse` are not reproduced; `toLocaleLowerCase` is approximated by `to_lowercase`; the sort date parse handles ISO forms only (others sort as MAX_SAFE_INTEGER).

## Open problems and decisions
- DECISION for the user: port the 44 stores (or give Rust a read/write SQL escape endpoint) so the rule can lift and `THREADS_AREA_PORTED` can become true. Until then TS keeps the file open.
- `crates/core/tests/runtime_wire.rs` does not compile (not mine). `pricing.rs` duplicates the runtime crate's price list.
- p4-core should exclude `db:*` from the Tauri shell allow-list explicitly.
- Fixture compare allows 1e-15 relative error for numbers.

## New deps (for p4-core)
- `codebot-workflows = { path = "../workflows" }` in `crates/db/Cargo.toml` (commit 363ec01b5c; path dependency, no external crate): p4-core: commit the lock after 363ec01b5c.
- `url = "2.5"` in `crates/db/Cargo.toml` (same version as in Cargo.lock): p4-core: commit the lock after bf5c333797 (I never stage Cargo.lock).
- Earlier, already in the lock: `regex = "1"` in `crates/db`; `serde_json` features `preserve_order`, `float_roundtrip`; `crates/core` depends on `codebot-db`; `crates/catalog` depends on `codebot-db` (lock committed by p4-core in cc5afe4211).
- Validators need no dependency (emoji pattern generated from `emoji-regex` 10.6.0 by a script).

## MCP area (Phase 7, area 1; `crates/db/src/mcp.rs`, `db:mcp.*`, switch `CODEBOT_RUST_DB_MCP`)
- Row-level port of `mcp-server-store.ts`: endpoints `rows`, `row`, `save` (limit, name taken, position, upsert in one Rust transaction; reply `{status: "ok"|"limit"|"nameTaken"}`), `remove`, `setEnabled`, `migrateCatalog` (the pin and bridge tables are sent by TS). TS keeps validation (`normalizeMcpConfig`, `mcpConfigErrors`), decoding with limits (`readServer`), secret registration and logging. In the Rust path the existence check of `save` is read first by TS (`existing`), not inside the same transaction (the TS path reads inside its transaction); the window only matters with a concurrent TS writer of the same row.
- Guard: `mcpGoToRust` (`database/mcp-route.ts`) on top of the generic `areaGoesToRust(rust, core)` and `AreaRust` in `database/area-route.ts`, which every next area uses; wiring `db-mcp.ts`, `db.ts` (`RustDbArea`), `db-startup.ts`, `Areas.mcp` in `endpoints.rs`.
- Tests: scenario `mcp` (TS-recorded; global `crypto.randomUUID` is mocked), `mcp_servers_match_typescript`; `src/main/rust-bridge/db-mcp-routing.test.ts` (a) on equals TS-only copy, (b) inside a save step falls back, no hang, rollback works, (c) off.

## Tests (final run of this batch; all green after the fixture fix)
```
export CARGO_TARGET_DIR=/Users/ibrahimbisen/CodeBot/cargo-target/shared PATH=$HOME/.cargo/bin:$PATH
/Users/ibrahimbisen/CodeBot/Shared/heavy-lock.sh bash /tmp/p4db-full.sh      # builds codebot-main-db, then everything below
  # cargo -p codebot-db -p codebot-core --lib --bins --test registry --test slices --test endpoints --test memory --test parity --test behaviour --test golden:
  #   behaviour 9, endpoints 3, golden 1, memory 8, parity 2, slices 24, routine_errors 2, core lib 3 (+1 ignored), registry 2
  # cargo test -p codebot-catalog: behavior 13, conformance 2
  # vitest (db-*.test.ts incl. db-areas-routing, db-routines-routing, db-mcp-routing, db-slices-parity + codebot-database.test.ts): 14 files pass, 1 skipped, 155 tests pass, 2 skipped (adds db-workflows-routing and db-channels-routing; slices fixture currency test included)
bun scripts/type-checker.ts --noEmit -p tsconfig.node.json ; ... -p tsconfig.rust-bridge.json    # no errors in my files
CODEBOT_DB_WRITE_SLICE_FIXTURES=1 node node_modules/vitest/vitest.mjs run src/main/rust-bridge/db-slices-parity.test.ts    # regenerate fixtures (run twice: the second run must be unchanged)
```

## Workflows area (Phase 7, area 2; switch `CODEBOT_RUST_DB_WORKFLOWS`, `db:workflows.*`)
Split: ROW-LEVEL, like MCP. TS keeps validation of the whole graph (`isWorkflowGraph`, `workflowGraphProblem`, placeholders, schedule/version rules), decoding, ids, the clock and the `nextDueAt` math. Rust stores rows and runs the transactions.
- `crates/db/src/workflows.rs` (commit dd7946a4b1): `summaries, summary, allNodes, allEdges, nodes, edges, nodeKinds, workflowsOfAgent, savedNodes, triggers, revision, nextTriggerDueAt, dueTriggers, advanceTrigger, versions, versionGraph, newestVersion, lastVersionAt, create, rename, setPaused, remove, saveGraph, restore, addRunVersion`. A graph write is a PLAN built by TS (`#plan` in `workflow-store.ts`: nodes, edges, triggers with precomputed `nextDueAt`, strokes JSON); `saveGraph` and `restore` check the revision INSIDE the Rust transaction and answer a conflict status (TS retries `restoreVersion`).
- `crates/db/src/workflow_runs.rs`: run store. A statement catalogue behind `db:workflows.q` with `{op, args}` (about 30 single statements for runs, steps, outputs, receipts), plus `startRun` (idempotency, run number, insert), `addReceipt` (prune + upsert), `addStep` (attempt count, insert). `workflow-run-store.ts` runs the same SQL either through Rust or on the TS connection (`#all/#get/#exec`).
- Batch 3 (GitHub store + composite start): the GitHub store `workflow-github-store.ts` is routed (statement catalogue entries `gh*` behind `db:workflows.q`, plus `ghAddDelivery`, `ghEndWaiting` (update + prune) and `ghAddOffline` (merge or insert per trigger) as transactions). What the `created` callback wrote is now ONE Rust transaction, `db:workflows.startRunWith`: TS builds the writes as `RustWrite {op, input}` lists (`WorkflowStore.runVersionWrite`, `WorkflowRunStore.stepWrite` for each reused step, `receiptWrite`, `WorkflowGitHubStore.runWrite|deliveryWrite|endWaitingWrite`) and `begin()` in `workflows.ts` passes them as the 4th argument of `startRun` next to the unchanged TS callback; Rust runs `startRun` and, only for a new run, each write of `after` through `workflows::call` inside the same transaction. Inside a TS save step (or switch off) the TS callback runs as before. A repeat of an idempotency key now takes NO id (TS path first looks the key up with `runIdByKey`), matching TS.
- Still takes ids up front in the Rust path: `addStep` and the run version of a composite (the id is taken before Rust decides the row exists or the revision is already stored); the stored rows are equal, only the id counter differs (routing tests compare ids by first appearance).
- NOT ported: `workflow-transaction.ts` stays the TS helper (it is the TS save step).
- Guard: `workflowsGoToRust` (`database/workflows-route.ts`, generic `areaGoesToRust`); wiring `db-workflows.ts`, `db.ts`, `db-startup.ts`, `Areas.workflows`.
- Differences: the Rust path of `startRun` takes an id up front even for an idempotent repeat (TS takes it only for a new run); JS whole numbers bind as INTEGER, Rust `num()` mimics this.
- Tests: scenarios `workflow-github` (composite start with GitHub run/delivery and with a webhook receipt, repeat, deliveries, endWaiting, offline merge, actions; test `workflow_github_and_composite_start_match_typescript`), `workflows` (graph saves, versions, restore, triggers, due/advance, real `workflow_trigger_webhooks` routes with WebhookRouteStore calls `routeFind/List/HasWorkflow/RotateWorkflowSecret/SetUrl/ReplaceId`: the earlier gap is closed) and `workflow-runs` (startRun, addStep, addReceipt only; the other run statements are covered by the routing test against a real helper); `workflow_store_matches_typescript`, `workflow_runs_match_typescript`; `db-workflows-routing.test.ts` 9 tests (store, run store, GitHub store + composite start: on equals TS, inside a save step falls back and rolls back, off).

## Remaining and decisions
- Channels (area 3, `crates/db/src/channels.rs`, `db:channels.*`, `channels-route.ts`, `db-channels.ts`): DONE `conversation-read-store.ts` (catalogue statements `readStored|readOfMember|readBaseline|messageExists|orderKey|isAfter|messageBefore|latestMessage|unreadFirst|unreadFirstAfter` plus `saveThreadRead`, the event + cursor upsert in one dispatch; the unread filter text is sent by TS because it is built from contract constants) and `team-chat-store.ts` (catalogue `dm*` plus `sendDirectMessage` and `markDirectRead` as dispatch endpoints). Fixtures `channel-reads`, `team-chat`; routing tests `db-channels-routing.test.ts` (6 tests: on equals TS, inside a save step falls back and rolls back, off). `channel-store.ts` READS done (catalogue `ch*`: `get`, `ids`, `exists`, `messages`, `message`, `task`, `tasks`, `assignments`, `agentAssignments`, `assignment`, `assignmentForDelivery`; fixture `channel-rows` with real rows incl. a deleted message; routing tests (a)(b)(c) compare the decoded results with a TS-only copy for ids, exists, messages, message). REMAINING in `channel-store.ts`: only `rebuild` (stays TS). The other reads and every write are routed since DB-A, see `p4-db-a.md`.
- Mailbox (area 4): `mailbox-store.ts` has no SQL (in-memory state machine, persistence already `mailbox_projection.rs`); the 9 statements of its four sibling files are `db:mailbox.q` behind `CODEBOT_RUST_DB_MAILBOX`. See `p4-db-a.md`.
- Storage usage direct calls stay TS. `threadHasEvent` etc. as before.
- Lifting the guard: not done and not to be done by me. When all 43 stores are ported it needs: (1) every `.connection` user routed or removed so no TS code opens a transaction on `codebot.db`; (2) `THREADS_AREA_PORTED = true` (`threads-route.ts`, `db-threads.ts`) and the same for each area; (3) `DatabaseCore` skips opening the file (`rustOwnsMainDatabase` true), `CodeBotDatabase.connection` replaced by the bridge; (4) delete the TS fallbacks and `*GoToRust` guards, keep fixtures; (5) `db:*` stays out of the Tauri allow-list (p4-core).
- Decided by the user: TS fallbacks stay one more release (policy above); order channels then mailbox.
- p4-core: exclude `db:*` from the Tauri shell allow-list. `crates/core/tests/runtime_wire.rs` did not compile when last checked (not mine). `pricing.rs` duplicates the runtime crate's price list. Fixture compare allows 1e-15 relative error.

## For p4-core
- A bridge test failure with "Unknown method db:..." means a stale or missing `codebot-main-db`. Fix: `export PATH=$HOME/.cargo/bin:$PATH CARGO_TARGET_DIR=/Users/ibrahimbisen/CodeBot/cargo-target/shared` then `/Users/ibrahimbisen/CodeBot/Shared/heavy-lock.sh cargo build -p codebot-db --bin codebot-main-db` BEFORE the vitest db files (`resolveMainDbBinary` reads `$CARGO_TARGET_DIR/debug/codebot-main-db`; the routing tests skip silently when it is missing). Node 24 is required (`PATH=~/.nvm/versions/node/v24.22.2/bin:$PATH`). With a fresh binary every db-*.test.ts passes here (155 tests).
- Deps: `codebot-workflows = { path = "../workflows" }` and `url = "2.5"` in `crates/db/Cargo.toml` (commit the lock after 363ec01b5c and bf5c333797). Phase 7 added no dependency.

## Phase 7 part 2: ordered plan to port the TS stores that use `.connection`
Source: `grep -l "\.connection\b"` over `src` (not tests, not `src/backend/database/`, not renderer or its mocks): 43 files (the coordinator's 44 includes `db-main.ts`, the bridge itself, which stays). Each area gets switch `CODEBOT_RUST_DB_<AREA>` (off by default), the outside-save-step guard (`outsideTsTransaction`), `db:<area>.*` endpoints in `crates/db`, TS-recorded fixtures, routing tests (on / inside a save step / off). Lines in brackets are file size and `.connection` uses.
1. MCP (`MCP`) DONE (c55d303e74): `mcp-server-store.ts` [323, 10]. Reason: the Rust runtime reads MCP server config at every session start, and it is small, so it proves the generic area pattern (switch, guard, `db:mcp.*`) before the big areas.
2. WORKFLOWS (`WORKFLOWS`): `workflows/workflow-store.ts` [672, 25], `workflow-run-store.ts` [711, 31], `workflow-github-store.ts` [457, 18], `workflow-transaction.ts` [6, 1]. Reason: the workflows crate and the runtime execute workflows against these tables; `workflow-transaction` is itself a TS save step, so porting it removes the biggest source of transactions that force fallbacks.
3. CHANNELS (`CHANNELS`): `channel-store.ts` [1348, 41], `team-chat-store.ts` [439, 15], `conversation-read-store.ts` [374, 9], `main/team-api/route-routine-results.ts` [59, 1]. Reason: channel routines and channel delete already live in Rust; the rest of the channel tables complete them, and channel messages are the second hottest write path.
4. MAILBOX (`MAILBOX`): `mailbox-store.ts` [4426, 2], `agent-history-transfer.ts` [228, 1], `provider-history-import.ts` [491, 5], `provider-history-persistence.ts` [146, 2], `slash-commands/claude-session-resume.ts` [218, 1]. Reason: the agent runtime delivers every message through the mailbox; the projection part is already in Rust (`mailbox_projection.rs`), the remaining 2 `.connection` uses are few but the file is huge.
5. AGENT STATE (`AGENTSTATE`): `agent-threads/agent-thread-store.ts` [578, 20], `agent-waits/agent-wait-store.ts` [150, 9], `agent/conversation-runtime.ts` [1143, 2], `agent-memory-store.ts` [422, 9], `memory-store.ts` [334, 4]. Reason: per-agent state the runtime reads on every turn (waits, thread links, memory).
6. PROJECTS (`PROJECTS`): `projects/project-store.ts` [363, 5], `project-chat-queries.ts` [339, 7]. Reason: project folders gate every file tool.
7. ROUTINE EXTRAS (`ROUTINEEXTRAS`): `routine-flows/routine-flow-store.ts` [366, 21], `routine-results/routine-result-store.ts` [295, 15], `routine-results/routine-results.ts` [323, 1], plus the remaining `.connection` calls in `routine-store.ts` [1676, 23] and `webhook-route-store.ts` [274, 10] (these two are routed already; the leftovers are the TS fallbacks and the receipt helpers used inside save steps). Reason: the Rust timer writes routine results; follows the routines work.
8. MESSAGING (`MESSAGING`): `messaging/messaging-store.ts` [481, 25], `messaging-history-store.ts` [299, 12], `messaging-threads.ts` [1077, 7], `messaging-service.ts` [2577, 11], `messaging-tools.ts` [279, 5], `whatsapp/whatsapp-connect.ts` [443, 1], `whatsapp/whatsapp-session.ts` [711, 2], `crm/crm-store.ts` [1380, 1]. Reason: external chat bridges; not needed by the first Rust runtime run.
9. BROWSER (`BROWSER`): `browser-profiles/browser-profile-store.ts` [69, 6], `browser-proxy-store.ts` [173, 12]. Reason: the Rust browser crate needs profile and proxy rows, but only for browser tools.
10. CLIENTS (`CLIENTS`): `acp-client.ts` [5306, 3], `acp-configuration.ts` [871, 5], `muse-client.ts` [1112, 8], `agent/muse-login.ts` [190, 4]. Reason: provider settings tables; small SQL in huge files, last.
11. SHELL (`SHELL`): `main/application-services.ts` [4681, 3], `main/team-webrtc-host-peer.ts` [1359, 1], `codebot-database.ts` [802, 15] (the core class itself: pins, `withTransaction`, `dispatch`). Reason: they only use `.connection` for glue; they go last because they are the callers that open transactions and the lift of the guard depends on them.

## CRM (P4-DB, 2026-12-10): reads and writes routed (way A)
The CRM was listed under MESSAGING (`crm/crm-store.ts`, plus `crm-source-store.ts` and `crm-agent-view.ts`); DB-B left it.
- Switch `CODEBOT_RUST_DB_CRM` (off), `crates/db/src/crm/`. Reads: `db:crm.q` (statement catalogue: the reads of the
  three files and `setState`; statements TS builds from parts are names with parts, e.g. `paymentsPage:open:c:a`) and
  `db:crm.find` (the agent view's customer search, built from parts by `find_sql`, the same text as TS
  `findStatement`). TS: `database/crm-route.ts` (`crmGoesToRust`), `CrmStore.sql` (`areaStatements`) and
  `CrmStore.rust()`, `rust-bridge/db-crm.ts`, `db.ts`, `db-startup.ts`.
- Writes (manager: way A): each TS write transaction is one endpoint that runs the CRM rules whole in Rust:
  `db:crm.apply` (with the proposal decision), `db:crm.propose`, `db:crm.sourceInsert|sourceDelete|sourceApply`
  (`crm/writes.rs`). The rules are CATALOG's Rust port, moved here as the one copy: `crm/store.rs` (+ `propose`,
  ported from TS), `crm/source_store.rs`, `crm/contract.rs`, with their helpers `crm/sql.rs` (`Fail`, `Defect`, the
  `node:sqlite` row rules, `withTransaction`), `crm/js.rs` (JS value rules, `JSON.stringify`, local date) and
  `crm/texts.rs`. No new dependency (ids: `uuid`). `crm/mod.rs` uses the store's `customer_columns`,
  `payment_select`, `source_kind_column` (one SQL text for reads and writes).
  - Input: the TS arguments, `now` (ms, the store's clock) and, in tests only, `ids` (`setCrmRustIds`: a pool the
    route sends, Rust answers `idsUsed`; a call that needs more ids than it got fails). The app sends no ids: Rust makes
    random 32-hex ids like `newCrmId`.
  - Answer `{result}` or `{error: {code, message}}`; TS (`CrmStore.writeOnRust`) throws the same `CrmError` again,
    also a decision's error thrown after its commit; `sourceApply` gives `skips` back (copied into the caller's object).
    A failed call throws and never runs again on TS.
  - The guard holds: inside a TS save step every write stays on TS. With the switch on, the CRM opens no TS
    transaction any more (checked: `crm.ts`, `crm-source.ts`, `agent/crm-tool.ts` have no `.connection` or
    `transaction(`; the left `.db` uses are the TS fallbacks), so it no longer blocks the guard lift.
- app-catalog (TEAM-PROTO, ex CATALOG): `crates/app-catalog/src/crm/{contract,store,source_store}.rs` re-export
  `codebot_db::crm::*`; `store.rs` keeps the channel side (`CrmFail` over `ChannelError`, `missing`, `refused`,
  `channel_error`, `from_db`, the app's `system_clock`, `random_ids`, `new_crm_id`), and `Crm::with_store` turns
  rule failures into channel failures (`from_db`: a defect keeps its message and `ERR_SQLITE_ERROR` code).
  `crm_parity.rs` passes unchanged on the moved rules. `files.rs`, `stripe.rs`, `text.rs` and `crates/core` untouched.
- Tests: `src/main/rust-bridge/db-crm-routing.test.ts`: (a) the reads on Rust equal the TS statements on the same
  file, first with dates visible, then with dates private; all 49 statements of `crm/mod.rs` ran on Rust (every
  name-with-parts variant, cursors included; `agentPayments:l:*:*:plain` cannot run), each `setState` statement
  writes the same row; (b) inside a TS transaction the reads, `setState`, `apply` and `sourceApply` run on TS, no Rust
  call, rollback works; outside, `apply` is one `db:crm.apply`; (c) off; (d) the 18 seed writes plus 30 more (errors, the
  three decisions incl. the two errors thrown after a commit, source insert, delete, three batches) on TS and on Rust:
  same answers, same `CrmError` codes, same rows in all 13 `crm_*` tables, all five endpoints called; (e) a source
  plan that ends today, at local 23:59:30 and 00:00:30: Rust takes the app's local date. Checked negative: a Rust
  clock 1 s off fails (d).
  Recorded parity: `crates/db/tests/slices_a/crm.json`: `crm-reads` (seeded rows, 278 calls) and `crm-writes` (48
  write calls from an empty CRM with their clock, the 58 ids TS took, answers incl. 10 errors and skip counts, then
  all 13 tables), replayed by `slices_a.rs` `crm_reads_match_typescript` and `crm_writes_match_typescript`. The
  fixture's local dates hold in every zone from UTC-12 to UTC+11 (clock 12:00Z). Unit tests in `crm/mod.rs`,
  `crm/js.rs`, `crm/store.rs`, `crm/contract.rs`, `tests/crm_area.rs`.

## Routine errors, schedule hook, concurrent delete (Phase 7 batch 3)
- `codebot_db::routines::INPUT_ERROR` (`"\u{1}input\u{1}"`, same value as `crates/runtime` `INPUT_ERROR`) prefixes bad-input errors: unknown owner kind, `Invalid time value`, a new schedule that does not parse, `This routine no longer exists.`. The TS bridge strips it (`db-sync.ts`, sets `data.reason = "input"`). Stored-data errors stay unmarked (storage failures).
- Schedule hook: `routines.rs` calls `codebot_workflows::{schedule, routines, events, receipts}` only; it has no schedule maths of its own.
- Concurrent delete: found and fixed a race (existence checked outside the write transaction): the check is repeated inside the dispatch transaction. Test `crates/db/tests/routine_errors.rs` (two connections, 5 rounds, one winner, no partial rows, no deadlock). The test seeds a webhook route and receipts and checks that the route and receipts are gone and exactly one revocation row exists.

## Handoff: REV-BD IPC port (2026-12-10 04:45, commit 283ec07c6)
Scope: memories, channel memories, shared tables, routines, attachments, mcpServers (+ `mcp-access-store`), end to end (core channels, db stores, agent-host parts). Browser groups moved to BROWSER-PORT.

Done (compiles, tests in `cargo test -p codebot-core --lib`: all REV-BD tests pass, 138 of 139; the 1 failure is `prefs::tests::remote_requests_and_answers_pass_the_team_api_route_codecs`, not REV-BD):
- `mcpServers` (19) on, no feature gate: `agent_groups::{mcp_access, mcp_inputs, mcp_servers}`, `channels/mcp_servers.rs` (`mcp_access_store(context)`, `ProviderToolRuntimes` over provider-admin). `catalogCommand` is `None`.
- RP-013 remote branches: `agent_groups/remote.rs` (memories 7, channel memories 5, shared tables 2) and `agent_groups/remote_routines.rs` (agent routines 8 incl. run command and remote calendar, channel routines 6; once routines, run places, pause reasons). All 28 names are in `GROUP.remote`. The 14 data names moved from `domain_endpoints::RENDERER_METHODS` into the groups (`channels/agent_memories.rs` builds `AgentGroups`).
- Attachments: `agent_groups/attachments.rs` (10 channels: import, import data, choose, discard draft, stop download, list workspace folder, preview shared/workspace file, release/add preview page; local and remote) and `agent_groups/preview_pages.rs` (`FilePreviewPages`, `channels::agent_attachments::preview_pages(context)` for the `codebot-visual://preview` protocol).
- Parity (`cargo test -p codebot-core --test agent_groups_parity`): steps 1-83 (all calls) match. Step 84 (table dump) differs: `orchestration_command_receipts.result_json` of a saved memory has `agentId` in Rust, not in TS (db crate `memory.rs`, asked of its owner). The harness puts run-time id ties in creation order and corrects `usedBytes` for id length.

Earlier (still true): db `MainDb` lease, the stores `channel_memory.rs` and `agent_tables.rs`, agent-host `memories.rs` (`host.memories()`), app-services `automation_run_command`.

Not committed by me (CORE3 files, also hold other streams' edits): `crates/core/src/lib.rs` (AgentGroups block removed), `domain_endpoints.rs` (14 names out), `crates/core/Cargo.toml` (`codebot-mcp`, `url`, `tokio-util`; dev tokio `test-util`). See integration-health 04:00.

Next, in order:
1. The 4 attachment channels left: `agent:open-attachment`, `agent:open-shared-file`, `agent:open-workspace-file`, `agent:download-attachments` (+ events `agent:attachment-download`, `agent:attachment-import-progress`). `ShellEffects` now has `open_path`, `show_item_in_folder`, `downloads_folder`; still needed: `AgentService::resolve_attachment` (mailbox), a zip writer and `sha2` in core for the remote cache name.
2. `cargo clippy -p codebot-core --tests` (blocked at 04:40 by another stream's error in `channels/local_model_servers/inputs.rs`).
3. agent-host `attachments.rs` forwarding (`prepare_attachments`, ...), the routines host (M3), as in the earlier plan.
4. SRV2's `routineRecords` methods of `AgentService` (integration-health 04:50 of SRV2).

Open requests: integration-health "2026-12-10 04:00 REV-BD" (CORE3 commits and Cargo.lock edge, access store for the host, preview protocol, bytes form, coverage notes).


## Handoff: P4-DB (2026-12-10 06:00; commits cc5ef82de, c923d5945, e9eca14fe, 5c2eb1ad3, cbff509ea)
Done:
- The 4 requests to the db owner (cc5ef82de): `open_with` makes missing folders 0700 and keeps the mode of an existing
  one; `latest_roster_agents` turns lone surrogate escapes into U+FFFD before parsing; the receipts of agent and
  channel memory saves have no owner key (as TS; `tests/memory.rs` `memory_receipts_hold_the_bare_entry_...`);
  `db:channels.markRead` takes the caller's decoded channel as `result` for its receipt (`channel-store.ts` passes it).
  Answers in integration-health, "P4-DB".
- CRM area (c923d5945), see "CRM" above: reads and `setState` behind `CODEBOT_RUST_DB_CRM`; writes stay TS. The routing
  test runs all 49 statements on Rust; the reads are also a recorded fixture (`slices_a/crm.json`).
- Mailbox catalogue: recorded fixture `slices_a/mailbox.json` from `db-mailbox-routing.test.ts`, replayed by
  `slices_a.rs` `mailbox_catalogue_matches_typescript` (all 9 statements, 21 calls).
- The summary at the top of this file is corrected: areas 3 to 9 are done (DB-A, DB-B), CLIENTS has no SQL, SHELL is
  the lift; the CRM writes are the one store part left.
Next, in order:
1. CRM writes: needs the decision in `main-db-plan.md` "CRM writes" (way A asked of CATALOG and the manager). Then:
   CRM rules in `crates/db`, `db:crm.apply|propose|sourceInsert|sourceDelete|sourceApply`, route the
   `CrmStore.transaction` bodies, routing test (b) for a write, a recorded write fixture.
2. Recorded TS fixture for the channel writes (the one area still proven only by the live routing test). Their params
   hold ids and times TS makes inside the call, so they need a capturing `rust` stub: run each store call once with a
   stub that records the `db:channels.*` params and throws, put the `randomUUID` counter and the fake clock back, run
   the TS path for the result (`Recorder.late` in `db-agentstate-parity.test.ts`), replay in `slices_a.rs`.
3. The guard lift (SHELL), after 1.
Open problems:
- My integration-health notes are in the working tree only: the file holds other streams' uncommitted text, so I did not
  commit it.
- Not run by me: `cargo test -p codebot-core --test agent_groups_parity` (step 84 should now match) and the agent-host
  tests that mark the old deviations (`tests/store.rs`, `tests/channel_store.rs`; their overrides should still pass).
- Build hazard: a git worktree of this repo built into a shared `target/slotN` leaves artifacts with the repo's hashes
  and newer mtimes than its uncommitted edits; cargo then serves the worktree's code as fresh. Build a worktree with
  its own `--target-dir`. Details and the slot 3 clean-up in integration-health.
How to run the tests:
- `$OBC/tools/heavy.sh cargo test -p codebot-db --offline` (102 passed, 2 ignored: 101 in one full run plus the
  fixed receipt test re-run alone; the 102 include the 2 tests of MESSAGING's `tests/slices_msg.rs`, not mine) and
  `$OBC/tools/heavy.sh cargo clippy -p codebot-db --all-targets --offline` (clean).
- Copy `target/slotN/debug/codebot-main-db` to `$OBC/data/p4-db/bin/`, then
  `CODEBOT_MAIN_DB_BIN=$OBC/data/p4-db/bin/codebot-main-db $OBC/tools/heavy.sh node node_modules/vitest/vitest.mjs run
  src/main/rust-bridge/db- src/main/rust-bridge/app-catalog-crm.test.ts src/backend/crm-migration.test.ts
  src/backend/agent/turn-start-order.test.ts` (28 files: 27 passed, 1 skipped; 177 tests passed, 2 skipped:
  `db-roundtrip.test.ts` skips by design, it needs a cargo driver). The routing tests skip silently without the
  helper: check the count.
- Fixtures: `CODEBOT_DB_WRITE_SLICE_FIXTURES=1` on `db-crm-routing.test.ts` / `db-mailbox-routing.test.ts` writes
  `crates/db/tests/slices_a/crm.json` / `mailbox.json`; without it the tests check the files are current.
- `tsc --noEmit -p tsconfig.rust-bridge.json` (0 errors) and biome on the changed files (clean).
