# 01. Design

Marks used in this set: **(V)** I opened the file and line at `caf04a496`. **(S)** from a scout report, not opened by
me. **(U)** unverified.

## 1. What exists today (short; the full list is in `03-connection-map.md`)

1. Two hosts ship. Mac and Windows run the Rust host; Linux runs the TS host (`docs/codebot/releases.md:22-29` V).
   Each host change is made twice. The renderer and `packages/contracts` are common. The phone is in another
   repository (`README.md:22-38` V).
2. Agent access levels exist: `none`, `view`, `chat`, `manage` per member and agent. TS `agentAccessLevel`
   (`src/main/agent-access-store.ts:38-54` V), Rust `level` (`crates/host-admin/src/access.rs:238-260` V). The default
   for a plain member is `none` (`agent-access-store.ts:46` V); `docs/architecture/servers.md:1711` wrongly says
   `manage`.
3. Each host has one level function: TS `TeamApiServer.agentLevel` (`src/main/team-api-server.ts:2842-2847` V), Rust
   `TeamAgents::level` by `AppAgents` (`crates/core/src/channels/host/team_routes.rs:87-92` V).
4. Each host has one place that hides agents of level `none`:
   - TS request gate: path `/v1/agents/<id>` and query `agentId` / `botId` (`team-api-server.ts:1264-1273` V); response
     and event strip by agent id (`hiddenAgentView`, S).
   - Rust request gate `require_visible_target`: the same three places only (`crates/host/src/api_routes/mod.rs:769-786`
     V); response strip `hidden_agent_view` for JSON below 400 (`mod.rs:571-577` V); event strip `member_view`
     (`crates/host/src/api_events.rs:360-365` V).
   - Neither gate looks at the request body, or at ids that name an agent indirectly (task, request, attachment).
5. A project has one `ownerId` and no share list (`crates/db/src/project_migrations.rs:9-86` V). Project routes let a
   member use only projects that they own (`crates/host/src/api_routes/projects.rs:177-202` V,
   `src/main/team-api/route-projects.ts:107-118` V). `add-agent` is **admin only** on both hosts
   (`projects.rs:317-325` V, `route-projects.ts:174-179` V).
6. There is no access rule per chat anywhere. `view` reads every chat of the agent.
7. A chat is identified like this:
   - Main chat: by the agent only. Its thread id is `AgentSummary.threadId` (S). Routes: `/v1/agents/<id>/conversation…`
     (`src/main/team-api/route-agent-conversation.ts:45-118` V; `crates/host/src/api_routes/agents.rs:534-561` V).
   - Thread: `taskId` in the body, with `agentId` (`route-agent-tasks.ts:55-89` V, `threads.rs:208-370` V). Each
     `AgentTask` has `id` and `threadId` (`packages/contracts/src/ipc-agent-tasks.ts:75-95` V).
   - A project chat is a thread; it carries `taskId` and `threadId` (`ipc-projects.ts:400-416` V). The main chat is not
     a project chat (S).
8. The member who made a thread is not stored in the database (S). Each message stores its sending member; a task has
   requester ids in the mailbox (`src/backend/agent-tasks/agent-tasks.ts:909` V: `taskRequesterIds`).
9. The answer of a thread is copied into the agent's main chat as a report (`agent-tasks.ts:905-913` V).
10. The agent has tools that read all of its own chats: `history_search`, `history_read`
    (`src/backend/agent/codebot-tool-router.ts:821-880` V; Rust `crates/agent-host/src/tools/history.rs:33` V). They
    have no member check. The member ids of the running turn are available there (`#memberRequesters`,
    `codebot-tool-router.ts:3182-3193` V; Rust `member_requesters`, `tools/turn.rs:81` V).

## 2. The share

One entry per member, and one optional entry for Everyone, per project:

```
level:  view | chat | manage
chats:  all            every chat of the project's agents, also chats made later
      | picked         main: the agents whose main chat is picked
                       tasks: the picked threads (task ids)
```

Rules:

1. A new entry has `chats = picked` with nothing picked. This is the safe default: not shared until picked.
2. `manage` needs `chats = all`. A manager edits memories and instructions, which come from all chats. The host
   refuses `manage` with `picked` (400 `error.project.sharingManageNeedsAllChats`). The page disables the choice.
3. For each person **exactly one entry decides: the person's own entry when it exists, else the Everyone entry. The two are never merged.**
   The Everyone entry applies only to people with no own entry. So an own entry that is narrower than Everyone is
   really narrower. The page says: "This person's own settings replace the settings for everyone." When an own entry
   is removed and an Everyone entry exists, the person falls back to Everyone; the page warns when that gives more.
