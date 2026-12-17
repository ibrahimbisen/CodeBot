# 09. Record of the second and third pass

**Record only. Do not build from this file.** Every fact here is now in files 01 to 08. The access gaps of §4 are
being fixed on `fix/member-access-checks`.

Third pass (2026-12-16): all rows of the map are opened except the phone (CP-185). The Rust mailbox leaves thread
messages out of the queue list, as the TS one does. The provider's state folder is readable under every lock level,
so a chat pick is not a hard wall for a person who can chat (`01-design.md` §6.2).

Done on 2026-12-16 at `caf04a496`, by reading. No test was run: every fact below could be settled by reading the
code, so no throwaway test was written. Line numbers in the big handlers were replaced by function names.

## 1. Count

`03-connection-map.md` now has 179 rows (some first-pass rows were folded into one row per handler; 13 rows were added
by the second pass).

| Mark | Rows |
|---|---|
| V: opened by the planner, both hosts where both exist | 160 |
| Mixed: TS opened, the Rust mailbox or browser part from a scout | 6 (CP-074, 114, 116, 119, 124, 196) |
| S: not opened | 4 (CP-125b media approvals, CP-157 provider session files, CP-189 two doc files, CP-199 channels) |
| U: cannot be known here | 2 (CP-178 the 121 other server-kind checks, CP-185 the phone) |
| New code, place named | 7 |

## 2. What changed in the design

| # | Change | Why |
|---|---|---|
| D-1 | **A scoped agent is put into the existing hidden set, except on a rule row.** The gate is no new layer. | Both hosts already have one function that hides an agent, and every handler, the response walk, the event filter and the push check read it (CP-190, CP-191). A route with no rule is closed with no new code. |
| D-2 | The agent queue is the **main chat's** queue. Rule `main` for the queue routes and `mainOnly` for `queue-changed`. The rule kind `delivery` is removed. | `listQueue` leaves out thread messages; `QueueDelivery` has no task field (CP-193). |
| D-3 | `POST /v1/agents/:agent/messages` gets the rule `task` with `nullIsMain`. | Its body may hold `taskId`. With the rule `main`, a sharee with the main chat could write into any thread (CP-192). |
| D-4 | Reactions are closed for a scoped agent. | The body holds only a message id. |
| D-5 | `conversations/unread-from` is `main`. `message-pins/set` and `side-questions/ask` are `task` with `nullIsMain`. | Their body fields were read. |
| D-6 | Table E1 was rebuilt from the full event union: 10 thread, 3 task, 3 main-only, 3 snapshot, 12 meta, 15 dropped, 15 with no agent. | 11 types were in the wrong list (see the end of `03` §7). |
| D-7 | `runtime-snapshot`: 6 of its lists have no thread field and are cut for a scoped agent. | CP-195. |
| D-8 | The `manage` fallback is **not changed** by this feature (see F2). The capability is served only when both stores exist; the project part gives nothing without them. | The fallback cannot be reached in a shipped app; changing it is a separate hardening. |
| D-9 | The view-only composer (S-10) is **new UI**, not a reuse. | The desktop has no such state today (CP-201). |
| D-10 | `GET /v1/agents/:agent` is removed from the rule file. | The route does not exist. |

## 3. Facts F1 to F5

| # | Answer | How |
|---|---|---|
| F1 | **Settled: the same.** `lock_strategy` (`crates/agent-host/src/providers/confinement.rs`) is a line-for-line port of `lockStrategy` (`src/backend/lock/lock-strategy.ts`): Strict with Claude needs its sandbox or a container; Strict with Codex needs a container, else it is refused; other providers need Seatbelt (macOS) or bubblewrap (Linux), else refused. `lock_enforced` (`crates/workspace-app/src/agent_folders.rs`) equals `lockEnforced` (`lock-level.ts`). The trust gate uses `lock_enforced` on Rust. | Read both. |
| F2 | **Settled: leave it.** TS: the access store is always made (`application-services.ts`). Rust: `has_access()` is `server_id().is_some()` (`team_routes.rs`), and the server id is made when the server is configured (`store.rs`, `uuid::Uuid::new_v4()` in the configure path). No member can exist before that. Two Rust test files rely on the fallback with the owner only (`crates/host/tests/chat_more.rs`, `chat_extras.rs`). Decision D-8. | Read. |
| F3 | **Settled.** Opened every "no member check" row. Result: 4 real gaps today (section 4). The rows that said "lacks `require_listed`" (queue, usage, memory, routine GETs) are **not** gaps: `require_visible_target` closes them before the handler. `require_request_agent` returning Ok for an unknown request is not a gap: the answer then fails as "inactive". | Read `route_agents`, `route_threads`, `route_chat_extras`, `route_agent_reads`, `route_agent_changes`, `route_admin`, `route_browser`, `member_prefs.rs`. |
| F4 | **Settled.** Turn → thread: `activeTurns` of the runtime snapshot, and the `thread_id` column of `turn_step_details` on both hosts. Request → agent and thread: the pending prompt, approval and takeover values hold both. Task ↔ thread: the task list. Delivery: not needed (D-2). Tab → thread: `BrowserTab.ownerThreadId` (browser is closed anyway). **Attachment → chat: no function today**; both mailboxes find the file by walking the messages, so `attachmentOwner(id)` is a small new function next to `resolveAttachment` / `resolve_attachment` (WO-2A-2 step 4, WO-2B-2 step 5). Message → chat: none; reactions are closed (D-4). | Read. |
| F5 | **Cannot be read: the phone app is not in this repository or on this disk.** Assumed: it does not send `project-sharing-v1`. Then the host hides every scoped agent from it (case 23), so it never meets a closed main chat; a `full` share shows the agents as today. The host stays safe whatever the phone does, because the check is on the host. Risk left: none for privacy; the sharee sees less on the phone until the phone app is updated. | Design. |

