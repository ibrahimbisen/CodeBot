# 06. Bugs to expect, and the test that catches each

Written before the code. A builder reads the rows of their work order (last column) and writes the test **first**. The
test must fail before the code and pass after it.

## 1. Bug classes that were found in this code base on 2026-12-16

| # | Bug | Where it can happen in this feature | Test | Work order |
|---|---|---|---|---|
| B-01 | **The host encoder drops an event type that it does not know.** `encode_for`, `crates/host/src/api_events.rs` (V). Since `525aaa469` it logs the type once (`is_dropped_by_mistake`) and the unit test `every_event_that_the_app_emits_is_known_to_the_team_api` exists. | `project-sharing-changed` on the Rust host. | T-ENCODE | WO-2B-1 |
| B-02 | **The WebRTC host peer drops an event that is neither a project event nor an optional event.** `crates/team-webrtc/src/host_peer.rs:408-415` (V). | The new event never reaches a WebRTC client. | T-WEBRTC (host side) | WO-2B-1 |
| B-03 | **The WebRTC client drops a project event.** `src/main/team-webrtc-client-transport.ts` (V): **still open at `525aaa469`**. `crates/servers/src/webrtc.rs` (V): fixed there (`projects_wire_event`). | The sharee's list does not change until a restart. | T-WEBRTC (client side) | WO-0, WO-4, WO-2B-1 |
| B-04 | **A capability is served but not advertised.** The Rust host advertises by `served_capabilities()` (`mod.rs:419-510` V). | The routes work, the client never shows the People tab. | T-CAP | WO-2B-1 |
| B-05 | **A capability is advertised but not served.** On the TS host a registry entry with no line in the served test is advertised (`team-api-server.ts:3170-3200` V). | After WO-1 the TS host says "I have project sharing" with no route. | T-CAP | WO-1 |
| B-06 | **The UI tests the server kind (`kind === "local"`) in place of a capability or a role.** 123 lines (search C0). | Share action or People tab missing on a joined server, or shown where the host cannot serve it. | T-UI (run on a joined server) | WO-3 |
| B-07 | **State is not read again after a reconnect.** The client reloads agents, not projects (S; `fix/project-list-live-sync` fixes the project list). | A share change made while the sharee was offline does not show. | T-RECON | WO-0, WO-3 |

## 2. Bugs that this design makes likely