4. **Chats that a person started** are kept in a separate record for that person and project (`started`), never in
   an entry. **Starting a chat never creates or changes an entry.** A started chat counts only while a deciding entry
   (own or Everyone) applies to the person, and only when the owner has not hidden it. The person's chats are then:
   the picks of the deciding entry **plus** the person's own started chats that are not hidden. A started chat adds
   only itself; the level is always the level of the deciding entry (with `view` the person reads their started
   chats and cannot write). When the deciding entry changes or goes, this applies at once; with no deciding entry,
   rule 7 applies and the started chats count for nothing.
5. The owner hides a started chat with the untick on the chat page. The host stores a **hidden mark** in the same
   record, so that no own entry is needed, also for a person who has only the Everyone entry. One person's started
   chats are never visible to another shared person, unless the owner picks them. A thread that an **agent** starts
   is recorded as started only for the shared person whose **own message** caused the turn (a member who sent a message of that turn in that chat and is limited on the agent). A thread that comes from the owner's message, a routine or
   another agent's message stays unshared until the owner picks it: chats made later are not shared.
6. Archived project: no share gives access, and a person with an entry stays closed on its agents (a role grant
   does not open them again). Restore brings the shares back.
7. Server owner and admins are never in a share. They have everything.

### Decisions and reasons

| Question | Decision | Reason |
|---|---|---|
| What is ticked by default? | Nothing. | The user's rule: a chat that is not picked is not readable. |
| A person who already has access to an agent through a role, the Everyone role, or as its maker | **The owner's choice wins.** Once a project entry applies to them, the entry decides the chats and the level on the project's agents: with a pick only the picked chats and at most `chat`; with all chats the level of the entry. The page warns before the save (S-1, `takesAway`). | The user's decision of 2026-12-16: the owner's pick always wins for a shared person. |
| Chats made later by the owner or another person | Not shared, unless the entry is "all chats, also new ones". | A new chat can hold anything. |
| Chats that the sharee starts | Kept in the person's started record, not in an entry. They count while a deciding entry applies. The owner can hide each one; then it is hidden from that person too. | The user's decisions: the user selects; a copy of an entry would keep old access. |
| Threads that an agent starts from a picked chat | Added to each entry that holds the source chat. | The work was done in a chat that these people read. |
| Where does a sharee write? | In a picked chat when their level is `chat`. Or in a new chat that they start. Never in the main chat unless the owner picked it. | The main chat holds the owner's history. |
| Later changes of the pick | At once. A chat that is unticked goes from the sharee's lists; their running turn in it stops. | Same rule as the end of a share. |
| Different picks per person and for Everyone | Yes. | Same data shape. |
| Hide part of a long main chat? | No. A chat is shared whole or not at all. | The user said "chats". |

## 3. Level and chat scope (the two answers of the host)

The host answers two questions for a member and an agent: the **level** (`none`, `view`, `chat`, `manage`) and the
**scope** (`none`, `full`, or `scoped` with `main` yes or no and a set of task ids). One function gives both:
`effectiveAccess` (TS), `effective_access` (Rust).

Inputs:

| Input | Values |
|---|---|
| who | server owner, admin, owner of the agent's project, plain member, not in the member list (or disabled) |
| place | the agent is in an active project, in an archived project, in no project |
| file | the share file reads, does not decode (`damaged`), or the host has no project index yet (`noindex`) |
| own entry | the member's own entry in that project: none, or level and `all` or a pick |
| Everyone entry | the project's Everyone entry: none, or level and `all` or a pick |
| **deciding entry** | worked out from the two rows above: the own entry when it exists, else the Everyone entry, else none. Never a mix. |
| agent access | the answer of today's `agentAccessLevel(member, agent)`: roles, the Everyone role, the maker rule |
| capability | the client sent `project-sharing-v1`, or not |
| started | a chat that this person started in the project: none, one that is visible, one that the owner hid |

**The rule table. The first row that matches decides. Nothing else decides.**

