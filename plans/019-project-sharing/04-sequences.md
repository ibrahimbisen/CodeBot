# 04. Sequences

Each flow, step by step, with what can fail. People: **Olga** owns the project. **Ben** is a member. **Host** is the
computer that runs the server. Names of routes, events and errors are from `02-contracts.md`. Screens (`S-n`) are in
`05-screens.md`. Tests (`T-…`) are in `06-bug-list.md` §3.

Rule for every flow: the host works out level and scope **on each request and each event**. Nothing is kept per
connection.

## Q-1. Share a project with a person

| # | Who | Step |
|---|---|---|
| 1 | Olga | Opens Project settings, tab People (S-1). |
| 2 | Client | `projects:get-sharing` → `POST /v1/projects/sharing/get`. Shows S-1 with `revision` r. |
| 3 | Olga | Presses "Add people", picks Ben (S-2), level "Can view". |
| 3b | Client | If `exposure.otherAccess` names Ben (or Everyone, for the Everyone row): shows the warning `takesAway` of S-1 before the chat page (or `takesAwayLevel` when the draft is "All chats" with a level below `highest`). |
| 4 | Client | Adds a local draft entry `{ memberId: ben, level: view, chats: { all: false, main: [], tasks: [] } }`. Opens the chat page (S-3) at once, because a draft with nothing picked shares nothing. |
| 5 | Olga | Ticks chats (Q-2), presses "Share". |
| 6 | Client | `projects:set-sharing` with the whole list and `revision: r`. |
| 7 | Host | Checks, in this order: capability; `can(owner)`; revision; members; chats; `manage` needs all; trust gate; limits. Writes the file. Revision r+1. Audit `project-shared`. |
| 8 | Host | Rebuilds nothing (levels are worked out on each request). Sends `project-sharing-changed` to Olga, admins and Ben; `projects-changed` with each member's complete list; `agents-changed` to each connection. |
| 9 | Ben's client | Q-3. |

| Failure | Result |
|---|---|
| Host has no capability | No People tab (S-1 is not shown). |
| Revision is stale (step 7) | 409 `sharingStale`. Client reads again, keeps Olga's draft as a diff, shows the banner of S-1. |
| Ben left the server between 3 and 6 | 400 `sharingUnknownMember`. Client reads again; Ben is gone from the picker. |
| Level `chat` and the trust gate applies | 400 `sharingNeedsTrust`. Client shows S-4. On confirm, sends again with `trustFullAccess: true`. Audit `project-trust`. |
| The file write fails (disk full) | 500. The old state stays in memory and on disk. Client shows "Could not save. Try again." |
| Olga closes the dialog before step 6 | Nothing is saved. A draft is never a share. |
| Connection lost after step 6, before the answer | The client reads the list again after the reconnect and shows what the host has. It does not send the save again by itself. |

## Q-2. Pick chats

| # | Who | Step |
|---|---|---|
| 1 | Client | `projects:list-share-chats` `{ projectId }` → first page (200 rows). Shows S-3 with the rows grouped by agent. |
| 2 | Client | Reads the next pages while `nextCursor` is not null, as the list scrolls. "Select all" waits until all pages are read (it shows "Loading all chats…"). |
| 3 | Olga | Ticks rows, or picks "All chats, also new ones". |
| 4 | Client | Keeps the pick in the draft entry. `main` = agent ids of ticked main chats. `tasks` = ticked task ids. |
| 5 | Olga | Presses "Share" or "Save" → Q-1 step 6. |

| Failure | Result |
|---|---|
| A thread was deleted between 1 and 5 | 400 `sharingUnknownChat`. Client reads the chat pages again, removes the missing ticks, shows "One chat no longer exists. Check the list and save again." Nothing was saved. |
| 2000 threads ticked for one entry (`tasksPerEntry`) | The client stops at 2000 and says "Choose All chats, or at most 2000." The host's decoder refuses a list of 2001, as it refuses any input above a limit (the page never sends one). `error.project.sharingChatLimit` is only for started chats. |
| Page read fails | The rows read so far stay. A row "Could not load more chats. Retry" shows at the end. "Select all" is off. |
| A new thread is made while the page is open | It is not in the list. It is not shared (unless "All chats"). Reopening the page shows it. |

## Q-3. The sharee sees the project for the first time