| # | Bug | Why likely | Test | Work order |
|---|---|---|---|---|
| B-08 | A route that names a scoped agent has no rule and still answers. | The gate is new; about 740 route strings. | T-COMPLETE-R, T-CANARY | WO-2A-2, WO-2B-2 |
| B-09 | An agent id in the JSON body passes the gate, because the gate looked only at the path. | Many routes take `agentId` in the body. | T-GATE (body), T-CANARY | WO-2A-2, WO-2B-2 |
| B-10 | A route takes an indirect id (attachment, request, turn) and the handler never asks whose it is. CP-119 and CP-126 are fixed for hidden agents since `525aaa469`; the chat test is still missing. | No agent id in the request. | T-GATE (indirect), T-CANARY | WO-2A-2, WO-2B-2 |
| B-11 | A list answer leaks hidden chats through a count, a total, a cursor, an unread number or a preview. | Filters run after paging. | **T-DIFF** | WO-2A-1, WO-2B-1, WO-2A-2, WO-2B-2 |
| B-12 | The TS event cache sends member A's cut of an event to member B. The cache key holds only `blockedKey` (`team-api-server.ts:2032` V). | Two scoped members with different picks. | T-EV-CACHE | WO-2A-2 |
| B-13 | An event with no thread id passes because its rule was written as `ids`. | 61 event types; guessing. | T-COMPLETE-E, T-CANARY (events) | WO-2A-2, WO-2B-2 |
| B-14 | `projects-changed` holds only a part of the member's list (for example only the changed project). The client replaces its whole list (`projects-context.tsx:515-540` V). The other projects vanish. Hits **old clients** too. | The TS host sends project events to admins only today; the member path is new. | T-EV (project list), T-OLD | WO-2A-1, WO-2B-1 |
| B-15 | The two hosts differ: one rule file is edited, the copy is not. | Two files. | T-RULES-EQ | WO-1, then every order that edits the file |
| B-16 | The two hosts differ in level or scope for the same input. | Two implementations. | T-CASES (one case file for both) | WO-2A-1, WO-2B-1 |
| B-17 | With no share store or no project index, a sharee still gets a project level or is not put in the hidden set. (The general `manage` fallback is not changed: `01-design.md` §9.) | The fallback exists today. | T-FALLBACK | WO-2A-2, WO-2B-2 |
| B-18 | The Rust owner cache (`project_owners`, `projects.rs:419-441` V) is not dropped after a share change. Events go by the old state. | Lazy cache. | T-OWNER-CACHE | WO-2B-1 |
| B-19 | A chat start makes or changes an entry (for example an own entry for a person who has only Everyone). The person then keeps old access after the owner narrows or removes Everyone. | The start path writes entries. | T-START (after a start: the entries are byte-equal to before, the revision is the same); T-CASES P6 | WO-2A-1, WO-2B-1 |
| B-20 | A started chat gives more than itself: a level above the deciding entry, another chat, access with no deciding entry, or access for another person. Or a `set` that does not name a person wipes their started record or hidden marks. | A second source of access. | T-CASES (script checks P1 and P6; the named started rows; the `other` case "not for another person"), save cases | WO-2A-1, WO-2B-1 |
| B-21 | The file does not decode and the store answers "empty"; members with a role grant then get full access to agents whose owner had picked chats; or a later write saves an empty file over the damaged one. | Read failure handled as "missing". | T-CASES (all rows with file `damaged`: rules 4, 5, 6) and the save case "damaged file is not written" | WO-2A-1, WO-2B-1 |
| B-22 | Access does not end for a running turn: events stop, but the turn runs on and uses tools for a person who has no access. | Turn state lives in another service. | T-END | WO-5A, WO-5B |
| B-23 | Queued messages of a removed sharee are delivered later. | Queue is persistent. | T-END (queue), start-up sweep | WO-5A, WO-5B |
| B-24 | Push text of a hidden chat goes to a scoped member (`#answer` reads the main chat when the thread matches; the Live Activity thread can be `null`, CP-145). | Push is a second path. | T-PUSH | WO-2A-2, WO-2B-2 |
| B-25 | History tools read everything in a shared chat: for the owner's turn, a routine turn or a steered turn (no requester), or because only requesters were asked and not the people who read the chat. | `#memberRequesters` returns an empty list; history tools ask no requester today. | T-TOOLS (audience cases) | WO-2A-3, WO-2B-3 |
| B-26 | A thread that the agent starts for a sharee's own message is not recorded for that person; the sharee cannot open the result. Or a thread from the owner's message, a routine or another agent is recorded for people who read the chat, or its card or report shows its title or text to a person who cannot read it. | Second start path (`start_task`); the card and the report are content of the shared chat. | T-TOOLS 7, 8, 10, 11 | WO-2A-2, WO-2A-3, WO-2B-2, WO-2B-3 |
| B-27 | An old client (no capability) with a `picked` share sees the agent and gets 404 for each chat. | Capability filter forgotten in one of list, activity, search, `agents`. | T-OLD | WO-2A-1, WO-2B-1, WO-2A-2, WO-2B-2 |
| B-28 | The new client calls a closed route for a scoped agent (usage, pins, queue of the main chat) and shows an error toast. | The agent view makes many calls on open. | T-UI (no error toast on open) | WO-3, WO-4 |
| B-29 | A member with no projects folder gets 403 on a shared project (`projects.rs:236-239` V). | The check is at the top of the handler. | T-NOROOT | WO-2A-1, WO-2B-1 |
| B-30 | The project owner can add an existing agent to their project and so get `manage` on any agent. | The first draft of this plan allowed it. | T-PERM (owner gets 403 on `agents/add`) | WO-2A-1, WO-2B-1 |
| B-31 | `manage` with a pick is saved by a hand-made request. | Only the page blocks it. | T-CASES (`other` case "manage with a pick") | WO-2A-1, WO-2B-1 |
| B-32 | Owner or admin is put in a share; after a role change back to member they keep an old entry. | Prune forgotten. | T-CASES (rule 2 rows with an entry) and prune case | WO-2A-1, WO-2B-1 |
| B-33 | A share of an archived project still gives access. Or: archiving opens a role grant again that a pick had narrowed. | Order of the rule table. | T-CASES (rule 8 rows; named row "archive does not reopen a role grant") | WO-2A-1, WO-2B-1 |
| B-34 | After an agent move, the old project's `tasks` still open its threads (the ids are still in the file until prune). | Prune runs only at save. | T-CASES (`other` case "agent moved out") (the scope formula tests "thread of an agent of this project" at check time, not only at prune) | WO-2A-1, WO-2B-1 |
| B-35 | The preload decoder accepts a wrong `sharing` value, or refuses a summary from an old host that has no `sharing`. | New optional field. | T-IPC | WO-1 |
| B-36 | The IPC channel list and its mirrors differ (preload, mock, Tauri `GROUP`, generated Rust). | 5 mirrors. | T-IPC, `bun run check:rust-contracts` | WO-1 |
| B-37 | A text is written in a component, or a key is missing. | Many new texts. | the existing `check:ui` and i18n checks | WO-3 |
| B-38 | The share page shows a count from the first page only ("3 of 200" for 1000 chats). | Paging. | T-UI (long list) | WO-3 |
| B-39 | "Select all" before all pages are read picks only the loaded rows. | Paging. | T-UI (long list) | WO-3 |
| B-40 | The audit entry holds chat titles or message text. | Copy from the pick. | T-SHARE (audit holds counts only) | WO-2A-1, WO-2B-1 |
| B-41 | A log line prints the share file, a chat title, message text or a member name. | Debug logging. | **T-LOG** | all host orders |
| B-42 | Typing marks for a closed main chat show to others, or a scoped member's client sends them. | Client events have no gate (CP-032). | T-GATE (typing) | WO-2B-2, WO-2A-2 |
| B-43 | The branch route copies messages of a hidden chat into a new thread that the sharee started. | Branch keeps content. | T-GATE (branch is closed) | WO-2A-2, WO-2B-2 |
| B-45 | `POST /v1/agents/:agent/messages` with a `taskId` writes into a thread that is not picked, because the rule was `main`. | The body field is optional and easy to miss. | T-GATE | WO-2A-2, WO-2B-2 |
| B-46 | A generated file (Rust `generated_attachments`) has no message; the attachment rule opens it for everybody or closes it for the sharee's own chat. | Third source in `resolve_attachment`. | T-GATE (generated file) | WO-2B-2 |
| B-47 | The page tells the owner that Strict hides other chats, but the agent reads its own session files. Or the database file is readable under Strict. | The sandbox lets the provider read its state folder. | T-SESSION (asserts, see §3); T-UI asserts that `pick.notice.sessions` shows for a `chat` entry at every lock level | WO-2A-1, WO-2B-1, WO-3 |
| B-48 | The desktop sends a request that the host refuses for a scoped agent and shows a raw error. | The agent view makes many calls on open (`05-screens.md` S-14). | T-UI (no error toast; the request log) | WO-3, WO-4 |
| B-49 | An entry takes away a role grant (chats or level) and the page did not warn. Or the entry does not win: a role grant shows all chats, or gives a higher level than the entry (`view` with all chats and a `manage` role must give `view`). | Order of the rule table; a "highest of" with agent access. | T-CASES (all rows of rules 9 and 11; the script's check P1); T-UI (warnings `takesAway`, `takesAwayLevel`) | WO-2A-1, WO-2B-1, WO-3 |
| B-50 | A sharee gets the remote screen, or the page does not warn when every member has it. | The route names no agent. | T-REMOTE | WO-2A-1, WO-2B-1, WO-3 |
| B-51 | A `prefs` event or a prefs route loses the scoped agent (sidebar pin, colour, notification level vanish) because the hidden set with scoped agents was used. Or a `request` event (`agent-input-resolved`) of a chat in scope does not arrive and the prompt stays on the screen; or it arrives for a chat that is not picked. | One set for two jobs; the resolve event has no chat. | T-EV (prefs events arrive for a scoped agent; a resolve arrives for a picked chat and not for another chat; `message-pins-changed` never arrives for a scoped agent) | WO-2A-2, WO-2B-2 |
| B-52 | One send site of `runtime-snapshot` skips the filter. TS has 2 encode places and 6 triggers; Rust has 1 function with 3 callers and the broadcast (`03-connection-map.md` CP-224). | Sent outside the broadcast. | T-CANARY (reads the snapshot at each trigger of CP-224) | WO-2A-2, WO-2B-2 |
| B-53 | The desktop keeps downloaded attachments of a chat after access ended. | `RemoteAttachmentCache` is keyed by server and attachment. | T-UI (after an unshare, the cache has no entry of the server: `forget(serverId)` was called) | WO-4 |
| B-54 | An agent in a shared chat reaches another agent whose main chat a reader cannot read, and brings its content back. | `#reachableAgents` / `reachable_agents` ask only the requesters' level. | T-TOOLS cases 3, 4, 5 | WO-2A-3, WO-2B-3 |
| B-55 | A thread report puts the answer of a thread into a main chat that a person reads who cannot read the thread. | `taskReportText` copies the turn answer. | T-TOOLS case 8 | WO-2A-3, WO-2B-3 |
| B-56 | The carried audience is lost at a restart and the turn runs with no limit. | It is kept in memory. | T-TOOLS case 5 | WO-2A-3, WO-2B-3 |
| B-57 | An `error` event with no agent id carries failure text to a person with a scoped agent. | The event names no agent. | T-EV (an `error` with no agent id does not arrive for Ben and arrives for a plain member) | WO-2A-2, WO-2B-2 |
| B-58 | The host merges a person's own entry with the Everyone entry: the level of one with the chats of the other (own `chat` with a pick plus Everyone `view` all gave `chat` on all chats). | A "highest" and a "union" over two entries. | T-CASES (script check P1, per chat; the named rows "not merged", "not opened by Everyone") | WO-2A-1, WO-2B-1 |
| B-59 | An own entry is removed and the person silently gets more through Everyone. Or the owner cannot hide a started chat of a person who has only Everyone. Or Everyone changes to `view` and the person can still write in a started chat. | The own entry replaces Everyone; started chats follow the deciding entry. | T-UI (warning `fallsBack`; the part `startedPart`); T-START (Q-17, each row) | WO-2A-1, WO-2B-1, WO-3 |
| B-44 | Two Rust builders use one target folder; a build breaks or tests run old code. | Shared `target`. | **C-TARGET** (`07-work-orders.md` §2 rule 3): a command that must print `ok` before each cargo command | all Rust orders |

## 3. The tests

Where tests live (repo rules, `AGENTS.md` "Tests", V): TypeScript tests are **E2E scripts** under `scripts/`, added to
`scripts/ci-e2e-suites.ts`. Vitest is allowed only for the protected areas; of this plan only **preload decoding**
(T-IPC) is one. Rust tests are `crates/*/tests/*.rs`.

| Test | Proves | TS host | Rust host |
|---|---|---|---|
| T-CASES | (a) Pure: `effectiveAccess` / `effective_access` gives the level, scope, `main` and tasks of **each of the 25920 rows** (the test walks the inputs in the file's order and reads one letter per row) of `scripts/fixtures/project-sharing-cases.json`. (b) Served: the rows of rules 7 to 11 through the real routes (`GET /v1/agents` and one chat read). (c) The `other` cases and the save cases. | (a) and (c) in `scripts/project-sharing-e2e.ts` by a direct call of the function; (b) there too: starts a TS host (as `scripts/team-api-routes-e2e.ts` does), sets each state, asks as each member. | (a), (c): `crates/host-admin/tests/project_shares.rs`; (b): `crates/host/tests/project_sharing.rs`. The same JSON file. |
| T-RULES-EQ | The two rule files are byte-equal. | in `project-sharing-e2e.ts` | `crates/team/tests/project_sharing_scope.rs` |
| T-COMPLETE-R | Every route string of search R1a and R1b has a decision in `scripts/fixtures/project-sharing-decisions.json` (`03-connection-map.md` R2.4). A string with no decision fails the test. Every `rule` decision has a row in the rule file, and the reverse. | `scripts/project-sharing-canary-e2e.ts` | `crates/host/tests/project_sharing.rs` |
| T-COMPLETE-E | Each event type of search E0 is in exactly one list of the rule file. Each direct send function (`#send…` in `team-api-server.ts`; each `EventTarget::` use) is named in the decision file. | same | same |
| T-CANARY | See §4. | `scripts/project-sharing-canary-e2e.ts` | `crates/host/tests/project_sharing_canary.rs` |
| T-CAP | The host advertises `project-sharing-v1` exactly when the 4 routes answer. Before the host work order: not advertised, and the routes answer 404. | in `project-sharing-e2e.ts` | in `project_sharing.rs` |
| T-OLD | A client without the capability: shared projects absent from `list`, `activity`, `search`; scoped agents absent from `GET /v1/agents`; `full` shared agents present; the `projects-changed` event holds the member's own projects, complete. Also run `bun run test:team-legacy-clients` and `bun run test:team-protocol-v10`. | in `project-sharing-e2e.ts` | in `project_sharing.rs` |
| T-EV | After a share, a level change, a pick change and an unshare, the right members get `project-sharing-changed`, a complete `projects-changed` and `agents-changed`; a scoped member gets events only of chats in scope. | in `project-sharing-e2e.ts` | in `project_sharing.rs` |
| T-EV-CACHE | Two scoped members with different picks, connected at once, each get only their chats. | in `project-sharing-e2e.ts` | not needed (no shared cache; the test still runs in `project_sharing.rs`) |
| T-ENCODE | Each event type that the host can send is encoded for a client that has its capability. A type that the encoder returns nothing for fails the test. | - | `crates/host/tests/events.rs` (exists; add the case) |
| T-WEBRTC | The new event and `projects-changed` reach a client over WebRTC. | `bun run test:team-webrtc-wire-parity` gets the case | `crates/team-webrtc` test of `encode_event`; `crates/servers` test of the client decoder |
| T-PUSH | A turn ends in a chat out of scope: no push and no Live Activity for the scoped member. In scope: one push. Unknown chat: none. | in `project-sharing-e2e.ts` with the fake push sender (U: the existing fake; the builder reads `scripts/` for `push`) | `crates/agent-host/tests/` push test |
| T-TOOLS | The audience rule (`01-design.md` §4.5). Setup: project with agents g1 (threads t1, t2) and g2 (thread t3); Ben has a pick {t1}; each unpicked chat holds an own secret word. Cases: (1) in t1, `history_search` and `history_read` never return a word of t2 or of g1's main chat: for Ben's turn, for the **owner's** turn, for a routine run and for a steered turn (no delivery); the answer ends with the added line. (2) In t2 (not shared) the owner's search finds everything, as today. (3) **Two agents**: in t1, `list_agents` does not list g2 and `send_message` to g2 is refused, for Ben and for the owner. (4) After g2's main chat is picked for Ben: the send works; g2's turn has Ben in its audience; g2's `history_search` does not return the word of t3; the reply in t1 does not hold it. (5) The carried record is removed (as after a restart): g2's turn is limited for every limited person of g2. (6) `message_task` from t1 to t2: "unknown thread". (7) `start_task` in t1 in a turn that **Ben's own message** caused: the new thread is in Ben's started record, in nobody else's, and no entry changed. (10) `start_task` in t1 in a turn that the **owner's** message caused, in a routine run, and in a turn that an agent message caused: no started record changes; Ben cannot open the thread (404). (11) For case 10, Ben reads t1 over the routes and the events: the title and the text of the thread are not there (canary word in the title and in the answer), and the report shows the fixed text; the owner sees the title. (8) A thread that Ben cannot read reports into a main chat that Ben reads: the fixed text, not the answer; the stored message keeps `senderTaskId`; T-UI: the owner sees the button "Open thread" and it opens the thread, Ben sees no button, and the line `pick.mainChatReports` shows when the owner ticks a main chat. (9) A subagent call (a thread id with a parent) gets the limits of the parent's chat. **One home per host.** | `scripts/project-sharing-tools-e2e.ts` (WO-2A-3) | `crates/agent-host/tests/tools_router.rs` (WO-2B-3) |
| T-FALLBACK | With no share store, and with a share file that does not decode: no project level and no scoped access for any member; the capability is not advertised without the store. | in `project-sharing-e2e.ts` | `crates/host/tests/project_sharing.rs` |
| T-GATE | Body-carried agent id; indirect ids (attachment, request, turn); a delivery id that is not in the main queue; `taskId` of a closed thread on `POST …/messages`; typing; branch and reactions closed. | in `project-sharing-canary-e2e.ts` | in `project_sharing.rs` |
| T-PERM | The permission table of `01-design.md` §5, one request per cell, for owner, admin, `view`, `chat`, `manage`, stranger. | in `project-sharing-e2e.ts` | in `project_sharing.rs` |
| T-NOROOT | A member with no projects folder reads a shared project. | same | same |
| T-EXPL | Explorer read with `view`; write refused below `manage`. | same | same |
| T-SHARE, T-TRUST, T-STALE, T-LEAVE | The 4 new routes and each error of `02-contracts.md` §3. Audit rows hold names and counts only. | same | same |
| T-START | Each row of `04-sequences.md` Q-17, and: a chat that a sharee starts is in that person's started record; **no entry changed and the revision is the same**; the sharee reads it; another shared person does not; after the owner unticks it (hidden mark) the sharee gets 404, also a person with only Everyone; after Everyone changes to `view` the person reads the started chat and a send is refused; after the last deciding entry goes the record is dropped; the 2001st start is refused. The agent-started part is in the T-TOOLS files. | `scripts/project-sharing-e2e.ts` | `project_sharing.rs` |
| T-END | Unshare during a running turn: the turn of the sharee stops; a turn with a second requester goes on; queued messages go; approvals answer 404; the start-up sweep. Also for delete, archive, agent move, member removal. | same | same |
| T-OWNER-CACHE | After a share change the next project event goes by the new state. | - | in `project_sharing.rs` |
| T-APPROVE | A `chat` sharee answers an approval of a chat in scope; not one of a chat out of scope; not an `ownerOnly` one. | same | same |
| T-DOWN | Start the old build's schema check on the database after the feature ran: no schema change. Start a host with the file present and the feature code absent (the commit before WO-2): it starts and gives no share access. | manual step in `08-two-computer-test.md` and `bun run test:projects` | `crates/db` migration tests stay green |
| T-IPC | Preload decoders: valid, missing `sharing`, wrong `sharing`, unknown extra field. | Vitest `src/preload/project-decoding.test.ts` (protected area) | - |
| T-RECON | Change a share while the sharee's client is disconnected; reconnect; the list is right with no restart. | `scripts/project-sharing-ui-e2e.ts` | - |
| T-UI | The screens of `05-screens.md` on a **joined** server and on the local server: share, pick, long list (1000 threads), stale banner, S-9, S-10, S-11, S-12, audit rows, no error toast when a scoped agent opens. | `scripts/project-sharing-ui-e2e.ts` (pattern: `scripts/side-panel-joined-server-e2e.ts` of `fix/side-panel-options`) | - |
| T-DIFF | Two host states, A and B. They differ **only** in chats that are not picked for Ben: B has 50 more messages, 3 more threads, 2 pins, 1 queued message, 1 unread mark and other titles there. Ben runs the same fixed list of requests (every `rule`, `walk` and `project` route) and listens to the events of the same owner actions in open chats. Every answer body and every event must be **byte-equal** between A and B, after removing time stamps and ids that the test lists by name. | `scripts/project-sharing-canary-e2e.ts` | `crates/host/tests/project_sharing_canary.rs` |
| T-REMOTE | With `remoteControlAccess` `owner` and `admins`: a sharee gets 403 `error.remote.controlNotAllowed` on the remote screen routes. With `members`: `sharing/get` has `exposure.remoteScreenAllMembers: true`. | `scripts/project-sharing-e2e.ts` | `project_sharing.rs` |
| T-LOG | After T-CANARY and T-SHARE the test reads the whole host log of the run. It must not hold the canary word, the open word, a chat title of the fixture, a member display name of the fixture, or a line of the share file. | `scripts/project-sharing-canary-e2e.ts` | `project_sharing_canary.rs` (captures `tracing` output) |
| T-PROJ | Outside shared chats nothing changed for an owner: projects, agents, and tools in a chat that nobody else reads work as before. (In a chat that the owner shared, the audience rule limits the owner too; that is T-TOOLS cases 1 and 3.) | the existing `bun run test:projects`, `bun run test:team-api-routes` | the existing `crates/host/tests/*.rs` |

### T-SESSION (run first, before WO-2B-1 step 5)

Question: under each lock level, can the confined provider process read (a) its own earlier session files, (b) the
app's database file?

1. Rust, new test `crates/agent-host/tests/lock_session_files.rs`, macOS only (`#[cfg(target_os = "macos")]`): for the
   providers `claude`, `codex` and one confined-process provider, and for the levels Strict and Normal, build the
   spawn target with `confine_spawn_target` for `/bin/cat <file>`; run it; record exit code and output for two files
   made by the test: `<provider state folder>/projects/other-chat/secret.jsonl` and `<temp user data>/codebot.db`.
   Where `lock_strategy` answers `Refuse` or `Container`, record that and do not run.
2. TS: add the same two reads to `scripts/folder-lock-confinement-e2e.ts` (`bun run test:folder-lock-confinement`).
3. It writes `.codebot-build/lock-session-files/report.json` with one row per provider and level: "session file
   readable: yes/no", "database readable: yes/no".
4. It **asserts** three things. (a) Under Strict the database file is **not** readable for every provider that is
   not refused. (b) The i18n key `pick.notice.sessions` exists. (c) **The session file result equals the expected
   table** in the test: `claude`, Strict and Normal: readable **yes** (read in `seatbelt_read_rules` and
   `confine_spawn_target`: the provider's folders are in the readable list). For `codex` and the other provider the
   builder writes the value of the first run into the table and names it in the report. When a later run differs from
   the table, the test fails: the page text and `01-design.md` §6.2 point 4 must then be checked again.

Owners of the files: `crates/agent-host/tests/lock_session_files.rs` belongs to WO-2B-1;
`scripts/folder-lock-confinement-e2e.ts` belongs to WO-2A-1.

Safe behaviour, decided now: the page shows `pick.notice.sessions` for every `chat` and `manage` entry at every lock
level, and the trust gate stays as designed. Only a "no" for a provider under Strict, on both hosts, allows a later
change of the text. A "yes" for the database file under Strict is a bug of the folder lock: stop and report.

## 4. T-CANARY, exact

Setup: one host. Owner Olga. Members Ben (scoped) and Cy (no share). Ben also has `view` on g1 through a custom role of `agent-access-v1` that only Ben has, so that the test proves that the pick wins. Project p1 with agent g1. Chats: main chat of g1,
thread t-open (picked for Ben), thread t-secret (not picked). Ben's entry: `chat`, picked, `main: []`,
`tasks: [t-open]`.

Put the word `OPEN-<random>` in one message of t-open. **Positive control: every `rule` route and the event stream must
give Ben this word where Olga gets it. A test where Ben reads nothing proves nothing.**

Put the word `CANARY-7f3a91` (make it at run time) in t-secret and in the main chat, in each of these places:

1. a user message and an agent answer;
2. the thread title of t-secret;
3. an attachment name and the content of a text attachment;
4. a queued message;
5. a pending approval text and a pending prompt;
6. a pinned message;
7. a step detail of a turn;
8. a wait and a goal, where the fake provider can make one;
9. a browser tab title owned by t-secret, where the test host has a browser port.

Then, as Ben, with the capability:

1. Call **every** route of the rule file with every id that Ben could know or guess: g1, t-secret, the main thread id,
   the ids of the attachment, the turn, the delivery, the request, the message, taken from Olga's view.
2. Call every other route string of search R1 that does not need the admin role, once with `agentId: g1` in the body and
   once with g1 in the path where the path has a place for it. Expect 404 or a body without the word.
3. Listen on the event stream (WebSocket; on the Rust host also WebRTC) while Olga writes in t-secret and in the main
   chat, renames t-secret, pins, queues, answers the approval, and ends a turn.
4. Read the push and Live Activity sink of the test.

The agent's tools are not part of this test: they are T-TOOLS, which belongs to the tool work orders.

Pass: the canary word is in no response body, no event and no push; the open word is in each place where it must be. And the same calls by Olga **do** find the
word in each place (else the test proves nothing).

Then the same as Cy (expect: g1 not found anywhere), and as Ben without the capability (expect: as Cy).

The test writes `.codebot-build/project-sharing-canary/report.json`: one line per call with route, status, and
"word found: yes/no".

Known and accepted: the word can come back through a **memory** or a **file** (`01-design.md` §6.2). The test does not
put the word there.