| # | When | Level | Scope |
|---|---|---|---|
| 1 | The member is not in the member list, or is disabled | `none` | `none` |
| 2 | Server owner or admin | `manage` | `full` |
| 3 | The host has no project index | `none` | `none` |
| 4 | The agent is in no project | agent access | `full`, or `none` when the level is `none` |
| 5 | The member owns the agent's project (active or archived; file good or damaged) | `manage` | `full` |
| 6 | The share file is damaged | `none` | `none` |
| 7 | No deciding entry (no own entry and no Everyone entry in the agent's project) | agent access | `full`, or `none` when the level is `none` |
| 8 | The project is archived (a deciding entry exists) | `none` | `none` |
| 9 | The deciding entry has `all` | the level of the **deciding entry** (agent access and the other entry are not used) | `full` |
| 10 | The deciding entry is a pick, and the client has no capability | `none` | `none` |
| 11 | The deciding entry is a pick | the level of the **deciding entry** (never above `chat`; agent access and the other entry are not used) | `scoped`: `main` = the deciding entry holds this agent in `main`; tasks = the tasks of the deciding entry **plus** the person's started chats that are not hidden |

Notes on the rows:

- Row 3: the host builds the index (`agentId -> projectId`, `projectId -> { ownerId, archived }`) at start-up, before
  the Team API accepts a request, and again on each project change. So row 3 is a guard for a fault, not a normal
  state. An agent is in at most one project (`addAgent` in `src/backend/projects/project-service.ts` takes it out of
  its source project).
- Row 5: a project owner gets `manage` on an agent that an admin put into their project. The changelog says so.
- Row 6: one rule everywhere for a damaged file. The host does not know the picks, so it cannot know which role grants
  a pick had narrowed. Every plain member is closed on every agent that is in a project until the list is saved again.
- Row 7: a member with **no** entry keeps today's behaviour exactly, also in an archived project.
- Row 8: an archived project gives nothing through a share, **and an entry still narrows**: a role grant does not
  open the agent again while the project is archived.
- Rows 8 to 11 use the deciding entry only. An Everyone entry with `all` does **not** open anything for a person
  whose own entry is a pick. Example: own entry `chat` with a pick {main, t1}, Everyone `view` with all chats: the
  answer is `chat`, scoped, {main, t1}. Own `view` with nothing picked, Everyone `view` all: `view`, scoped, nothing.
- Rows 9 and 11: **the owner's choice decides** for every person with an entry who is not owner, admin or project
  owner: the chats **and** the level. Roles, the Everyone role and the maker rule are not used, also for an agent
  that the person made (the user's decisions of 2026-12-16). Example: own entry `view` with all chats, a role gives
  `manage`: the answer is `view`, all chats. So an entry can take access away; `sharing/get` tells the page who is
  affected and with which level (`exposure.otherAccess`), and the page warns before the save.
- `fixtures/make-cases.py` checks these principles over all 25920 rows and fails when a rule breaks one: (P1) for **each single chat**, a shared person gets exactly the level that the deciding entry gives on that chat
  (never more in any state), the Everyone entry never changes the answer of a person with an own entry, and agent
  access never changes the answer of a shared person; (P2) owner and admins are never reduced; (P3) archived, damaged file, no index and an old client never open
  anything for a person with an entry; (P4) a person with no entry keeps exactly today's access, except rule 6
  (damaged file) and rule 3 (no index); (P5) a project owner is never reduced in their project; (P6) a started chat counts for nothing without a
  deciding entry. P1 also holds: a started chat adds only itself, never a level and never another chat; a hidden
  started chat changes nothing.
- `scope == none` exactly when `level == none`, in every row.
- An older build ignores the share file. Then an entry no longer narrows a role grant (accepted by the user; the
  changelog says so).

**The case file.** `plans/019-project-sharing/fixtures/project-sharing-cases.json` holds **all 25920 combinations**
of the 8 inputs (5 × 3 × 3 × 6 × 4 × 4 × 2 × 3) in a compact form (29 KB): the inputs with their values in a fixed order,
26 different answers (level, scope, `main`, tasks, rule row) with one letter each, and one string of 25920 letters.
`fixtures/make-cases.py` made it from the table above; it is the reference for the reviewer, **not** code to port.
WO-1 copies the JSON file to `scripts/fixtures/project-sharing-cases.json`. Both hosts run every row against
`effectiveAccess` / `effective_access` (T-CASES). Rows per rule: 1: 5184, 2: 10368, 3: 3456, 4: 2304, 5: 2304, 6: 1152,
7: 48, 8: 552, 9: 312, 10: 120, 11: 120.

## 4. The scope gate (how a chat pick is enforced)

The hosts have about 740 route strings and 61 event types. A check added by hand to each one would miss some. The gate
turns the problem around:

> For a scoped member, a scoped agent is **hidden** everywhere, as an agent of level `none` is today.
> A short allow-list names the routes and events that open again, each with a chat rule.

**What "closed by default" covers, exactly:**

1. A request that **names** a scoped agent (path, query `agentId` or `botId`, a body field that the handler checks,
   or any JSON string of the body through the second net) is closed unless it has a rule row.
2. An answer or event that holds a JSON object with the `id` or `agentId` of a scoped agent loses that object, unless
   a rule row keeps it.
3. It does **not** cover a route or event that names no agent and whose answer holds no such object: a file
   download by id, a text answer, the remote screen, a list keyed by another id. Each of those has its **own
   decision** in `03-connection-map.md` §6.4 (routes) and §7.2 (event send paths), with a test.
4. A guard makes a forgotten one fail a test: the file `scripts/fixtures/project-sharing-decisions.json` holds one
   decision for **every** route string of search R1 and every event type and every direct send function. T-COMPLETE-R
   and T-COMPLETE-E fail when the code has a route string, an event type or a send function that the file does not
   name.

The allow-list is one JSON file, `project-sharing-scope.json` (`02-contracts.md` §7). Both hosts read the same bytes.
Its rows are the tables R2 and E1 of `03-connection-map.md`.

### 4.1 Request gate: the existing hidden set

Each host already has one function that makes an agent invisible for a request, and everything else reads its result:

| | TS host | Rust host |
|---|---|---|
| The set | `hiddenAgentIds(protocol, capabilities, member)` in `src/main/team-api-server.ts` | `AgentView::hidden_ids` in `crates/host/src/api_routes/agent_view.rs` |
| Central check (path agent, query `agentId`, `botId`) | the block after `#requestContext` in the request handler | `require_visible_target` in `api_routes/mod.rs`, called in `route()` before any module |
| Body agent | each handler: `hiddenAgentIds.has(agentId)` | each handler: `view.hidden.contains(&agent_id)` |
| Response | `hiddenAgentView` (`team-api/provider-visibility.ts`) | `hidden_agent_view` (`api_routes/hidden_view.rs`) |
| Events, push | the broadcast and `PushNotificationService` take the same set | `blocked_for`, `member_view`, `still_reaches` (`ports.hidden_agents`) |

The rule of this plan:

1. Work out the member's scoped agents (`S`).
2. Find the rule row of the request (method and path pattern).
3. **Put every agent of `S` into the hidden set, except the agent that the rule row opens.** All the code of the table
   above then closes the request with no new code: 404 `error.team.agentNotFound`.
4. On a rule row, run its chat check. A failure answers 404 `error.project.chatNotShared`.
   - `main`: the scope must include the main chat. With `queueIds`: each delivery id of the body must be in the agent's
     queue list (the agent queue holds only main-chat messages).
   - `task`: the body field with the task id must be in the scope. `nullIsMain`: null or absent means the main chat.
   - `create`: needs level `chat`. The host records the new thread in the caller's started record (`addStarted`).
   - `byId` `turn`: the host finds the thread of the turn. It must be in the scope.
   - `list`: allowed; a named filter cuts the answer.
   - `agent`: allowed; the route has no chat content.
   - `resolve`: the route names no agent but an attachment or a request. The host finds the owner agent and chat. A
     hidden agent, or a scoped agent with a chat outside the scope, answers 404.
5. Second net: on a route with no rule row, a JSON string anywhere in the body that equals an id of `S` answers 404.
   The scan stops at 50 000 nodes and then refuses the request.

### 4.2 Response filter

1. Off the rule rows nothing is needed: the existing response walk drops every JSON object whose `id` or `agentId` is
   hidden, and the scoped agents are in the hidden set.
2. On a `list` row the named filter runs: tasks, pins, prompts, search results and read states outside the scope are
   removed; `preview` is `""` and `updatedAt` is `null` in the agent summary when the main chat is closed. A `total`
   is the number of rows returned. Filter before paging.
3. A raw answer (a file download) is not filtered; its route has the rule `resolve`.

### 4.3 Event filter

For each connection of a member with scoped agents, each event of a scoped agent goes by table E1. **The rule is
looked up first; only an event type with no rule uses the hidden set with the scoped agents in it.**

- `thread`, `task`: the event passes when its chat is in the scope.
- `mainOnly`: passes when the main chat is in the scope.
- `snapshot`: lists inside the event are cut.
- `ids`: passes as it is. Only `usage-limit-reached` has this rule: it is about the agent, not about a chat.
- `request`: `agent-input-resolved` and `browser-takeover-resolved` hold a request id but no chat. The host keeps a
  small map `requestId -> threadId` in memory; it fills the map when a `prompt`, `approval` or
  `browser-takeover-requested` event passes the broadcast (those hold the thread) and removes the entry at the
  resolve. The resolve event passes only when that thread is in the scope. An id that is not in the map: dropped.
  The client then clears the prompt at the next `runtime-snapshot`. No wire change.
- `message-pins-changed` holds only an agent id, so it tells about activity in every chat of the agent. It is
  **dropped** for a scoped agent. The client reads the pins again when it opens a chat and after its own pin action.
- `error`: with a scoped agent id it is dropped. With **no** agent id it is dropped for every connection whose member
  has at least one scoped agent or is closed by a damaged file: its `message` is free text of the failure
  (`#reportFailure` in `src/backend/agent-service.ts` only redacts secrets) and the host cannot tell which agent it
  is about. Other members get it as today.
- `prefs`: the member's own preference lists (levels, colours, sidebar). They are built with **today's hidden set,
  without the scoped agents**, so the entry of a scoped agent stays.
- No rule: the scoped agent is treated as hidden for this event.

Events are also sent by functions outside the broadcast (`03-connection-map.md` §7.2). Each has a decision there.

The TS host caches encoded events by a key that holds the blocked agents. The key must also hold the scope of the
member, or one member gets the payload of another.

### 4.4 Push and Live Activity

Push already asks the hidden set, so a scoped agent gets no push by default. A push is sent only when the host knows
the chat of the event and it is in the scope. Live Activity text for a scoped agent is left out when the turn has no
thread (`#threadId` in `live-activity-push.ts`; `side_thread_of_turn` in `crates/agent-host/src/live_activity/mod.rs`).
The summary mode of the Live Activity (since `525aaa469`: `#summaryView`, `live_activity/summary.rs`) counts all working
agents and names no chat: a scoped agent is left out of it.

### 4.5 The agent's own tools: the audience rule

The user's rule (2026-12-16): **what an agent may read or quote is limited to what every person who can read the chat
where the answer lands may read. This follows the request through every step**: another agent by `send_message`,
subagents, threads, routines and reports.

Today (read in the code): `#memberRequesters` / `member_requesters` give the members who asked for a turn; an agent
message carries them on as `requesterIds`; `#reachableAgents` / `reachable_agents` let an agent reach another agent
when every requester has level `chat` on it (`personAgentLevel` → `HostService.channelPersonAgentLevel` → the host's
`agentLevel`). A turn with no matching delivery has no requester, and then nothing is limited. History tools use no
requester at all.

**Words**

- *Limited person for agent G*: a plain member whose scope on G is `scoped` (rule row 11).
- *Can read chat X of G*: scope `full`, or `scoped` with X in the scope.
- *Audience of a turn* of agent G in chat T = the members who can read T of G
  ∪ the member requesters of the turn (as today)
  ∪ the **carried audience** of each agent message that the turn answers.
- *Carried audience*: when a turn makes the host send a message (`send_message`, `start_task`, `message_task`, a
  thread report, the release of held requests), the host records the audience of that turn for the new message.
  Only limited persons matter, so the host keeps only members that are not owner or admin.

**Where the carried audience is kept**: in memory, in the mailbox, `messageId -> member ids`, written at every enqueue
of an agent-sent message (an empty set is written too) and dropped when the message has no open delivery. **No stored
format changes.** After a restart an agent message can have no record: then its carried audience is **every limited
person of the recipient agent** (`limitedMembers`) (the strict case of the user's rule).

**The chat of a call**

| Caller | Chat T |
|---|---|
| A turn in the main chat or a thread | That chat (`historyScope` / `history_scope`; `publicThreadId`). |
| A routine run | Its routine thread. No requester; the audience is the readers of that thread. |
| A side question | Its side thread (it is a thread with a task id). |
| A **subagent** of the provider | The parent's chat and turn: `#asSubagentParent` (`codebot-tool-router.ts`) and `as_subagent_parent` (`crates/agent-host/src/tools/call.rs`) already map the call. A subagent with no known parent has no agent (`agentForThread` is empty) and its `codebot` tool call fails today; that stays. |
| The host cannot name the chat | Audience = every limited person of the agent. |

**The rules** (A = the audience of the calling turn; when A holds no limited person for the agent in question,
everything is as today)

| Tool or step | Rule |
|---|---|
| `history_search`, `history_read` | Only chats of the agent that **every** member of A can read. Other chats read as "not found". When the rule left something out, the tool answer ends with the line: "Some chats are left out because this chat is shared with people who cannot read them. The owner can ask in a chat that is not shared." |
| `list_agents`, `send_message` (`#reachableAgents`) | As today (every requester has level `chat`), **and** every member of A can read the **main chat** of the other agent, because that is where the message lands and where its turn runs with that chat as context. Else the agent is not listed and a send answers as an unknown agent, with the same added line. |
| The turn that answers such a message | Its audience holds the carried audience. So its history tools are limited for the people of the first chat. |
| `start_task` in chat T | The new thread is recorded as started only for the shared person whose **own message** caused the turn (a member who sent a message of that turn in that chat and is limited on the agent) (`addStarted`). A turn from the owner's message, a routine or an agent message records nobody: the thread is unshared until the owner picks it. No entry changes. It carries A. |
| The card and the report of a thread in a chat | A person who reads the chat and cannot read the thread never gets its title or text. (1) The report: the fixed text in place of the answer (row below). (2) The response and event filter `threadRefsInScope` for conversations: in a message whose `exchange.senderTaskId` names a thread outside the person's scope, the text is replaced by the fixed text; in the item of a `start_task` or `message_task` call that names such a thread, the title and the text are removed. |
| `message_task` to thread X | Refused as "unknown thread" unless every member of A can read X. |
| A thread report into its parent chat P (`taskReportText` in `agent-tasks.ts`; the same in Rust) | When a member who can read P cannot read the thread, the host sends the fixed text "A thread finished. Its result is not shared in this chat." in place of the answer. The stored message keeps `exchange.senderTaskId`, so the client shows the button "Open thread" under the fixed text to a person who can read the thread (the owner): one click opens it. A person who cannot read the thread gets no button. The fixed text is stored, so it is the same for the owner. The page names this before the owner ticks a main chat (`pick.mainChatReports`). |
| `interrupt_agent` | Unchanged (no content). |
| `list_projects` | Unchanged: it lists every project with its folders and instructions to the agent. The page says so (`pick.notice.projects`). The tools that change projects ask an owner-only approval when a remote member asked (`requested_by_person_in`; `awaitToolApproval` with `ownerOnly`). |
| `search_memories`, `list_memories`, memories in the prompt, `read_image`, `list_library_folders` | Unchanged. See §6. |

**This limits the owner too, on purpose** (the user's decision): in a chat that the owner shared, the owner's own
history search and agent-to-agent work go by the audience, because the other person reads the answer. The page says
so (`pick.notice.history`) and the tool answer says so. In a chat that is not shared, nothing changes for the owner.

**Not covered, said on the page**: a message that another agent sends **into** a picked main chat shows there, as
everything in a picked chat does (a chat is shared whole).

### 4.6 The completeness tests

1. **T-CANARY**: a secret word in a chat that is not picked never reaches the sharee; a second word in a picked chat
   does (the positive control).
2. **T-DIFF**: the sharee's answers and events are byte-equal for two host states that differ only in chats that are
   not picked. This catches counts, totals, cursors, unread numbers and previews.
3. **T-COMPLETE-R, T-COMPLETE-E**: the guard of §4 point 4.
4. **T-RULES-EQ**: the two copies of the rule file are equal.

All are defined in `06-bug-list.md` §3 and §4.

## 5. Project permission table

Server owner and admins can do everything, as today. "Project owner" is the member in `ownerId`.

| Action | view | chat | manage | project owner | admin |
|---|---|---|---|---|---|
| See the project and its agents | yes | yes | yes | yes | yes |
| Read a chat | picked chats, or all | picked, own, or all | all | all | all |
| Read agent files and the file tree | yes | yes | yes | yes | yes |
| Read agent memories directly | only with all chats | only with all chats | yes | yes | yes |
| Send in a chat, side question, interrupt, edit the queue, pin, archive, set the chat model | no | in a chat that they can read | yes | yes | yes |
| Start a new chat | no | yes | yes | yes | yes |
| Answer the agent's questions and approvals | no | for a chat that they can read | yes | yes | yes |
| Change files directly (explorer write, create, rename, trash) | no | no | yes | yes | yes |
| Edit agent settings, instructions, routines, memories, skills | no | no | yes | yes | yes |
| Edit project name, colour, instructions, reply rule, default model | no | no | yes | yes | yes |
| Create or remove an agent of the project; folders; folder lock (Strict or Normal); provider use; archive; restore; delete | no | no | no | yes (as today) | yes |
| **Add an existing agent to the project** | no | no | no | **no (admin only, as today)** | yes |
| Folder lock Open; agent runtime access; auto-approve; Computer Use; browser profile; vault; provider accounts | no | no | no | no | yes (as today) |
| See and change who the project is shared with | no | no | no | yes | yes |
| Leave the project | yes | yes | yes | no | no |

Why `manage` cannot create agents: the maker of an agent keeps `manage` on it for ever
(`agent-access-store.ts:45` V). A sharee who made an agent would keep it after the share ends.

## 6. Security and privacy: what a share gives, and what a chat pick cannot hide

### 6.1 What a sharee gains

| Level | The person gains |
|---|---|
| `view` | The picked chats. The files of the agents' workspaces and the project folders (read). |
| `chat` | All of `view`. The agent works for them on the host as the host's OS user. They can answer the agent's approval questions for chats that they can read. Their work uses the provider accounts of the agent's maker. |
| `manage` | All chats. The agent's memories, instructions, routines and skills (edit). Project files (edit). A routine that they made keeps running after the share ends. |

### 6.2 What a chat pick does **not** hide (the page must say this)

1. **Memories.** The agent's memories come from all its chats. The agent uses them in every chat. It can tell a
   sharee something that it learned in a chat that was not picked. The host does not filter memories.
2. **Files.** Files that the agent wrote in any chat are in its folders. A sharee can read them in the file tree, and
   the agent can read them for the sharee.
3. **The main chat.** A chat is shared whole. When the main chat is picked, it shows everything that is in it: the
   reports of threads that are already there, and messages that other agents send into it. A **new** report of a
   thread that the person cannot read is replaced by a fixed text (§4.5).
4. **The agent's own session files.** Each provider keeps the transcripts of its sessions in its own state folder
   (for Claude: the `projects` folder of its config directory). The folder lock lets the provider read and write its
   state folder at **every** level, also Strict: `confine_spawn_target` and `seatbelt_read_rules` in
   `crates/agent-host/src/providers/confinement.rs` put the provider's folders into the readable list, and the header
   of that file says so. So a person who can chat can ask the agent to read its earlier sessions from disk, also of
   chats that are not picked. This plan does not close that. Test T-SESSION measures it (`06-bug-list.md`).
5. **The rest of the computer.** The app keeps all chats in its database file. What stops the agent from reading it
   through the shell depends on the folder lock (`docs/codebot/folder-lock.md`). The lock rules are the same on both
   hosts (`lock_strategy` / `lockStrategy`, `lock_enforced` / `lockEnforced`):

| Folder lock | Can the agent read outside the project for a sharee? |
|---|---|
| Strict | No, except the provider's own state folder (point 4). Reads outside are hidden by an OS sandbox or a container. Codex is refused in Strict without a container. |
| Normal | The file tools: no. The shell: Claude runs it in its sandbox when the sandbox works, else each command needs an approval. Codex and other providers limit writes, not reads. So a read of the database file through the shell is possible. |
| Open, or an agent with full access and no project lock | Yes, everything that the host's OS user can read. |

So: **a chat pick is a hard wall for a person who can only view. For a person who can chat it is not a hard wall at any
lock level**: it stops the app, the events, push and the agent's history tools from showing other chats, but not a
person who tells the agent to read its own session files (every level) or the computer (Normal, Open). The page says
this for every `chat` and `manage` entry. If T-SESSION shows that a provider cannot read its other sessions under
Strict, the page may drop that line for that provider under Strict; until then the line always shows.

### 6.3 Limits that the host enforces

1. **Trust gate.** `sharing/set` refuses `chat` or `manage` for any entry when the project's folder lock is `open`, or
   an agent of the project has no enforced lock (`lockEnforced` is false, `src/backend/lock/lock-level.ts:20-22` V),
   unless the request has `trustFullAccess: true`. Answer: 400 `error.project.sharingNeedsTrust`. The host stores the
   confirmation and writes an audit entry.
2. **Approvals.** A member with `chat` can answer prompts and approvals of a chat that they can read (the user's
   decision 2). An `ownerOnly` approval stays with the owner (`src/backend/agent/attention-registry.ts:872-873` V).
   Auto-approve is on by default and does not apply to an agent with an enforced lock (S); the page shows how many
   agents of the project auto-approve.
3. **End of access at once.** Levels and scopes are worked out on each request and each event, never cached per
   connection. When a share ends, a level drops below `chat`, a chat is unticked, a member is removed, or an agent
   leaves the project: the host stops the running turns that this member started in the affected chats and removes
   their queued messages (WO-5).
4. **Remote screen.** A share gives no remote screen or remote desktop. Those routes go by the server role and the
   server setting `remoteControlAccess` (`owner`, `admins`, `members`; default `owner`,
   `DEFAULT_REMOTE_CONTROL_POLICY`). When the setting is `members`, every member can see and control the whole
   screen of the host, and so every chat. `exposure.remoteScreenAllMembers` is then true and the page warns.
5. **Audit.** New kinds: `project-shared`, `project-share-level`, `project-share-chats`, `project-unshared`,
   `project-left`, `project-trust` (`02-contracts.md` §6).
5. **Fail closed.** No index, no file, a file that does not decode, an archived project, an unknown member, a route or
   event without a rule, a chat id that the host cannot resolve: no access.
6. **Names only.** The share page shows member names and pictures. A sharee never gets the list of other sharees.
7. **No new secret on the wire.** `exposure` holds counts and the lock level only.

### 6.4 Risks that stay in this version (the page and the changelog say them)

- §6.2, all five points.
- Cost: no limit and no report per member. The page says it (`pick.notice.cost`).
- A member with `chat` can interrupt a turn and edit queued messages of another person in a chat that both can read.
  The page says it (`pick.notice.others`).
- The known limits of `agent-access-v1` for members with the `full` scope stay (`servers.md:1744-1752` V): channel
  messages, `send_to_channel`, the common shared folder.
- The agent's tool `list_projects` lists every project of the host with its folders and instructions (`handle` in
  `crates/agent-host/src/tools/projects.rs`; `list_projects` in `src/backend/codebot-tools.ts`). A person who can chat
  can ask for that list. The page says it (`pick.notice.projects`).
- The common shared folder of the server (`/v1/shared-files`) is readable by every member, shared or not. The page
  says it (`pick.notice.sharedFolder`).
- The audience rule (§4.5) limits the owner in a chat that the owner shared. The page says it
  (`pick.notice.history`).
- Do not share a project with a person that you do not trust with the host's OS user, unless the lock is Strict.

## 7. Clients

| Client | First version |
|---|---|
| Desktop (Mac, Windows, Linux) | The People tab with the chat page; the sharee's states; "Shared" marks. |
| Web client | No project UI today (`src/renderer/src/features/web-client/web-runtime.ts:632-638` V). It sends the capability only when it handles a closed main chat (WO-3 step 9). Else scoped agents are hidden for it. |
| Phone | Other repository. It does not send the capability, so a scoped agent is hidden. A `full` share shows the agents ungrouped. |
| Old desktop | No capability: shared projects are not in its project list, activity or search; scoped agents are hidden; `full` agents show outside a project group. |

An old desktop on WebSocket that now gets project events as a plain member: `projects-changed` replaces its whole
list (`src/renderer/src/features/projects/projects-context.tsx:521-530` V). So the host must always send a member
their **complete** visible list in that event, never a part (`06-bug-list.md` B-14).

## 8. Live updates, offline, conflicts

- After each change of a share, a project, an agent's project or the members: the host sends
  `project-sharing-changed`, a member-filtered `projects-changed`, and `agents-changed`, to each connection.
- The host is the source of truth. A client keeps no copy of the share list or the pick.
- After a reconnect or an `event-reset`: the client reads agents, projects, and the share list when the People tab is
  open (`fix/project-list-live-sync` adds the project reload).
- Offline host: no share change. Nothing is queued.
- Two people who save the share list: the second gets 409 and reads again.
- A project delete wins over a share save; the store drops entries of projects that do not exist.

## 9. Fallbacks that must not open access

Today a missing access store or a missing server id answers `manage` for every member (`agentLevel` in
`team-api-server.ts`; `AgentView::level`, `RouteServices::agent_level`; `blocked_for` returns nothing; `AppAgents::level`;
the port default in `ports.rs`).

It cannot be reached in a shipped app: the TS host always makes the access store (`application-services.ts`); on the
Rust host `has_access()` is `server_id().is_some()` and the server id is made when the server is set up, before any
member exists. Two Rust test files use the fallback, with the owner only (`crates/host/tests/chat_more.rs`,
`chat_extras.rs`).

Rules:

1. **This feature does not change the general fallback.**
2. The **project part** never uses it: no share store, no index, or a share file that does not decode gives
   `projectLevel = none`, no scope, and no advertised capability.
3. The scoped set is added to the hidden set also when `has_access()` is false.

## 10. Alternatives considered

| Choice | Options | Decision and reason |
|---|---|---|
| Where the share list and picks live | (a) new preference file; (b) a field in `codebot-agent-access-v1.json`; (c) database columns or tables | **(a)**. (c) needs a migration in two hosts, is irreversible, and an older build then refuses the project tables (`NewerProjectSchemaError`, `src/backend/projects/project-schema.ts:105-107` V). (b) loses the data when an older build rewrites the file (`agent-access-store.ts:102-109` V). |
| Enforce a chat pick | (a) hide by default plus an allow-list; (b) add a check to each route and event | **(a)**. (b) fails open when one place is missed; the Rust host has no single route table. |
| One rule file for both hosts | (a) one JSON, two equal copies, an equality test; (b) rules written in each host | **(a)**. Two hand-written lists differ sooner or later. |
| How a share becomes agent access | (a) derive at each check; (b) write hidden roles | **(a)**. A copy goes stale when agents move. |
| Default pick | (a) nothing; (b) all existing chats; (c) only chats made from now on | **(a)**. Safe default; (b) is one click ("Select all"). |
| Chats that a sharee starts | (a) add them to the person's entry (makes or changes an entry); (b) a separate started record with hidden marks | **(b)**. An entry is only what the owner chose; a change of Everyone applies at once. |
| Sharee writes in the main chat | (a) only when picked; (b) never; (c) always | **(a)**. |
| Cut-off inside a chat | (a) no; (b) "from this date" | **(a)**. See §2. |
| Scoped member and old client | (a) hide the agent; (b) show it and let closed chats fail | **(a)**. |
| Memories for a scoped member's turn | (a) leave on and say so; (b) switch the agent's memory off for that turn | **(a)**. (b) makes the agent forget its own project rules; it also needs engine changes in both hosts. Named as a later option. |
| `manage` with picked chats | (a) refuse; (b) allow | **(a)**. A manager reads the memories anyway. |
| Who can share | (a) admins only; (b) admins and the project owner | **(b)**, with the trust gate. |
| Approvals | any `chat` member for a readable chat | The user's decision 2. |

## 11. Main risks

| Risk | Size | Answer |
|---|---|---|
| A path shows a chat that is not picked. | HIGH | Hide by default; one rule file; the canary test over every route and event; `06-bug-list.md`. |
| A sharee with `chat` uses the agent to read other chats on disk. | HIGH | Stated on the page; the trust gate; Strict lock as the advice. Not solvable in the app. |
| The two hosts differ. | HIGH | One rule file; one hand-written case file; the same E2E checks on both. |
| A silent event drop (the bug class of today). | HIGH | Each new event has a test on WebSocket and on WebRTC, host side and client side (`06-bug-list.md` B-01 to B-03). |
| The gate slows every request. | LOW | It does nothing when the member has no scoped agent. |
| The share file grows. | LOW | Limits in `02-contracts.md` §5; pruning at each save. |
| Scout facts are wrong. | MEDIUM | Marked (S); the builder reads the line first; a lookup that does not exist keeps the route closed. |
