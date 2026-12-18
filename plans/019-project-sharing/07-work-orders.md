# 07. Work orders

One order per builder. A builder reads `00-index.md`, `01-design.md`, `02-contracts.md`, then their order and the rows of
`03-connection-map.md` and `06-bug-list.md` that the order names. The builder sees nothing else.

## 1. Order of work

```
Stage 0   WO-0                         coordinator, alone
Stage 1   WO-1                         one builder, alone
Stage 2   WO-2A-1 | WO-2B-1 | WO-3     three builders, side by side
Stage 3   WO-2A-2 | WO-2A-3 | WO-2B-2 | WO-2B-3     four builders, side by side
Stage 4   WO-4                         one builder, alone
Stage 5   WO-5A | WO-5B                two builders, side by side
Stage 6   WO-6                         one builder, alone, then the user's test
```

13 orders. A stage starts when every order of the stage before it is merged into `feature/project-sharing` and its
done-checks pass there.

Orders in one stage own different files (§4). If a builder needs a file that is not in their list, they **stop and
report**. They do not edit it.

## 2. Rules for every builder (copy into each brief)

**Place and branch**

1. All code work is on the SSD, under `/Volumes/WD 4TB/WD 4TB/Open Bot Code Work/`. Never work or build in the
   CloudSync folder.
2. Each side-by-side builder gets **an own git worktree and an own branch**. Yes, this is needed: two builders in one
   worktree see each other's half-made files, and one Rust build would lock the other.
   ```
   cd "/Volumes/WD 4TB/WD 4TB/Open Bot Code Work/project-sharing"
   git worktree add "../ps-<order>" -b feature/project-sharing-<order> feature/project-sharing
   ```
   Example: `../ps-wo-2a-1`, branch `feature/project-sharing-wo-2a-1`.
3. Each worktree has **an own Rust target folder**. Never share one.
   ```
   export CARGO_TARGET_DIR="/Volumes/WD 4TB/WD 4TB/Open Bot Code Work/targets/ps-<order>"
   ```
   **C-TARGET**, run before each cargo command; it must print `ok`:
   ```
   [ "$CARGO_TARGET_DIR" = "/Volumes/WD 4TB/WD 4TB/Open Bot Code Work/targets/$(basename "$(git rev-parse --show-toplevel)")" ] && echo ok
   ```
   (the target folder has the name of the worktree folder).
   The integration worktree uses `targets/project-sharing`. The final check (WO-6) and any release build use a **new,
   empty** folder: `targets/ps-final`.
4. A worktree has no `node_modules`. Install once, through the queue (rule 5).

**The build queue**

5. Run every heavy command through the queue: cargo (build, check, test, clippy), package installs, full type checks,
   E2E scripts.
   ```
   "/Volumes/WD 4TB/WD 4TB/Open Bot Code Work/build.sh" cargo test -p codebot-host --test project_sharing
   "/Volumes/WD 4TB/WD 4TB/Open Bot Code Work/build.sh" /Users/omerbisen/.bun/bin/bun install
   ```
   The queue runs one command at a time, at low priority, with 4 jobs. **Wait your turn. Never go around the queue.**
   Do not set a higher job count.
6. Repo rule (`AGENTS.md`, "Tests"): broad checks (`bun run typecheck`, `bun run format`, the full suites) and E2E
   scripts normally run on GitHub from a branch `test/<name>`. A push needs the user's word. Until the user gives it,
   run the **named** E2E scripts of your order on this computer through the queue, and say in your report which ran
   where.

**Git**

7. Commit on your order's branch only when the coordinator says so. Never push to `main`: a push to `main` of the
   `codebot` remote ships a release. Never use the `origin` remote. No push at all without the user's word.
8. No AI is an author, committer or co-author. No `Co-authored-by` line. The commits are the user's.
9. Do not delete files, drop data or rewrite history. Ask first.

**Code**

10. Read `AGENTS.md` and the `AGENTS.md` of each folder that you edit before the first edit.
11. No comments in code. UI text only from `@codebot/i18n` keys, English only. No secret, token, member name or chat
    text in a log line.
12. Tests first: write the tests of your order, see them **fail**, then write the code. Put the failing output in your
    report.
13. Do not add a migration. Do not change the meaning of a released route, event or capability.
14. Do not invent a name. Names come from `02-contracts.md`. If a name does not fit the code, stop and report.
15. A row of `03-connection-map.md` marked S or U is not a fact. Open the lines first. If they differ, stop and report.
16. Do not touch the running app, its data folder, or the release scripts.

**Report** (the shape of `CLAUDE.md`): Done (with files), Not done (with reason), tests run with their output, facts
found that differ from the plan.

## 3. Commands

| What | Command (always behind `build.sh`) |
|---|---|
| Install | `/Users/omerbisen/.bun/bin/bun install` |
| One E2E script | `bun run test:project-sharing` (name added by WO-2A-1), `bun run test:project-sharing-canary` (WO-2A-2), `bun run test:project-sharing-tools` and `bun run test:project-sharing-ui` (WO-4). Before WO-4 the tools script has no name: run `bun scripts/project-sharing-tools-e2e.ts`. |
| Existing checks that must stay green | `bun run test:projects`, `bun run test:team-api-routes`, `bun run test:team-legacy-clients`, `bun run test:team-protocol-v10`, `bun run test:team-protocol-decoders`, `bun run test:team-webrtc-wire-parity` |
| Rust contracts | `bun run check:rust-contracts` |
| Rust, one crate | `cargo test -p <crate> --test <name>` ; `cargo clippy -p <crate>` |
| Lint of changed files | `bunx biome check <files>` |

U: the exact cargo package names (`codebot-host`, `codebot-host-admin`, `codebot-team`, …). The builder reads the
`name` in each `crates/<x>/Cargo.toml`.

## 4. File ownership

"Owns" = may edit. Nobody else in the same stage edits these files.