| # | Who | Step |
|---|---|---|
| 1 | Ben's client | Gets `project-sharing-changed`, `projects-changed`, `agents-changed`. |
| 2 | Client | Replaces the project list with the list of the event. The project shows with the mark "Shared by Olga" (S-7). |
| 3 | Client | Reads `projects/get`. Agents show. An agent with `mainChatShared: false` opens to S-9. |
| 4 | Client | Reads `projects/chats/list`. Only chats in the scope. |
| 5 | Ben | Opens a picked thread. `agent-tasks/read` passes the rule `task`. |
| 6 | Ben | Opens the agent. `GET /v1/agents/:agent/conversation` → 404 `chatNotShared` when the main chat is closed. The client did not call it: it saw `mainChatShared: false`. |

| Failure | Result |
|---|---|
| Ben's app is closed | Nothing is queued. At the next start the app reads the lists. No push is sent for "a project was shared". |
| Ben's client is old (no capability), share is `picked` | The agents stay hidden. Nothing shows. Olga's S-1 shows "Ben's app is too old to show picked chats" only if the host knows the client version (U); else no hint. |
| Ben's client is old, share is `all` | The agents show ungrouped under "Unassigned". No project. |
| Ben is on WebRTC and the event is dropped | Bug B-03. T-WEBRTC catches it. |
| Ben has the chat of a now-closed agent open from before | Not possible at first share (he had no access). |

## Q-4. A live message in a shared chat

| # | Who | Step |
|---|---|---|
| 0 | Ben | Or: presses "New chat". `projects/chats/start` makes the thread and records it in Ben's started record. No entry changes, also when Ben has only the Everyone entry; the revision stays. With 2000 started chats: 400 `sharingChatLimit`, shown as its text. |
| 1 | Ben | Level `chat`. Writes in the picked thread t1. `agent-tasks/send` passes `task`. |
| 2 | Host | Starts a turn. Requesters of the turn: Ben. Audience of the turn: everybody who can read t1, and Ben (`01-design.md` §4.5). |
| 3 | Host | For each event of the turn and each connection: level, then scope, then the event rule (table E1). Ben gets `turn-started`, `agent-task-conversation-delta`, `turn-completed` of t1. |
| 4 | Agent | Calls `history_search`. The tool reads only chats that every member of the audience can read. The same limit applies when Olga writes in t1; the tool answer tells the agent that chats were left out. |
| 4b | Agent | Calls `send_message` to agent g2. Allowed only when Ben can read g2's main chat; g2's turn then has Ben in its audience. Else g2 is an unknown agent for this turn, also when Olga asked. |
| 5 | Agent | Asks for an approval. The `approval` event holds the thread id of t1; Ben and Olga get it. Either can answer (`approvals/respond`, rule `resolve`). The first answer wins; the second gets the existing "already answered" error. |
| 6 | Host | The turn ends. Push: Ben gets one only when the chat of the event is known and in his scope. |
| 7 | Host | The report of t1 goes into the main chat (CP-156). When a person who reads the main chat cannot read t1, the host sends the fixed text in place of the answer. |

| Failure | Result |
|---|---|
| Olga writes in t2 (not picked) at the same time | Ben gets no event of t2. `agents-changed` for the agent comes with no preview text. |
| Ben sends to the main chat by a hand-made request | 404 `chatNotShared`. |
| Ben's level is `view` | The composer is read-only (S-10). A hand-made send gets the existing 403 `error.team.agentChatDenied`. |
| The agent starts a thread t9 from the picked chat t1 | When Ben's own message caused the turn: the host records t9 as started for Ben; Ben sees it; Olga can hide it. When Olga's message, a routine or another agent caused the turn: t9 is recorded for nobody and stays unshared until Olga picks it; Ben sees in t1 that a thread was started, without its title or text, and its report as the fixed text. |
| The event has no thread id | No row with a chat rule: dropped for Ben. |

## Q-5. Olga changes the pick

| # | Who | Step |
|---|---|---|
| 1 | Olga | Opens Ben's row, "Change chats" (S-3), unticks t1, ticks t2, saves. |
| 2 | Host | Saves (as Q-1 step 7). Audit `project-share-chats` with `added: 1, removed: 1`. |
| 3 | Host | **Access end for t1** (Q-7 steps 3 to 6, for the chat t1 only). |
| 4 | Host | Sends the three events. Sends `project-chats-changed` to Ben with `removedTaskIds: [t1]` and the row of t2. |
| 5 | Ben's client | t1 leaves the list. If t1 is open: the view closes to S-12 "This chat is no longer shared with you". |