## 4. Access that a member has today and should not have (report to the user; fix before this feature)

| # | Host | What | Who can do it | Limit | Fix |
|---|---|---|---|---|---|
| SEC-1 | **Rust (the Mac and Windows app)** | `POST /v1/agent-approvals/send-phone-feedback` accepts a pending approval with no check of the member's level on the agent. The TS host has the check (`routePhoneFeedback`: `agentIdForRequest`, then `none` → 404 and `requireAgentLevel(…, "chat")`). The Rust arm in `route_agents` calls `agents.accept_with_phone(id, owner, phone)` directly. | Any signed-in member whose client sends `phone-feedback-v1`, also with level `none` or `view` on the agent. | They must know the request id. A request id is `string \| number`; if a provider uses small numbers, it can be guessed. Not checked: how each provider makes the id. Owner-only approvals stay protected by the `owner` flag. | Call `require_request_agent(agents, view, &id)` before `accept_with_phone`. |
| SEC-2 | both | `GET /v1/attachments/:id`, `GET …/preview`, `DELETE /v1/attachments/:id` have no access check (`routeFiles`; `download` and the attachments block of `route_agents`). | Any signed-in member. | They must know the attachment id. Ids reach a member only inside chats that they can read. Not checked: how the id is made. | The `resolve` `attachment` rule of this plan, also for hidden agents. Can ship alone. |
| SEC-3 | Rust | `/v1/browser/tab-profiles` gives a member the tab id and browser profile of every tab that is not private, also tabs of agents that the member cannot see (`route_admin` in `chat_more.rs`, before `require_admin`). | Any member with the capability. | Tab id and profile name only; no page content. | Filter with `hidden_tabs`. |
| SEC-4 | Rust | `POST /v1/browser/open` checks `ownerAgentId` against the hidden set, but passes `ownerThreadId` on unchecked (`route_browser`). | A member with browser access. | They can make a tab that claims a thread of another agent. No read. | Refuse a thread that is not a thread of `ownerAgentId`. |
| SEC-5 | Rust | The typing client event accepts any agent id (`ClientEvent::TeamTyping` in `api_events.rs`; the comment says the check is always open). | Any member. | Shows a typing mark only. | Ignore typing for a hidden agent. |

Not a bug, but known: a member with `view` on an agent reads files of its workspace (`GET /v1/workspace-files`).

SEC-1 is the one to fix first: it lets a person approve a command on the host for an agent that they cannot use.

## 5. What cannot be known before building

1. The phone app's behaviour (F5).
2. How each provider makes request ids, and how attachment ids are made (the size of SEC-1 and SEC-2).
3. Whether the Rust mailbox leaves thread messages out of `agent:list-queue` as the TS mailbox does (CP-074). The
   builder of WO-2B-2 reads the Rust mailbox list function first; if it differs, the queue rows are removed for both
   hosts.
4. Whether a provider's own session files can be read by the agent under each lock level in practice (CP-157). The
   lock rules are the same on both hosts (F1); the real sandbox was not run.
5. The 121 other `kind === "local"` checks in the renderer (CP-178): WO-3 reads those in the files that it edits.
6. The exact line numbers after the fix branches merge. The plan now names functions.
7. Whether the design's cuts (no reactions, no branch, no browser, no usage for a scoped agent) make the sharee's
   screen show errors. T-UI finds this; it needs the built app.