| Order | Owns |
|---|---|
| WO-1 | `packages/contracts/**`, `packages/i18n/src/messages/en/project.ts`, `en/error/project.ts`, `crates/team/data/*.json`, `crates/team/src/{capabilities,audit,events}.rs` and their tests, `crates/contracts/src/generated.rs`, `crates/core/src/channels/projects.rs` (the `GROUP` lists only), `src/preload/index.ts`, `src/preload/project-decoding.ts` (+ test), `src/renderer/src/preview/mock-codebot.ts`, `mock-projects.ts`, `src/main/ipc/project-handlers.ts`, `src/main/ipc/project-inputs.ts`, `src/main/team-api-server.ts` (**one line**: the served test), `scripts/fixtures/project-sharing-cases.json`, `scripts/fixtures/project-sharing-decisions.json`, `docs/rust-migration/status/tauri-ipc.md`; by the coordinator's word (2026-12-17) the type fixes in `src/main/host-service.ts`, `src/main/remote-server-event-stream.ts`, `src/main/team-webrtc-client-transport.ts`, `packages/team-client/src/remote-peer.ts`, `packages/ui/src/features/servers/ServerAuditLog.tsx` |
| WO-2A-1 | new `src/main/project-share-store.ts`, new `src/main/project-share-access.ts`, `src/main/team-api/route-projects.ts`, `route-explorer.ts`, `dependencies.ts`, `route-team.ts`, `src/main/application-services.ts`, `src/main/team-api-server.ts`, `src/main/team-api/unserved-capabilities.ts`, `src/backend/projects/project-service.ts`, `project-chat-queries.ts`, new `scripts/project-sharing-e2e.ts`, `scripts/folder-lock-confinement-e2e.ts` (T-SESSION), `src/backend/projects/project-operations.ts`, `src/main/host-service.ts` (read `remoteControlAccess` only), `scripts/ci-e2e-suites.ts`, `package.json` (script names only), `scripts/projects-e2e.ts` (the T-CAP step of WO-1: it then expects the capability) |
| WO-2B-1 | new `crates/host-admin/src/project_shares.rs` (+ `lib.rs`, tests), `crates/host/src/api_routes/projects.rs`, `crates/host/src/ports.rs`, `crates/host/src/api_events.rs`, `crates/host/src/api_routes/mod.rs` (`served_capabilities` only), `crates/core/src/channels/projects.rs` (handlers), `crates/core/src/channels/host/team_routes.rs`, `crates/core/src/channels/host_admin.rs`, `crates/workflow-app/src/projects/**`, `crates/team-webrtc/src/{caps,host_peer}.rs`, `crates/servers/src/{webrtc,events}.rs`, new `crates/host/tests/project_sharing.rs`, `crates/host/tests/events.rs`, new `crates/agent-host/tests/lock_session_files.rs` (T-SESSION), `crates/core/src/channels/host/capability_guard.rs`, `crates/tauri-shell/src/contract/table.rs` and `docs/rust-migration/status/tauri-ipc.md` (both made by `ipc-coverage.ts --write`) |
| WO-3 | `src/renderer/src/features/projects/**`, `src/renderer/src/features/sidebar/**`, `src/renderer/src/features/conversation/**` (S-9, S-10, S-12 only), the file of `ServerAuditSection.tsx` (audit rows; the builder finds its folder), `packages/ui/src/**`, `src/renderer/src/preview/mock-projects.ts` and `mock-codebot.ts` (from stage 2 on), `src/renderer/src/features/web-client/web-runtime.ts`, `packages/i18n/src/messages/en/project.ts`, Storybook stories of these |
| WO-2A-2 | new `src/main/team-api/scope-gate.ts`, `src/main/team-api-server.ts`, `src/main/team-api/request-context.ts`, `route-files.ts`, `route-replies.ts`, `route-message-pins.ts`, `route-thread-message-search.ts`, `route-conversation-files.ts`, `route-storage.ts`, `route-agents.ts`, `route-agent-*.ts`, `route-browser.ts`, `route-pending-*.ts`, `route-phone-feedback.ts`, `src/main/push-notifications.ts`, `src/main/live-activity-push.ts`, new `scripts/project-sharing-canary-e2e.ts`, `scripts/ci-e2e-suites.ts`, `package.json` (script name only) |
| WO-2A-3 | `src/main/application-services.ts` (the port of step 5 only), new `scripts/project-sharing-tools-e2e.ts`, `src/backend/agent/codebot-tool-router.ts`, `src/backend/agent/agent-memories.ts` (read only; no edit expected), `src/backend/agent-tasks/agent-tasks.ts`, `src/backend/mailbox-store.ts` (the in-memory audience record only), the turn requester code that the router reads |
| WO-2B-2 | new `crates/host/src/api_routes/scope_gate.rs`, `crates/host/src/api_routes/{mod,agent_view,agents,threads,chat_more,chat_extras,browser,markers,message_cut,member_prefs,hidden_view}.rs`, `crates/host/src/api_events.rs`, `crates/host/src/ports.rs`, `crates/core/src/channels/host/team_api_routes.rs`, `crates/core/src/channels/host/team_routes.rs` (`AppAgents`: the scope port), `crates/agent-host/src/push_notifications.rs`, `crates/agent-host/src/live_activity/**`, `crates/host/tests/project_sharing.rs`, new `crates/host/tests/project_sharing_canary.rs` |
| WO-2B-3 | `crates/agent-host/src/tools/**`, `crates/agent-host/src/mailbox/**` (the in-memory audience record only), the file of the thread report (named before editing), `crates/runtime/src/thread_registry.rs`, `crates/agent-host/tests/tools_router.rs`, and the one file where the tool environment is made (U; the builder names it before editing; it must not be a file of WO-2B-2) |
| WO-4 | `src/main/remote-attachment-cache.ts` (call site only), `src/main/remote-server-manager.ts`, `src/main/remote-server-event-stream.ts`, `src/main/team-webrtc-client-transport.ts`, `src/main/renderer-forwarders.ts`, `src/main/ipc/project-handlers.ts`, new `scripts/project-sharing-ui-e2e.ts`, `scripts/ci-e2e-suites.ts`, `package.json` (script name only) |
| WO-5A | `src/main/project-share-access.ts` (the access-end part), the TS agent service file that interrupts turns and the mailbox store (the builder names them in the report before editing), `scripts/project-sharing-e2e.ts` |
| WO-5B | `crates/host-admin/src/project_shares.rs` (the access-end part), the Rust turn and queue code (named in the report before editing), `crates/host/tests/project_sharing.rs` |
| WO-6 | `docs/**`, `changelog.d/project-sharing.md`, `plans/README.md`, `plans/019-project-sharing/**` |