| Failure | Result |
|---|---|
| Ben is offline | At reconnect: Q-8. |
| Olga unticks a thread that Ben started | The host stores a hidden mark in Ben's started record (`hiddenStarted` of `set`). It is hidden from Ben at once, also when Ben has only the Everyone entry. The row shows "Started by Ben". The untick dialog of S-3 says: "Ben started this chat. Ben will no longer see it." Ticking it again removes the mark. |
| Ben has typed text in the composer of t1 | The text is lost with the view. Accepted. |

## Q-6. Olga changes the level

| Change | Host | Ben's client |
|---|---|---|
| `view` → `chat` | Trust gate may answer `sharingNeedsTrust` (S-4). Audit `project-share-level`. Events as Q-1 step 8. | The composer opens. "New chat" shows. |
| `chat` → `view` | Access end for writing: Q-7 steps 3 to 5 for all chats of the project. The chats stay readable. | The composer becomes read-only (S-10). Queued messages of Ben are gone. |
| any → `manage` | Refused unless `chats.all`. The page sets "All chats" and says why before the save. | Project settings open with the tabs general and agents. |
| `manage` → lower | Olga picks "All chats" or opens S-3. Things that Ben made as manager stay (routines, memories). The page says so. | Settings tabs go. |

## Q-7. Stop sharing during a running turn

| # | Who | Step |
|---|---|---|
| 1 | Olga | Presses "Remove" on Ben's row, confirms (S-5). |
| 2 | Host | Saves without Ben's entry. Audit `project-unshared`. From this moment each request and event of Ben is checked against the new state. |
| 3 | Host | Finds the running turns of the project's agents whose requesters include Ben. |
| 4 | Host | A turn whose only requester is Ben: interrupt it. A turn with another requester who still has access: let it run; Ben gets no more events. |
| 5 | Host | Removes Ben's queued messages for these agents (deliveries with Ben as sender). |
| 6 | Host | Pending approvals and prompts stay for the others. Ben can no longer answer: `resolve` → 404. |
| 7 | Host | Sends the events. Ben's list no longer has the project. `agents-changed` no longer has the agents. |
| 8 | Ben's client | Removes the project. An open chat closes to S-12. |

| Failure | Result |
|---|---|
| The interrupt fails (provider hangs) | The share is already ended (step 2 is first). The turn may finish; its events do not go to Ben. Log a warning. |
| The host stops between 2 and 5 | At start-up the host has no queue owner check to redo: WO-5 adds a start-up sweep that removes queued messages whose sender has no `chat` level on the agent. |
| Threads that Ben started | They stay in the project. Olga sees them. With no Everyone entry, Ben has no deciding entry: the host drops Ben's started record at this save, so a new share does **not** give them back; Olga picks them. With an Everyone entry, Ben keeps his started chats that are not hidden, at the Everyone level. |
| Ben's routine made as manager | Keeps running (`01-design.md` §6.1). The confirm text S-5 says so. |
| An Everyone entry exists | Ben falls back to it: the Everyone entry now decides for him (level and chats). Steps 3 to 6 run only for what he lost. If Everyone gives **more** than his own entry did, the page warned Olga before the save (`fallsBack`). |

## Q-8. Reconnect

| # | Who | Step |
|---|---|---|
| 1 | Client | The connection comes back, or an `event-reset` arrives. |
| 2 | Client | Reads agents (as today), then `projects/list` and `projects/activity` (`refreshProjects`, CP-172), then the detail of open projects, then the chat list of the open project. |
| 3 | Client | If the People tab is open: reads `sharing/get`. If the draft differs from the new state: banner "The sharing changed while you were offline. Check the list." |
| 4 | Client | If the open chat answers 404: S-12. |

| Failure | Result |
|---|---|
| The client reloads agents but not projects | Bug B-07 (the bug of today). T-RECON catches it. |
| A read fails | The old list stays with the row "Could not refresh. Retry". Never show an empty list for a failed read. |
| The host was downgraded meanwhile | Capability gone: the People tab goes; shared projects go from Ben's list (Q-13). |

## Q-9. A member is removed from the server, or becomes admin