Files that two orders of **different** stages edit (allowed, they are not concurrent): `src/main/team-api-server.ts`
(WO-1, WO-2A-1, WO-2A-2), `crates/host/src/api_events.rs`, `ports.rs`, `mod.rs` (WO-2B-1, WO-2B-2),
`scripts/ci-e2e-suites.ts` and `package.json` (WO-2A-1, WO-2A-2, WO-4), `project-handlers.ts` (WO-1, WO-4),
`crates/core/src/channels/host/team_routes.rs` (WO-2B-1, WO-2B-2), `scripts/project-sharing-e2e.ts` (WO-2A-1, WO-2A-2,
WO-5A), `crates/host/tests/project_sharing.rs` (WO-2B-1, WO-2B-2, WO-5B).

Stage 3 check: WO-2A-2 owns the TS route layer and push; WO-2A-3 owns `src/backend/agent/**`. WO-2B-2 owns
`crates/host/**` and push; WO-2B-3 owns `crates/agent-host/src/tools/**` and `crates/runtime`. No overlap.
WO-2A-3 and WO-2B-3 need "the scope of a member for an agent"; they call `effectiveAccess` / `effective_access` from
stage 2 and do not edit it.

---

## WO-0. Bring the base up to date (coordinator)

**Why**: the feature edits files that 6 fix branches edit. A release agent merges those branches into `main` in
batches, with the user's approval for those pushes. Project sharing itself is not pushed without the user's word.

| Branch | Files that this plan also edits (as seen on 2026-12-16; go by the worktree's files when WO-0 runs) |
|---|---|
| `fix/project-list-live-sync` | `crates/host/src/api_events.rs`, `crates/servers/src/{events,webrtc}.rs`, `projects-context.tsx` |
| `fix/thread-view` | `crates/host/src/api_events.rs`, `api_routes/{markers,threads}.rs` |
| `fix/joined-server-subagents` | `api_events.rs`, `crates/team-webrtc/src/{caps,host_peer}.rs`, capability registry, `current.ts` |
| `fix/side-panel-options` | `server-capabilities.ts`, `scripts/ci-e2e-suites.ts`, `docs/codebot/server-mode.md` |
| `fix/member-access-checks` | The fixes of 5 access gaps of today: the phone-feedback approval route, the attachment routes, `browser/tab-profiles`, `browser/open`, typing. It edits `crates/host/src/api_routes/{agents,chat_more,browser}.rs`, `api_events.rs`, `src/main/team-api/route-files.ts` (expected; go by its worktree). |
| `fix/server-folder-create` | `server-capabilities.ts`, `sidebar-folders-v1.ts`, `WebWorkspace.tsx`, `docs/architecture/agents.md`, and what its worktree shows then |

Steps:

1. Wait for the release that holds the 6 branches. Do not merge them yourself.
2. In the integration worktree: `git fetch codebot`, then `git merge codebot/main` into `feature/project-sharing`.
   Do not push.
3. Check the plan against the changed files: `git diff --stat caf04a496 codebot/main -- crates/host/src/api_routes
   crates/host/src/api_events.rs crates/team-webrtc crates/servers src/main/team-api src/main/team-api-server.ts
   packages/contracts/src/team-protocol src/renderer/src/features/projects`. For each changed file, open the
   functions that `03-connection-map.md` names (the plan names functions, not lines) and confirm that they still do
   what the row says. Write differences into the briefs.
4. Check that `fix/member-access-checks` is in `main`. If it is not, tell the user before stage 2. Then read how it
   closed the attachment routes: if it added an owner lookup, WO-2A-2 and WO-2B-2 use that function for the rule
   `resolve` `attachment` and do not write a second one.

Done: `codebot/main` is an ancestor of the branch; `git status` clean; step 3 has a written result.

**Result (2026-12-17):** `codebot/main` at `525aaa469` is merged (fast-forward). All 6 branches are in it. The written
result is `03-connection-map.md` §15; the builders of stage 2 and 3 read it first. The third batch
(`release/batch-3`) is read and is in §15. It is merged too (`bc7f61f51`, v0.80.326).

WO-1 can start on `caf04a496` if the user wants (it owns files that only `fix/joined-server-subagents` and
`fix/server-folder-create` touch: `current.ts`, the registry JSON). Stage 2 must not start before the merge.

---

## WO-1. Contracts (alone)

**Rows**: CP-159, 160, 164. **Goal**: every name of `02-contracts.md` exists and decodes. No behaviour yet. The capability is **not** advertised.

Tests first (must fail first):

- T-IPC: `src/preload/project-decoding.test.ts` cases: summary with valid `sharing`; without `sharing`; with a wrong
  `sharing` (refused); with an unknown extra field (accepted).
- `bun run test:team-protocol-decoders`: add a case for `project-sharing-changed` and for the 4 routes.
- T-RULES-EQ in Rust: `crates/team/tests/project_sharing_scope.rs` reads both files and compares bytes.
- T-CAP (first half): on the TS host `GET /v1/compatibility` (or where capabilities are listed; the builder reads
  `team-api-server.ts:3170-3200`) does not list `project-sharing-v1`.

Steps:

1. `packages/contracts/src/ipc-projects.ts`: the types, guards and parsers of `02-contracts.md` §2.
   Add the **new** interface `ProjectSharingOperations` there. Do **not** add methods to `ProjectOperations`:
   `ProjectService` (`src/backend/projects/project-service.ts`) implements it and belongs to WO-2A-1; the build
   would break.
2. New `packages/contracts/src/team-protocol/project-sharing-v1.ts`: capability constant, 4 routes, codecs, the event
   decoder. Follow `projects-v1.ts`.
3. `current.ts`: append the registry entry at the **end**. `optional-routes.ts`: `CODECS`. `optional-events.ts`: the
   union and the `??` chain.
4. `ipc-server-audit.ts`, `team-protocol/server-audit-v1.ts` (`KNOWN_CHANGES`), `crates/team/src/audit.rs`: 6 kinds.
5. `crates/team/data/capability-registry.json`: the entry at the end. `crates/team/src/events.rs`: decode the new
   event in the same decoder that knows the project events (so B-02 cannot happen later).
6. `src/main/team-api-server.ts`, served test: add the line for `project-sharing-v1` (`02-contracts.md` §1). This is
   the only edit of this file in WO-1. Bug B-05.
7. Write `project-sharing-scope.json` in both places from tables R2 and E1 of `03-connection-map.md`. For each row
   marked U, leave the row **out** (closed) and list it in the report.
8. Copy `plans/019-project-sharing/fixtures/project-sharing-cases.json` unchanged to
   `scripts/fixtures/project-sharing-cases.json` (25920 rows in a compact form, 29 KB; do not edit it; do not port `make-cases.py`).
   **The case file is test data only.** Only the tests read it (T-CASES on both hosts). No app code imports or
   embeds it. The Rust test reads it from disk at run time (`std::fs::read_to_string` with `CARGO_MANIFEST_DIR`),
   never with `include_str!` in a library crate. **It never ships** (checked by the planner at `caf04a496`):
   `electron-builder.yml` `files` holds only `out/**/*`, `package.json`, `LICENSE`, `NOTICE`; its one `scripts`
   entry is `extraResources` `scripts/hosting` for Linux; no `crates/tauri-shell/tauri*.json` names `scripts`. Do
   not put the fixture under `resources/`, `src/` or `scripts/hosting/`. Done-check: `grep -n scripts
   electron-builder.yml crates/tauri-shell/tauri*.json` shows only the `scripts/hosting` entry.
   Add the key `"other"` with the 4 cases and the save cases of `02-contracts.md` §8, by hand. Write `scripts/fixtures/project-sharing-decisions.json`: one decision word for every route string of
   searches R1a and R1b, from `03-connection-map.md` R2 and R2.4, and the send functions of §7.2.
9. `ipc-endpoints.ts`: the 4 requests and the event. Then all mirrors of `02-contracts.md` §9: preload, decoders,
   mock (a real in-memory list), Electron handlers, the event name in the Tauri `GROUP` (not the 4 requests: row
   CP-162). The Electron handlers take an optional
   `projectSharing?: ProjectSharingOperations`; when it is absent (until WO-2A-1 and WO-4) they answer
   `error.project.serverTooOld`. No client calls them, because no host advertises.
10. `packages/i18n`: every key of `05-screens.md` and `02-contracts.md` §10.
11. `bun run gen:rust-contracts`; `bun crates/tauri-shell/tools/ipc-coverage.ts --write`.

Do not touch: any route handler, any store, the renderer features.

Done-checks: the tests above pass; `bun run check:rust-contracts` passes; `bun run test:team-legacy-clients` and
`test:team-protocol-v10` pass; `bunx biome check` on the changed files; `cargo test -p <team crate>`; T-RULES-EQ
passes; neither host advertises the capability.

---

## WO-2A-1. TS host: store, level, project routes

**Rows**: CP-001, 002, 005 to 009 (006: no change; 008, 009: the lookups, read only), 012, 026, 027, 029, 033 to 062, 140, 141, 210. **Bugs**: B-05, B-11, B-14, B-16, B-19 to B-21, B-27,
B-29 to B-34, B-40.

Tests first: `scripts/project-sharing-e2e.ts` with T-CASES, T-CAP, T-OLD, T-EV (project list part), T-PERM, T-NOROOT,
T-EXPL, T-SHARE, T-TRUST, T-STALE, T-LEAVE, T-START, T-REMOTE. Add `test:project-sharing` to `package.json` and the script to
`scripts/ci-e2e-suites.ts`.

Steps:

0. T-SESSION, TS part (`06-bug-list.md` §3), first.
1. `src/main/project-share-store.ts`: the file of `02-contracts.md` §5. Copy the write pattern of
   `agent-access-store.ts` (semaphore, temporary file, rename). Methods: `get`, `set` (with `hiddenStarted`), `leave`, `addStarted`
   (records a task id in the started record of a person; **never makes or changes an entry**; keeps the revision;
   refuses the 2001st), `removeMember`, `removeProject`, `prune`. A file that does not decode: the rule of `02-contracts.md` §5
   "Read failure", and **no write** until a `set`.
2. `src/main/application-services.ts` (`:1709`): make the store next to the agent access store; pass it to the Team API
   as `projectShares` (`dependencies.ts:689-702`).
3. `src/main/project-share-access.ts`: the index (`agentId → projectId`, `projectId → { ownerId, archived }`), built
   before the Team API listens and after each project change; `effectiveAccess` is the rule table of
   `01-design.md` §3: 11 rows, first match decides. Write it as one function with the rows in that order. First
   work out the **deciding entry** (own entry, else Everyone entry, else none) in one small function; rows 7 to 11
   read only that entry. Never take a level from one entry and chats from the other.
   Row 11 adds the person's started chats that are not hidden; nothing else reads the started record. It must
   pass all 25920 rows of the case file before any route uses it.
4. `team-api-server.ts` `agentLevel` (`:2836-2870`): use `effectiveAccess`. A client without the capability and a
   `scoped` result: `none`. In this order, a `scoped` member with the capability gets level `none` too (**the scope
   gate does not exist yet; stage 3 opens it**). Write this as one clearly named constant that WO-2A-2 removes.
5. `route-projects.ts`, `route-explorer.ts`: `sharing/set` refuses a save over a limit with `projectShareLimitPassed` and the key of `PROJECT_SHARE_LIMIT_ERRORS` (`02-contracts.md` §3, limits). `can(project, need)`; the table of `02-contracts.md` §3; the member root
   check only for `create` and folders; the 4 new routes; the trust gate; audit.
6. `project-service.ts` / `project-chat-queries.ts`: the chat page (`sharing/chats`) and "chats in scope" for list, get,
   search, activity. Filter before paging.
7. `route-team.ts:62-65`: after `store.removeMember`, call `projectShares.removeMember`.
8. Events: `#sendProjectEvent` (`:1036-1046`) sends each member their complete list; `project-sharing-changed`;
   `eventCapability`; `agents-changed` and `agent-access-changed` after a share change.
9. Local server: a class that implements `ProjectSharingOperations` with the local owner as actor; pass it to the
   Electron handlers (`application-services.ts`).
10. `exposure`: `otherAccess` (with `highest`) from the agent access store; `remoteScreenAllMembers` from
    `HostService.remoteControlAccess()`.

Do not touch: `scope-gate`, route files of agents and chats, push, `src/backend/agent/**`, the renderer.

Done-checks: the tests pass; `test:projects`, `test:team-api-routes`, `test:team-legacy-clients`,
`test:team-protocol-v10` pass; with a `picked` share the sharee sees the project and the agents **not yet** (stated in
the report); with an `all` share everything works end to end on the TS host.

---

**Result (WO-2A-1, TS host, 2026-12-17):** built in `feature/project-sharing`. Differences from the plan, and what is left:

- The wire input of `sharing/get` and `sharing/leave` is `{ projectId }` (as `02-contracts.md` §3 says). The older project routes send the id alone. The host reads both.
- `ProjectOperations` got `chatRefs(projectId)` and an optional `readable` filter on `listChats` and `searchChats` (the service filters before it pages; no new SQL, because the Rust SQL catalogue `db:projects.q` has fixed op names). The plan did not name them.
- `ProjectSharingHost` (stateful: index, scope, chat page, audit, events) is in `project-share-access.ts`; the plan listed only the pure part there.
- `HostService` got one pass-through option (`projectShares`) and calls `removeMember` of the share store in `#forgetMemberRoles`.
- Tests that open `node:sqlite` need Node 24 or newer (`/opt/homebrew/bin/node` is 26 on this Mac; the nvm Node is 20).
- `bun run test:team-legacy-clients` fails at step "v1 agents: the released `bot` vocabulary" on the branch base too (checked with the old `team-api-server.ts`); it is not caused by this work.
- Not done in WO-2A-1: step 0 (T-SESSION), the T-CASES run through the real routes (1152 rows), `scripts/project-sharing-e2e.ts` as a separate script (the share flow is in `scripts/projects-e2e.ts` and in `route-projects-sharing.test.ts`), the script names in `package.json` and `ci-e2e-suites.ts`.

## WO-2B-1. Rust host: store, level, project routes

**Rows**: CP-003, 004, 013 (level part), 015, 018, 019, 025, 028, 030, 031, 033 to 061, 063, 140, 141, 162, 163, 168, 210.
**Bugs**: B-01 to B-04, B-11, B-14, B-16, B-18 to B-21, B-27, B-29 to B-34, B-40. **First**: T-SESSION (`06-bug-list.md` §3).

Tests first: `crates/host-admin/tests/project_shares.rs` (T-CASES from the shared JSON file),
`crates/host/tests/project_sharing.rs` (T-CAP, T-OLD, T-EV, T-PERM, T-NOROOT, T-EXPL, T-SHARE, T-TRUST, T-STALE,
T-LEAVE, T-START, T-REMOTE, T-OWNER-CACHE), `crates/host/tests/events.rs` (T-ENCODE), T-WEBRTC host and client side.

Steps: the same steps as WO-2A-1, in Rust:

0. T-SESSION, Rust part, first.
1. `crates/host-admin/src/project_shares.rs`: store. 2. Made in `lib.rs:252` next to `AgentAccessStore`; reachable
   through `MemberStores::project_shares()` (`ports.rs:364`). 3. Index and `effective_access`: **the same wording as WO-2A-1 step 3** (the rule table of `01-design.md` §3, 11 rows in
   order; one small function for the deciding entry: own entry, else Everyone entry, else none; rows 7 to 11 read
   only that entry; row 11 adds the person's started chats that are not hidden and nothing else reads the started
   record; all 25920 rows pass before any route uses it). Store: the same methods as WO-2A-1 step 1, with
   `add_started` (never makes or changes an entry; keeps the revision). 4. `AppAgents`
   (`team_routes.rs:65-104`) answers the level; same interim rule for `scoped` as WO-2A-1 step 4.
5. `projects.rs`: the 3 limits of `02-contracts.md` §3 with the same numbers and error keys; `can`; the table; root check; 4 routes; trust gate (`lock_enforced` in `crates/workspace-app/src/agent_folders.rs`); audit. 6. Chat page and scope
   queries in `crates/workflow-app/src/projects/{queries,service,store}.rs`.
7. `served_capabilities` (`mod.rs:443-445`) and `projects::CAPABILITIES` (`projects.rs:30`).
8. `encode_for` (`api_events.rs:151-179`), `crates/team-webrtc/src/{caps,host_peer}.rs`, `crates/servers/src/webrtc.rs`:
   the new event passes on WebSocket and WebRTC, host and client.
9. `send_project_event` (`projects.rs:446-506`): complete list per member; drop the `project_owners` cache at each
   share change; `agents-changed` after a share change. `host_admin.rs:255`: `remove_member` also in the share store.
   `crates/core/src/channels/projects.rs` handlers **and the 4 names in `GROUP.requests` and `GROUP.remote`** (row
   CP-162), then `ipc-coverage.ts --write`; `remote.rs` `route()` rows.
10. `exposure`: `otherAccess` from the agent access store; `remoteScreenAllMembers` from the setting that
    `allows_role` in `crates/host/src/remote_screen.rs` reads.

Do not touch: `agent_view.rs`, `agents.rs`, `threads.rs`, `chat_*.rs`, push, tools, any TS file.

Done-checks: `cargo test` of the 4 test files; `cargo clippy` on the edited crates; T-CASES passes on **the same JSON
file** as the TS host; the report holds the T-SESSION table.

---

## WO-3. Desktop UI

**Rows**: CP-170 to CP-183, CP-201, `03-connection-map.md` §14. **Bugs**: B-06, B-07, B-28, B-37 to B-39, B-47, B-48. **Screens**: all of `05-screens.md`, with the request table S-14.

Works against the port and the mock of WO-1. Needs no host order.

Tests first: Storybook stories for S-1 to S-12 in each state (visual only, no `play`). The E2E for the UI is WO-4.

Steps:

1. `projects-port.ts`, `projects-port-temporary.ts`: the 4 methods and the event.
2. Read each `kind === "local"` line (search C0) and each reader of `ownerId` in the owned folders. List in the report
   any that decides a project action. Replace those with the capability and `sharing.myLevel`.
3. `projects-context.tsx`: `sharing` in the state; `refreshProjects` on `sharingChanged` and after a reconnect (keep
   what `fix/project-list-live-sync` added; do not add a second reload path).
4. `ProjectSettingsDialog.tsx`: tab People (S-1), S-2, S-3, S-4, S-5. For a `manage` sharee only general and agents.
5. Sidebar and project list: the marks of S-7; the sharee's menu; S-11.
6. Conversation view: S-9, S-10 (new state), S-12, S-8, and every row of S-14: add `scopedAgent` and `chatOpen`
   in one module and use them at each call site of the table.
7. ~~S-6 line in the move dialog.~~ Not built: there is no move dialog (see `05-screens.md` S-6).
8. Audit page: the 6 rows of S-13.
9. Web client (`web-runtime.ts`): only if S-9 is handled there too, send the capability. Else do nothing and say so.

Do not touch: `src/main/**`, `packages/contracts/**`, `packages/i18n/**` (a missing or wrong text: stop and report),
any Rust file.

Done-checks: every state of `05-screens.md` has a story; keyboard path of S-3 works by hand; `bun run check:ui`
(U: exact name; read `package.json`) on the changed files; `grep -n 'kind === "local"' <changed files>` shows no new
line.

---

## WO-2A-2. TS host: the scope gate, events, push

**Rows**: CP-010, 012, 020, 022, 023, 032, 064 to 127 (TS column), 128 to 139, 142 to 145, 190 to 199, 211 to 229, 235. **Bugs**: B-08 to B-13, B-15,
B-17, B-24, B-27, B-42, B-43, B-51, B-52, B-57. 

Tests first: `scripts/project-sharing-canary-e2e.ts` with T-CANARY, T-DIFF, T-LOG, T-COMPLETE-R, T-COMPLETE-E, T-GATE; and in
`project-sharing-e2e.ts`: T-EV, T-EV-CACHE, T-PUSH, T-FALLBACK, T-APPROVE.

Steps:

1. Do **not** change the `manage` fallback (`01-design.md` §9). Make sure the project part and the scoped set
   do not depend on it: with no share store there is no project level.
2. `scope-gate.ts`: load the rule file; `request()`, `response filters`, `event()`, `push()`.
3. `hiddenAgentIds(protocol, capabilities, member)`: add the member's scoped agents to the set, except the agent that
   the request's rule row names (`01-design.md` §4.1). Every handler, the response walk and the event filter
   then close by themselves. On a rule row run the chat check; it fails with 404 `error.project.chatNotShared`.
   Keep the body scan as a second net: a JSON string of the body equal to a scoped agent id, on a route with no row,
   answers 404 `error.team.agentNotFound`.
4. The lookups of `02-contracts.md` §7, with the chats added to the existing function `attachmentOwners`. A lookup that does not exist: remove the row from **both** rule files
   and tell the coordinator, so that WO-2B-2 sees the same file.
5. Rule `resolve` for attachments (CP-119 to CP-121): this also closes the gap for hidden agents.
6. Response filters: `threadRefsInScope` (the card and the report of a thread that the person cannot read lose title
   and text; `01-design.md` §4.5; test T-TOOLS 11 runs on the merged stage-3 branch), `agentSummaries`, `tasksInScope`, `readsInScope`, `requestsInScope`, `pinsInScope`,
   `searchInScope`, `dropScopedAgents`, `runtimeInScope`.
7. Event filter in the broadcast; add the scope key to the encode cache key. Look the rule up first; `prefs` events
   and the 17 prefs routes get today's hidden set without scoped agents. `runtime-snapshot`: put `runtimeInScope`
   into **both** encode places (`#sendRuntimeSnapshot` and the completion snapshot in the broadcast loop), and make
   a share change send a new snapshot as `agentAccessChanged()` does (CP-224 lists the 6 triggers). The `request`
   rule: the in-memory map `requestId -> threadId` (`01-design.md` §4.3). `error` with no agent id: dropped for a
   member with a scoped agent.
8. Push and Live Activity (CP-142 to CP-145).
9. Remove the interim constant of WO-2A-1 step 4: a scoped member with the capability now gets the real level.

Do not touch: `route-projects.ts`, the stores, `src/backend/agent/**`, the renderer.

Done-checks: T-CANARY report has "canary found: no" on every line for Ben, "yes" for Olga, and "open word found: yes"
for Ben on every `rule` route; T-DIFF has no difference; all named tests pass; the
existing 4 Team API suites pass.

---

## WO-2A-3. TS host: the agent's tools

**Rows**: CP-149, 151 to 158, 202, 230 to 232, 234. **Bugs**: B-25, B-26, B-54, B-55, B-56.

Tests first: T-TOOLS (all 11 cases) and the agent-started part of T-START, in the new file
`scripts/project-sharing-tools-e2e.ts`. Do not edit `scripts/project-sharing-e2e.ts`, `package.json` or
`ci-e2e-suites.ts` in this stage (WO-2A-2 owns them); WO-4 adds the script name.

Read `01-design.md` §4.5 first. It is the whole rule.

Steps:

1. The port `SharingAudiencePort` (`02-contracts.md` §7). The router and the task code are backend code and must not
   import `src/main`. Build the port where the router is made (`src/main/application-services.ts`; this order owns
   that file in stage 3) from `effectiveAccess` and the share store of stage 2. No port: lists are empty, `canRead`
   is true.
2. The carried audience: an in-memory map in `MailboxStore` (`messageId -> member ids`), written in `enqueue` for
   every message whose sender is an agent (an empty list too), dropped when the message has no open delivery. Do
   **not** add a field to the stored message or to a persisted mailbox event.
3. One function `audience(agentId, threadId, turnId)` in the router: `readersOf` of the chat ∪ `#memberRequesters` ∪
   the carried audience of each delivery of the turn (`findDeliveriesByTurn`). A delivery of an agent-sent message
   with no record: add `limitedMembers(agentId)`. Keep only plain members.
4. Pass the audience of the calling turn into every enqueue that the turn causes: `send_message` in the router and the
   places in `agent-tasks.ts` that pass `requesterIds` today (`start_task`, `message_task`, the release of held
   requests, the report). The last two have no calling tool call: pass the audience of the thread's ended turn, or,
   when the host does not have it any more (after a restart), the readers of the thread ∪ `limitedMembers(agentId)`.
5. History tools (`history_search`, `history_read`, the thread list of the same branch in `handle`): keep only chats
   that every audience member `canRead`; when something was left out, add the line of §4.5 to the answer.
6. `#reachableAgents` gets the audience: an agent other than the sender stays only when every audience member
   `canRead` its main chat. Its 2 callers (`list_agents`, `send_message`) pass the audience. The refusal of
   `send_message` adds the line of §4.5.
7. `message_task`: refuse a thread that an audience member cannot read, as "unknown thread".
8. `start_task`: after the thread exists, `addStarted(agentId, members, new task id)` with only the members who sent
   a message of the calling turn in that chat (`senderMember` of a user delivery from `findDeliveriesByTurn`; not
   the `requesterIds` of an agent message) and whose scope on the agent is `scoped`. A turn from the owner, a
   routine or an agent message passes an empty list. It changes no entry.
9. The report: before the enqueue with `taskReportText`, ask `readersOf(agentId, parent chat)`; when one of them
   cannot read the thread, send the fixed text of §4.5 in place of the turn answer.
10. A subagent call needs no code: `#asSubagentParent` runs before all of this. Test case 9 proves it.
11. Memories, files, images, `list_projects`: **no filter** (decided; `01-design.md` §6.2, §6.4). Do not add one.

Do not touch: any other file of `src/main/**`.

Stage note: in this stage's worktree a scoped sharee still has level `none` (the interim constant of WO-2A-1 step 4
is removed by WO-2A-2), but the **scope** is already right, and the port reads the scope. So the builder runs T-TOOLS
with the owner's turn, the routine turn and the steered turn in a picked chat; the audience comes from the readers of
the chat, so this is the same code path. The case "the sharee's own turn" is in the
script but is skipped while the constant exists; the coordinator runs the full script on the merged stage-3 branch
before stage 4. The same holds for WO-2B-3.