| Event | Host | Result |
|---|---|---|
| Ben is removed (`DELETE /v1/team/members/:id`) | The member delete path calls `shareStore.removeMember(ben)` next to `agentAccess.removeMember` (S: the call site is in the team routes; the builder finds it with `grep -rn "removeMember" src/main crates`). Access end as Q-7 steps 3 to 6. His sessions end as today. | Olga's S-1 no longer lists Ben after `project-sharing-changed`. No audit entry of a share kind; the member removal has its own. |
| Ben becomes admin | Nothing in the store now. He gets `full` by role (rule 2). At the next save or start-up, prune drops his entry. | If he is made a member again later, he has no share. |
| Olga (project owner) is removed | Today's rule for her projects applies (U: what the host does with a project whose owner left; the builder reads `removeMember` in the project service). The shares stay with the project. Admins can edit them. | S-1 shows "Owner: (left the server)". |
| The removal call fails after the member is gone | Fail closed: rule 1, a member who is not in the member list has no access, entry or not. | - |

## Q-10. An agent is moved or deleted

| Event | Host | Ben |
|---|---|---|
| Admin moves agent g1 from project p1 to p2 (`agents/add`) | The index changes. p1's entries no longer reach g1 (the `other` case "agent moved out"). Prune drops g1 from `main` and its threads from `tasks` and from the started records. Access end for g1 as Q-7. p2's shares now reach g1: an `all` entry opens all its chats; a `picked` entry opens nothing of g1. | g1 leaves p1. |
| Owner removes g1 from p1 | The same, with no new project. | g1 is gone, unless `agent-access-v1` gives it. |
| Agent deleted | Prune. | Gone. |
| Agent created in p1 | `all` entries reach it. `picked` entries do not. | Sees it only with `all`. With `picked` the agent shows in the project with a closed main chat and no chats only when Ben's level is `chat` (he may start a chat); with `view` it is listed with "No shared chats". |
| A thread is deleted | Prune drops its id. | It leaves the list by the existing event. |

Warning for the admin: the move dialog gets one line when the source or target project is shared: "This changes who
can reach this agent." (S-6).

## Q-11. A project is deleted or archived

| Event | Host | Ben |
|---|---|---|
| Archive | No change in the file. Level `none` for every person with an entry (rule 8); a role grant does not open the agents again. A member with no entry keeps the agent access of today (rule 7). Access end as Q-7. | Project and agents go. |
| Restore | The shares work again. The trust confirmation stays. Audit: none of a share kind. | Project is back. |
| Delete | The project delete finishes first; then `shareStore.removeProject(p1)`. If the host stops between: prune at start-up drops it. | Gone. |
| Share save arrives during a delete | The save checks that the project exists inside the store's write lock. If not: 400 `error.project.notFound`. |

## Q-12. Two people edit at once

| Case | Result |
|---|---|
| Olga and an admin both save the share list | The second save has a stale revision: 409. Its client reads again and shows the banner; the draft stays as a diff where it still applies. |
| Olga saves while Ben starts a chat | No conflict: the start changes no entry and no revision, and Olga's save does not name the new chat, so it stays in Ben's started record and stays visible. Olga's page gets `project-sharing-changed` and shows the new row. |
| Olga saves on two of her own devices | As the first row. |
| Olga saves; the agent access page is saved too | Two files, two revisions. No conflict. |
| Ben leaves (`leave`) while Olga saves | `leave` adds 1 to the revision. Olga gets 409, reads again, Ben is gone. |
| Two saves at the same instant | The store's semaphore puts them in a line. The second sees the new revision and answers 409. |
| A manager sharee and the owner edit project fields | The existing project update rule (last write wins, U: whether `update` has a revision; no change in this plan). |

## Q-13. Downgrade, and upgrade again

| Step | Result |
|---|---|
| The host is replaced by an older build | It never reads the share file. It does not advertise the capability. Every sharee is back to `agent-access-v1` only. Shared projects leave their lists at the next read. |
| A new client on that old host | No People tab, no Share action, no Leave. Text for an owner who looks for it: none (the action is absent, as for every capability). |
| The database | Unchanged by this plan. The existing rule stays: a newer project schema stops an older build (`NewerProjectSchemaError`), but this plan adds no schema version. |
| The host is upgraded again | Start-up: read the file, prune, build the index. The shares work again. Threads made meanwhile are not in any pick. |
| The file was damaged meanwhile | Closed for every plain member on every agent that is in a project (rule 6), because the host no longer knows the picks. Owner, admins and project owners work as before. S-1 shows "The sharing list could not be read. Save it again to repair it." and an empty list; the first save writes a good file. |
| An old client on a new host | Table in `02-contracts.md` §11. |

## Q-14. Trace: a shared person asks agent A to ask agent B about a chat of B that is not picked

Setup for Q-14 to Q-16: project p1, agents A and B. Ben has level `chat` and a pick: thread t1 of A. B's thread t3 is
not picked and holds the word MANGO. Functions marked **new** come from WO-2A-3 and WO-2B-3; all others exist today.

Case 1: Ben cannot read B's main chat.

| # | TS host | Rust host | What happens |
|---|---|---|---|
| 1 | Team API `agent-tasks/send`, rule `task` (scope gate) | `route_threads` after `require_visible_target` and the chat check | t1 is in Ben's scope: accepted. |
| 2 | `MailboxStore.enqueue` (sender user, `senderMember` Ben) | `enqueue_begin` / `enqueue_finish` | The message waits for A in t1. |
| 3 | A's turn in t1 calls `send_message` → `CodeBotToolRouter.handle`, `item/tool/call`, `#asSubagentParent` (no change of the call) | `tools/call.rs`: `as_subagent_parent`, then `send_message` in `tools/send.rs` | The tool call arrives with the thread and turn of t1. |
| 4 | `#memberRequesters` → [Ben]; **new** `audience()` → readers of t1 ∪ [Ben] | `member_requesters`; **new** audience function in `tools/turn.rs` | Audience = {Ben}. |
| 5 | `#reachableAgents(A, requesters)` with the **new** audience test: `canRead(Ben, B, "main")` is false | `reachable_agents` with the same test | **Stop.** B is not in the list. `send_message` answers as for an unknown agent, with the added line. `list_agents` in this turn does not show B. |

Case 2: the owner picked B's main chat for Ben too (t3 still not picked).

| # | TS host | Rust host | What happens |
|---|---|---|---|
| 5 | `#reachableAgents`: Ben has level `chat` on B and can read B's main chat | `reachable_agents` | B is reachable. |
| 6 | `MailboxStore.enqueue` (sender agent A, `requesterIds` [Ben]); **new**: the carried audience {Ben} is recorded for the message | `send_message` puts `requesterIds` and **new** `audienceIds` into the input; `enqueue_finish` records it in memory | The message waits for B. |
| 7 | B's turn in its main chat calls `history_read` for t3 → `handle`, history branch → `historyScope` → **new** `audience()`: readers of B's main ∪ `#memberRequesters` ([Ben], from `requesterIds`) ∪ the carried record {Ben} | `handle` in `tools/history.rs` → `history_scope` → the same | Audience = {Ben}. |
| 8 | `ownsThread(t3)` is true; **new** test `canRead(Ben, B, t3)` is false | the closure `owns_thread` with the same test | **Stop.** t3 reads as "not found"; `history_search` leaves t3 out; the answer ends with the added line. B's reply to A cannot hold MANGO from the history tools. |

What these steps do not stop (said on the page): B's memories, B's files, and B's own session files (`01-design.md` §6.2).

## Q-15. Trace: the same through a subagent of the provider

| # | TS host | Rust host | What happens |
|---|---|---|---|
| 1, 2 | as Q-14 | as Q-14 | Ben writes in t1; A's turn starts. |
| 3 | A's provider starts a subagent. Its `codebot` tool call comes with the **subagent's** thread id → `handle`, `item/tool/call` → `#asSubagentParent`: `agentForThread(child)` is empty, `codexSubagentParent(child)` gives `{ agentId: A, threadId: t1, turnId }` → the call is rewritten to t1 and the parent's turn | `as_subagent_parent` in `tools/call.rs` (`codex_subagent_parent`), `request.with_params(params, from_subagent)` | From here the call **is** a call of Ben's turn in t1. |
| 4 | Steps 4 and 5 of Q-14 | the same | **Stop** at `#reachableAgents` / `reachable_agents` (case 1), or at the history test in B's turn (case 2). The same for a `history_read` that the subagent calls itself: stopped by `ownsThread` with the audience test. |
| 5 | A subagent thread with no known parent: `#asSubagentParent` returns the call as it is; `agentForThread` is empty → "The calling CodeBot agent is unknown."; for the history tools `historyScope` is null → `error.agent.historyUnavailable` | `history_scope` answers `None` → `unavailable()` | **Stop**, as today. No tool runs. |