Done-checks: the tests pass; a turn of the owner alone in a chat that nobody picked behaves as before (existing tool
tests).

---

## WO-2B-2. Rust host: the scope gate, events, push

**Rows**: CP-013, 014, 016, 017, 021, 024, 032, 064 to 127 (Rust column), 128 to 139, 146 to 148, 190 to 200, 211 to 229.
**Bugs**: B-08 to B-11, B-13, B-15, B-17, B-24, B-27, B-42, B-43, B-51, B-52, B-57. 

Tests first: `crates/host/tests/project_sharing_canary.rs` (T-CANARY, T-DIFF, T-LOG, T-COMPLETE-R, T-COMPLETE-E, T-GATE) and, in
`project_sharing.rs`, T-EV, T-PUSH, T-FALLBACK, T-APPROVE.

Steps: as WO-2A-2, in Rust:

1. Do **not** change the `manage` fallback (`01-design.md` §9). The scoped set is added in `AgentView::hidden_ids` and in
   `blocked_for`, also when `has_access()` is false.
2. `scope_gate.rs`: the same rule file (`include_str!`), the same 4 functions.
3. `AgentView::hidden_ids`: add the scoped agents, except the agent of the request's rule row (`01-design.md` §4.1). `route()` in
   `mod.rs` already builds the view and calls `require_visible_target` before any module. The chat check of a rule
   row runs right after it.
4. Nothing: the access gaps of today come fixed from `fix/member-access-checks` (WO-0 step 4).
5. Lookups of `02-contracts.md` §7, with the new attachment owner function and the `generated_attachments` case. Same rule as WO-2A-2 step 4 for a missing lookup.
6. Response filters, the same names, with `threadRefsInScope`.
7. Event filter in `broadcast_agent_event` / `member_view`: rule first; `prefs` events with today's hidden set;
   `send_runtime_snapshot` (3 callers) and the `runtime-snapshot` events of the broadcast (CP-224); the `request`
   rule and the `error` rule as WO-2A-2 step 7. `AppAgents` in `team_routes.rs` gives the
   scope to the route layer.
8. Push and Live Activity (CP-146 to CP-148).
9. Remove the interim rule of WO-2B-1 step 4.

Do not touch: `projects.rs`, `crates/host-admin/**`, `crates/agent-host/src/tools/**`, any TS file.

Done-checks: as WO-2A-2, for Rust; plus the canary over WebRTC.

---

## WO-2B-3. Rust host: the agent's tools

**Rows**: CP-150, 151, 155, 156, 230 to 232, 234. **Bugs**: B-25, B-26, B-54, B-55, B-56. The 11 steps and rules of
WO-2A-3, in Rust. Tests (T-TOOLS, all 11 cases) in `crates/agent-host/tests/tools_router.rs`.