A subagent's own file and shell tools are the provider's tools; they are limited by the folder lock, not by this rule
(`01-design.md` §6.2 points 4 and 5).

## Q-16. Trace: the same through a thread, with a host restart before the report

Ben writes in t1: "Start a thread that asks B about MANGO and report."

| # | TS host | Rust host | What happens |
|---|---|---|---|
| 1 | A's turn in t1 calls `start_task` → `AgentTasks.#start` in `agent-tasks.ts`; `MailboxStore.enqueue` (sender agent A, `taskId` X, `requesterIds` [Ben]); **new**: `addStarted(A, [Ben], X)` (Ben's own message caused the turn) and the carried audience {Ben} | `start_task_tool` in `threads/tasks.rs`; **new** `add_started`, `audienceIds` | Thread X exists. X is written into Ben's started record in the **share file** (it survives a restart). The carried record is in memory. |
| 2 | **The host restarts.** | | The carried records are gone. The share file and the mailbox are back. |
| 3 | X's turn starts for the waiting brief. It calls `send_message` to B → **new** `audience()`: readers of X (Ben, from the share file) ∪ `#memberRequesters` ([Ben], from the stored `requesterIds`) ∪ the delivery of the brief is agent-sent and has **no record** → `limitedMembers(A)` | the same in `tools/turn.rs` (`audience_ids(message_id)` gives `None`) | Audience ⊇ {Ben}, and every other limited person of A (the strict case). |
| 4 | `#reachableAgents` with the audience test | `reachable_agents` | Case 1: **Stop** here, B is unknown. Case 2 (B's main chat is picked for Ben and for every other limited person of A): the message goes to B with the audience recorded. |
| 5 | (Case 2) **The host restarts again** before B's turn. B's turn: the delivery is agent-sent with no record → `limitedMembers(B)` ⊇ {Ben}; `history_read` t3 → `canRead(Ben, B, t3)` false | the same | **Stop**: t3 is "not found". B answers X without MANGO from the history tools. |
| 6 | X's turn ends → the report: `taskReportText(task, status, turnAnswer(…))` in `agent-tasks.ts`; **new**: `readersOf(A, "main")`; when one of them cannot read X, the fixed text replaces the answer; the audience passed on is the readers of X ∪ `limitedMembers(A)` (the ended turn's audience is not known after a restart) | `report` in `threads/tasks.rs` (`deps::turn_answer`, `pure::task_report_text`) with the same test | The report lands in A's **main chat** (the enqueue has no `taskId`). Ben reads it only when A's main chat is picked; X's answer was made under Ben's limits. Another person who reads A's main chat but not X gets the fixed text. |
| 7 | The main-chat turn that handles the report: its audience = readers of A's main chat ∪ the recorded audience of the report | the same | Its history tools are limited for those people. |

The step that needs no memory: steps 3 and 5 rely on the **share file** (readers of the chat) and on the strict case for
a missing record. Nothing in this trace is open after a restart because a record was lost.

## Q-17. The Everyone entry changes while people have started chats

Cy has no own entry. Everyone = `chat`, pick {t2}. Cy started t4.

| Event | Host | Cy |
|---|---|---|
| Start | Cy's started record holds t4. No entry for Cy. | Reads and writes t2 and t4. |
| Olga sets Everyone to `view` | The deciding entry of Cy is Everyone with `view`. Access end for writing (Q-5): Cy's running turn and queued messages in t2 and t4 stop. | Reads t2 and t4. Cannot write. |
| Olga narrows the Everyone pick to nothing | At once. | Reads only t4. |
| Olga unticks t4 for Cy (Everyone row, part "Chats that members started") | A hidden mark in Cy's record. No own entry is made. | t4 is gone. |
| Olga removes the Everyone entry | Cy has no deciding entry: rule 7. The save drops Cy's started record. | The project is gone, unless agent access gives the agents (then as today). |
| Olga gives Cy an own entry later | The own entry decides. Cy's started chats (if the record still exists) count with it. | The picks of the own entry plus Cy's started chats that are not hidden. |
| Ben (own entry) looks for t4 | Records are per person. | Never sees t4, unless Olga picks t4 for Ben. |