| Step of WO-2A-3 | Rust place (all opened by the planner at `caf04a496`) |
|---|---|
| 1 port | 4 new functions on the trait `ToolEnv` (`crates/agent-host/src/tools/env.rs`, next to `person_agent_level` and `requester_ids`), with the default "empty lists, `can_read` true"; the real ones in `impl ToolEnv for HostEnv` (`tools/host_env.rs`, next to `person_agent_level`, which calls `host.services().host().channel_person_agent_level`). The host side: a new function next to `channel_person_agent_level` in `crates/host/src/service.rs` and in the trait of `crates/app-services/src/host.rs`. |
| 2 carried audience | A new field on `MailboxStore` (`crates/agent-host/src/mailbox/store.rs`), **outside** its `state` (the state is what is stored). Written in `enqueue_finish` (`mailbox/ops.rs`; `enqueue_begin`, `enqueue_now` and the file step all end there) from a new field `audience_ids` of `EnqueueInput` (read from the input key `audienceIds`, next to `requester_ids`: `opt_list(value, "requesterIds")`). The key is **not** put into the stored message (the block that inserts `requesterIds` stays as it is). A read function `audience_ids(message_id) -> Option<Vec<String>>` next to `requester_ids` in `mailbox/queries.rs`; `None` = no record. |
| 3 audience | A new function next to `member_requesters` in `tools/turn.rs`: readers of the chat ∪ `member_requesters` ∪ the record of each delivery of `find_deliveries_by_turn`; for a delivery with `sender_kind == "agent"` and no record add `limited_members(agent)`. |
| 4 pass it on | `send_message` in `tools/send.rs` (it puts `requesterIds` into the input) and `tools/host_send.rs` (the enqueue input with `"requesterIds"`); in `crates/agent-host/src/threads/tasks.rs`: `message_task`, `start_task_tool` (both use `caller.requester_ids` of `TaskCaller`; add `audience_ids` to `TaskCaller`, filled where `host_env.rs` fills `requester_ids`), `release_held_requests` and `report` (both use `deps::task_requester_ids`; they have no calling tool call: pass the audience of the thread's ended turn, or, when the host does not have it any more, the readers of the thread ∪ `limited_members(agent)`). |
| 5 history | `handle` in `tools/history.rs`: after `env.history_scope(thread_id, client)` gives `(agent_id, scope_thread)`, the closure `owns_thread` decides which threads the tools may read. Add the audience test there and to the thread list. `history_scope` in `crates/runtime/src/thread_registry.rs` needs no change (it answers `None` when the client does not have the thread open; then the tool is refused, as today). |
| 6 reach | `reachable_agents` in `tools/agents.rs`; its 2 callers: `list_agents` in `tools/agents.rs` and `send_message` in `tools/send.rs`. `interrupt.rs` also reads `member_requesters`; no change. |
| 7 `message_task` | `message_task` in `threads/tasks.rs`. |
| 8 `start_task` | `start_task_tool` in `threads/tasks.rs`: after the thread exists, `add_started` with only the members who sent a message of the calling turn (`sender_member` of a `user` delivery in `find_deliveries_by_turn`, as `member_requesters` reads it, without the `requester_ids` branch). It changes no entry. |
| 9 report | `report` in `threads/tasks.rs`: it calls `deps::turn_answer` and `pure::task_report_text(&task.title, task.error, status, answer)`. Before that call: when a reader of the parent chat cannot read the thread, pass the fixed text in place of `answer`. |
| 10 subagent | `as_subagent_parent` in `tools/call.rs`; no code. |

The level path, opened: `person_agent_level` (`host_env.rs`) → `channel_person_agent_level` (`crates/host/src/service.rs`:
`manage` for a person at this app, `none` for an unknown or disabled member, else `self.ports.api.agent_level(&member,
agent_id)`) → the `agent_level` of the API port (`crates/host/src/api_server.rs`) → `agent_level` in
`crates/host/src/api_routes/agent_view.rs`. That last function is the one that WO-2B-1 step 4 makes answer from
`effective_access`. The builder confirms this last link after the merge of stage 2; if `agent_view.rs` `agent_level`
does not use `effective_access`: stop and report.

---

## WO-4. Desktop glue and UI E2E (alone)

**Rows**: CP-161, 165 to 169, 184, 186. **Bugs**: B-03, B-07, B-28.

Tests first: `scripts/project-sharing-ui-e2e.ts` (T-UI, T-RECON) on a local server and on a joined server; the
client case of T-WEBRTC.

Steps:

1. `remote-server-manager.ts`: the 4 calls for a joined server, with the capability test
   (`error.project.serverTooOld` without it).
2. `project-handlers.ts`: local → the `ProjectSharingOperations` object of WO-2A-1 step 9; joined → step 1. Remove the interim answer of WO-1 step 9.
3. `remote-server-event-stream.ts:539-545` and `team-webrtc-client-transport.ts:1468-1482`: decode
   `project-sharing-changed`; forward it (`renderer-forwarders.ts`). WO-1 left three places that drop the event on
   purpose, so that the type checks pass: the empty branch `event.type === "project-sharing-changed"` in
   `remote-server-event-stream.ts`, the test `decoded.event.type !== "project-sharing-changed"` in
   `team-webrtc-client-transport.ts`, and the same test in `packages/team-client/src/remote-peer.ts`. All three
   must forward it. Done-check: `grep -rn '"project-sharing-changed"' src/main packages/team-client/src` shows no
   place that drops it. T-UI on a joined server, over WebSocket and over WebRTC, fails while one of them drops it.
4. Add `test:project-sharing-tools` (the script of WO-2A-3) and `test:project-sharing-ui` to `package.json` and
   `ci-e2e-suites.ts`.
4b. On `project-sharing-changed` and when an agent leaves `agents-changed`: call `forget(serverId)` of
   `RemoteAttachmentCache` (`src/main/remote-attachment-cache.ts`), so that files of a chat that is no longer shared
   are not served from the cache. A file that the person already saved or has open cannot be taken back; the
   remove dialog S-5 does not promise that.
5. Run the UI E2E against a TS host and against a Rust host.

Done-checks: T-UI and T-RECON pass on both hosts; no error toast when a scoped agent opens (B-28).

---

## WO-5A (TS) and WO-5B (Rust). Access end

**Sequences**: Q-5, Q-6, Q-7, Q-9, Q-10, Q-11. **Bugs**: B-22, B-23.

Tests first: T-END, every row.

Steps:

1. One function `accessEnded(memberId, agentId, chats | "all")`, called after each store change that removes access:
   unshare, level below `chat`, chat unticked, member removed, agent moved or removed, project archived or deleted.
2. It interrupts the turns whose only requesters lost access (a turn with no requester, such as a routine turn, is
   never stopped by this code); removes the member's queued messages in the affected
   chats.
3. Start-up sweep: remove queued messages whose sender has no `chat` level on the agent.
4. A failed interrupt is logged (no names, no text) and does not undo the share change.

Before editing, the builder names the turn and queue files in a short report and waits for the coordinator's "go"
(these files are busy; the coordinator checks that no other branch edits them).

Done-checks: T-END passes; an owner's turn is never stopped by this code (test: unshare during a turn that Olga and
Ben both asked for).

---

## WO-6. Docs, final check, hand-over (alone)

Steps:

Rows: CP-185 (phone: no change, stated in the hand-over), CP-187 to 189.

1. `docs/architecture/servers.md`: correct `:1709-1712` (CP-187); new section "Project sharing" (model, file, gate,
   limits). `docs/codebot/folder-lock.md`: the paragraph of CP-188. `docs/codebot/server-mode.md`,
   `docs/codebot/user-guide.md`: how to share, what a pick does not hide. `changelog.d/project-sharing.md`: the
   feature, the 4 risks of `01-design.md` §6.4, "a project owner now has `manage` on agents that an admin put into
   their project", "a damaged or missing share file gives no access", and the downgrade line: "On an older build the share file is
   ignored: shares give no access, and a share entry no longer narrows a role grant, so a person with a role or Everyone
   grant on an agent reads all its chats again."
2. `plans/README.md`: the row `| 019 | Share a project, its agents and chosen chats with server members | P1 | XL | 6 fix branches | DONE |`.
3. Clean final check in a **new** target folder: `CARGO_TARGET_DIR=…/targets/ps-final`, all Rust tests of the edited
   crates; all named E2E scripts; all through the queue.
4. Run T-DOWN.
5. Give `08-two-computer-test.md` to the user. The release (a push to `main`) is the user's decision after that test.

## 5. Rollback

| When | How |
|---|---|
| Before release | Drop the branch. Nothing shipped. |
| After release, a leak is found | Ship a build where `effectiveAccess` gives no access through a share but **keeps the narrowing**: a member with any entry is closed on that project's agents (one constant, 2 values). Shares stop at once; the file stays. No data change. Do not use a build that ignores the file for this: there a pick no longer narrows a role grant. |
| After release, the feature is removed | An older build ignores the file. No migration to undo. |
| A damaged file | Closed by design. The owner saves the list again. |
