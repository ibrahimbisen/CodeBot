# 02. Contracts

Everything that crosses a boundary: the wire (Team API), the IPC (renderer to main), the stored file, the rule file,
the texts. A builder must not invent a name that is not here. If a name here cannot be used, stop and report.

## 1. Capability

| Item | Value |
|---|---|
| Name | `project-sharing-v1` |
| Constant | `PROJECT_SHARING_CAPABILITY` in the new file `packages/contracts/src/team-protocol/project-sharing-v1.ts` |
| Registry | Append `[PROJECT_SHARING_CAPABILITY, V10]` at the end of `TEAM_CAPABILITY_REGISTRY` (`packages/contracts/src/team-protocol/current.ts`; the last entry at `525aaa469` is `PROVIDER_ACCOUNT_USAGE_DETAILS_CAPABILITY`). Never insert in the middle. |
| Rust data | `crates/team/data/capability-registry.json` gets `{"name":"project-sharing-v1","since":10,"bootstrap":false}` at the end of `registry`. |
| TS host serves it when | `this.#options.projects !== undefined && this.#options.projectShares !== undefined`. Add this line to the served test near `src/main/team-api-server.ts:3186-3191` (V). **A capability of the registry with no line there is advertised by default.** WO-1 adds the line with the option absent, so the TS host does not advertise before WO-2A-1. |
| Rust host serves it when | It is in `projects::CAPABILITIES` (`crates/host/src/api_routes/projects.rs:30` V) and the app has `projects:get-sharing` (`served_capabilities`, `crates/host/src/api_routes/mod.rs:443-445` V). WO-2B-1 adds it; before that the Rust host does not advertise. |
| WebRTC | Check `crates/team-webrtc/src/caps.rs` (V: it is a hand list of the names that the transport reads) and `crates/team-webrtc/src/host_peer.rs:410-413` (S: project events are encoded by hand). The new event must be added there. |
| Client sends it | The desktop always. The web client only after WO-3 step 9. The phone not. |

Meaning for a **client** that sends it: "I show shared projects, I handle an agent whose main chat is closed, and I
handle 404 `error.project.chatNotShared`."

## 2. Types (TypeScript, `packages/contracts/src/ipc-projects.ts`)

```ts
export const PROJECT_SHARE_LEVELS = ["view", "chat", "manage"] as const;
export type ProjectShareLevel = (typeof PROJECT_SHARE_LEVELS)[number];

export const PROJECT_SHARE_LIMITS = {
  members: 200,          // entries per project
  chatsPerEntry: 2000,   // picked chats (main + tasks) per entry
  chatsPerProject: 7000, // picked chats of all entries + hidden started chats of the save
  startedPerMember: 2000, // started chats (visible and hidden) of one person in one project
  chatsPage: 200,        // rows per page of the chat page
} as const;

export type ProjectShareLimit = "members" | "chatsPerEntry" | "chatsPerProject";
export const PROJECT_SHARE_LIMIT_ERRORS: Record<ProjectShareLimit, AppTextKey>;  // the 3 keys of §10
export function projectShareLimitPassed(
  input: Pick<SetProjectSharingInput, "everyone" | "members" | "hiddenStarted">,
): ProjectShareLimit | null;

/** Which chats an entry opens. */
export type ProjectShareChats =
  | { all: true }
  | { all: false; main: string[]; tasks: string[] };   // main: agent ids; tasks: task ids

export interface ProjectShareEntry {
  level: ProjectShareLevel;
  chats: ProjectShareChats;
}

export interface ProjectShareMember extends ProjectShareEntry {
  memberId: string;
}

/** The chats that one person started in the project. `hidden` is a part of `tasks`. */
export interface ProjectShareStarted {
  memberId: string;
  tasks: string[];
  hidden: string[];
}

export interface ProjectSharingExposure {
  folderLock: ProjectAccessLevel;      // "strict" | "normal" | "edit" | "open"
  unlockedAgents: number;              // agents of the project with no enforced lock
  autoApproveAgents: number;           // agents with auto-approve on
  needsTrust: boolean;                 // the trust gate applies to a chat or manage entry
  remoteScreenAllMembers: boolean;     // the server setting remoteControlAccess is "members"
  otherAccess: { memberId: string | null; agents: number; highest: "view" | "chat" | "manage" }[];   // highest = the highest level that agent access gives this person on an agent of the project today
                                       // who has agent access today without the share; null = Everyone role;
                                       // agents = how many agents of the project
}

export interface ProjectSharing {
  projectId: string;
  revision: number;
  damaged?: true;                      // the stored file could not be read
  everyone: ProjectShareEntry | null;
  members: ProjectShareMember[];
  started: ProjectShareStarted[];      // one row per person with started chats; only for the owner and admins
  trustedFullAccess: boolean;
  exposure: ProjectSharingExposure;
}

export interface SetProjectSharingInput {
  projectId: string;
  revision: number;
  everyone: ProjectShareEntry | null;
  members: ProjectShareMember[];
  hiddenStarted?: { memberId: string; hidden: string[] }[];   // the complete hidden list of each named person; a person who is not named keeps their marks
  trustFullAccess?: boolean;
}

/** One row of the chat page. */
export interface ProjectShareChat {
  agentId: string;
  taskId: string | null;       // null: the main chat of the agent
  title: string;               // main chat: "" (the client shows its own text)
  updatedAt: string | null;
  archived: boolean;
  origin: "user" | "agent" | "main";
  startedBy: string[];         // member ids whose started record holds this chat; [] when none
}

export interface ListProjectShareChatsInput {
  projectId: string;
  cursor?: string;             // opaque, at most PROJECT_LIMITS.chatCursor
}

export interface ProjectShareChatsPage {
  chats: ProjectShareChat[];
  nextCursor: string | null;
  total: number;
}

/** Set by the host for the member who asks. Absent from an older host. */
export interface ProjectSummarySharing {
  myLevel: ProjectShareLevel | "owner";
  shared: boolean;                       // the project has at least one entry
  chats: "all" | "picked";               // the scope of the member who asks
  ownerName: string | null;              // display name of the project owner, null for the host owner
}

// ProjectSummary gets:   sharing?: ProjectSummarySharing;
// ProjectAgent gets:     mainChatShared?: boolean;   // false: the main chat is closed for the member who asks

export interface ProjectSharingChangedEvent {
  serverId: string;
  projectId: string;
}
```

Guards and parsers follow the style of the file (`isProjectSummary`, `parseCreateProject`). Rules:

- `isProjectSummary` (`ipc-projects.ts:180-202` V) accepts `sharing === undefined` or a valid value. It must keep
  accepting unknown extra fields, as today.
- `parseSetProjectSharing` refuses: a member id twice; more than `members` entries; more than `tasksPerEntry` ids; an
  id that is not `isIdentifier`; `level: "manage"` with `chats.all === false`; `main` with an id twice.
- `myLevel` is `"owner"` for the project owner, the server owner and admins.

A **new** interface `ProjectSharingOperations` (same file) has `getSharing`, `setSharing`, `listShareChats`, `leave`.
`ProjectOperations` is **not** changed in WO-1: `ProjectService` implements it, and that class belongs to WO-2A-1.

### Limits of one project (coordinator's decision, 2026-12-17)

At most 200 entries, at most 2,000 picked chats for one entry, and at most 7,000 picked chats over all entries
together with the hidden started chats of the save. The coordinator asked for 20,000. Ids may have 128 letters
(`INPUT_LIMITS.identifier`), not 36. Then a save body with 20,000 ids is about 2.6 MB. The request limit is 1 MiB
(`JSON_LIMIT`, both hosts). With 128-letter ids the body is at most 1 MiB up to about 7,400 chats. 7,000 leaves room
for the wrapper. The contract (`projectShareLimitPassed`, used by the Electron parser, the mock and the answer
decoder) checks all three. Each host checks again before it saves (WO-2A-1 step 5, WO-2B-1 step 5), with the same
error key. Test: `src/preload/project-decoding.test.ts` sends the largest allowed save with 128-letter ids through
the route codec and under `JSON_LIMIT`.

The answer of `sharing/get` and `sharing/set` also holds `started` (up to 2,000 chats and 2,000 hidden chats for each
person). Its total has no limit yet: open question.

## 3. Team API routes (all `POST`, body `{ "input": … }`, answer JSON)

Codecs: `adminRoute(request, payload)` as in `projects-v1.ts:59-64` (V). Add them to `CODECS` in
`optional-routes.ts`.

| Route | Input | Answer | Who | Errors |
|---|---|---|---|---|
| `/v1/projects/sharing/get` | `{ projectId }` | `ProjectSharing` | project owner, admin | 403 `error.project.sharingOwnerOnly`; 400 `error.project.notFound` |
| `/v1/projects/sharing/set` | `SetProjectSharingInput` | `ProjectSharing` | project owner, admin | 409 `error.project.sharingStale`; 400 `error.project.sharingNeedsTrust`; 400 `error.project.sharingUnknownMember`; 400 `error.project.sharingManageNeedsAllChats`; 400 `error.project.sharingUnknownChat`; 403 `error.project.sharingOwnerOnly` |
| `/v1/projects/sharing/chats` | `ListProjectShareChatsInput` | `ProjectShareChatsPage` | project owner, admin | 403 `error.project.sharingOwnerOnly`; 400 `error.project.cursorInvalid` |
| `/v1/projects/sharing/leave` | `{ projectId }` | `{}` | a member with an own entry | 400 `error.project.sharingNotShared` |

All four answer 400 `error.project.serverTooOld` when the client did not send `project-sharing-v1` (the pattern of
`projects.rs:232-234` V).

Rules of `set`:

1. The whole list is sent, with the revision that the client read. A stale revision answers 409.
2. Each `memberId` must be a current member with the server role `member`. Owner and admins are refused
   (`sharingUnknownMember`).
2b. `hiddenStarted`: each id in `hidden` that is not in that person's started record is ignored (not an error).
3. Each id in `main` must be an agent of the project. Each id in `tasks` must be a thread of an agent of the project.
   Else `sharingUnknownChat`. (A thread that was deleted between the read and the save gives this error; the page
   reads again.)
4. The trust gate: `01-design.md` §6.3.1.
5. `leave` removes only the caller's own entry. It does not touch Everyone. If an Everyone entry exists, it now
   decides for the member: the answer is `{}` and the project stays visible with the Everyone settings; the page
   says so (`05-screens.md` S-11).
5b. One entry decides for each person: the own entry, else the Everyone entry; never a mix (`01-design.md` §3).
   The wire shape does not change: the page knows that an own row replaces Everyone when `everyone` is not null.
6. A member who has only the Everyone entry cannot leave (`sharingNotShared`).

Rules of `chats`:

1. Rows: for each agent of the project, first the main chat (`taskId: null`, `origin: "main"`), then its threads,
   newest first, archived threads last. Routine threads are left out, as in the project chat list (S:
   `src/backend/projects/project-chat-queries.ts:77-80`).
2. The cursor is opaque. A page has at most `chatsPage` rows.

### Changed behaviour of existing project routes (both hosts)

`can(project, need)` replaces `mine` / `own` / `own_chat`. `need` is `view`, `chat`, `manage` or `owner`.

| Route | Need today | Need new | More |
|---|---|---|---|
| `projects/list` | owner | view | Shared projects only for a client with `project-sharing-v1`. Each summary gets `sharing`. |
| `projects/get` | owner | view | `agents[].chatCount` counts only chats in the scope; `mainChatShared` set. |
| `projects/create` | member root | same | No change. |
| `projects/update` | owner | manage | A `manage` sharee may send only `name`, `color`, `instructions`, `replyRule`, `defaultRuntime`. Another field: 403 `error.project.ownerOnly`. |
| `projects/provider-use`, `archive`, `restore`, `delete`, `folders/add`, `folders/remove`, `agents/create`, `agents/remove`, `agents/workspace` | owner | owner | No change. |
| `projects/agents/add` | admin | admin | No change. **Not the project owner.** |
| `projects/agents/update` | owner | manage | |
| `projects/chats/list` | owner | view | Only chats in the scope. `nextCursor` must not show that hidden chats exist: filter before paging. |
| `projects/chats/get` | owner of agent's project | view + chat in scope | Else 404 `error.project.chatNotShared`. |
| `projects/chats/search` | owner | view | Only matches in the scope; shared projects only with the capability. |
| `projects/chats/start` | owner | chat | The host records the new task id in the caller's **started record** (`addStarted`). No entry is made or changed; the revision does not change. Record full (2000): 400 `error.project.sharingChatLimit`; the thread is not made. With an `all` entry nothing is recorded. |
| `projects/chats/archive`, `pin`, `runtime` | owner of agent's project | chat + chat in scope | |
| `projects/activity` | owner | view | For a scoped member the entry of that project is left out (the counts would show hidden chats). Shared projects only with the capability. |
| `explorer/*` read routes (`roots`, `list`, `stat`, `read`, `git/status`, `git/log`, `git/commit-files`, `git/diff`) | owner | view | |
| `explorer/*` write routes (`write`, `create`, `rename`, `trash`) | owner | manage | |

A member with no member projects folder (`memberProjectsRoot`) can use the routes of a shared project. Today every
project route answers 403 for them (`projects.rs:236-239` V, `route-projects.ts:102` V). Only `create` and the folder
routes keep that check.

## 4. Team API events

| Event | Payload | Sent to | Capability |
|---|---|---|---|
| `project-sharing-changed` (new) | `{ "type": "project-sharing-changed", "projectId": "…" }` | Each connection of a member who sees the project before or after the change | `project-sharing-v1` |
| `projects-changed` (existing) | The member's **complete** visible list | Each member with `projects-v1`; shared projects only with `project-sharing-v1` | `projects-v1` |
| `project-chats-changed` (existing) | Only chats in the member's scope; `removedTaskIds` only ids in the scope | Members who see the project | `projects-v1` |
| `project-activity-changed` (existing) | Without the entries of projects where the member is scoped | Members | `projects-v1` |
| `agents-changed` (existing) | As today, sent again after a share change | Each connection | as today |
| `agent-access-changed` (existing, TS host only today) | As today, sent again after a share change | Each connection | `agent-access-v1` |

Decoder: add `projectSharingChangedEvent(value)` to the union and the `??` chain of `optional-events.ts`, and to
`eventCapability` (`src/main/team-api-server.ts:3412`, V). It returns null for other types. An unknown optional event
is ignored by an older client (`packages/contracts/AGENTS.md`).

The TS host today sends project events to admins only (`team-api-server.ts:1036-1046` V). WO-2A-1 changes that to the
table above.

## 5. Stored file

`codebot-project-shares-v1.json`, in the folder of `codebot-agent-access-v1.json` (TS:
`join(app.getPath("userData"), …)`, `src/main/application-services.ts:1709` V; Rust: the folder of
`AgentAccessStore::new(&folder)`, `crates/host-admin/src/lib.rs:252` V).

```json
{
  "version": 1,
  "servers": {
    "srv_8f2c": {
      "revision": 7,
      "projects": {
        "project-3a1e": {
          "everyone": null,
          "members": {
            "mem_anna": { "level": "chat", "chats": { "all": false, "main": ["agent-11"], "tasks": ["task-91", "task-97"] } },
            "mem_ben":  { "level": "view", "chats": { "all": true } }
          },
          "started": { "mem_carl": { "tasks": ["task-140", "task-150"], "hidden": ["task-150"] } },
          "trustedFullAccess": false
        }
      }
    }
  }
}
```

| Rule | Value |
|---|---|
| Writer | One writer per host process, one write at a time (the semaphore pattern of `agent-access-store.ts:138, 259` V). Write to a temporary file, then rename (`writePreferenceFile`). |
| Revision | One per server. Each `set` and each `leave` adds 1. A chat start does **not**: it changes no entry, and a `set` never removes a started chat that it does not name. |
| Read failure | File missing: empty state. File that does not decode: owner, admins and project owners work as before; every other member is closed on every agent that is in a project (`01-design.md` §3, rule 6); the host writes nothing to the file until a successful `sharing/set`. Log one warning without content. `sharing/get` answers an empty list with `damaged: true`. |
| Unknown fields | Ignored on read, dropped on write. |
| Prune | At start-up and at each save: drop projects that do not exist; members that are not in the member list or are owner or admin (their entry and their started record); agent ids not in the project; task ids that do not exist or whose agent left the project (in entries and in started records); **the started record of a person who has no deciding entry after a save** (so a later new share starts clean). |
| Downgrade | An older build never reads or writes the file. Shares give no access while the older build runs. They are back after the upgrade. |
| Account service | Nothing is sent. |
| Backup and transfer | UNVERIFIED whether the instance transfer copies preference files. If it does not, a moved server has no shares; the owner shares again. Note it in the changelog. |

## 6. Audit kinds (`packages/contracts/src/ipc-server-audit.ts`, `team-protocol/server-audit-v1.ts` `KNOWN_CHANGES`, `crates/team/src/audit.rs`)

```ts
| { kind: "project-shared";       project: ServerAuditName; member: ServerAuditName | null; level: ProjectShareLevel; chats: "all" | "picked" }
| { kind: "project-share-level";  project: ServerAuditName; member: ServerAuditName | null; from: ProjectShareLevel; to: ProjectShareLevel }
| { kind: "project-share-chats";  project: ServerAuditName; member: ServerAuditName | null; chats: "all" | "picked"; added: number; removed: number }
| { kind: "project-unshared";     project: ServerAuditName; member: ServerAuditName | null }
| { kind: "project-left";         project: ServerAuditName; member: ServerAuditName }
| { kind: "project-trust";        project: ServerAuditName }
```

`member: null` means Everyone. Names are cut to 200 characters like the existing kinds. An older client leaves out a
kind that it does not know (`servers.md:1768` V), so no new capability.

## 7. The scope rule file

Canonical file: `packages/contracts/src/team-protocol/project-sharing-scope.json`.
Copy for Rust: `crates/team/data/project-sharing-scope.json` (read with `include_str!`, as
`capability-registry.json` is, `crates/team/src/capabilities.rs:55` V).
A test in each language fails when the two files are not byte-equal.

```json
{
  "version": 1,
  "routes": [
    { "method": "GET",  "path": "/v1/agents",                         "rule": "list",   "filter": "agentSummaries" },
    { "method": "GET",  "path": "/v1/agents/:agent/conversation",     "rule": "main" },
    { "method": "POST", "path": "/v1/agent-tasks/read",               "rule": "task",   "field": "taskId" },
    { "method": "POST", "path": "/v1/agent-tasks/start",              "rule": "create" },
    { "method": "POST", "path": "/v1/agents/:agent/interrupt",        "rule": "byId",   "kind": "turn", "field": "turnId" },
    { "method": "GET",  "path": "/v1/attachments/:id",                "rule": "resolve","kind": "attachment" },
    { "method": "POST", "path": "/v1/agent-queue/cancel",             "rule": "main",   "queueIds": true },
    { "method": "POST", "path": "/v1/sidebar-pins/save",              "rule": "agent",  "all": true }
  ],
  "events": [
    { "type": "conversation",             "rule": "thread",   "agent": "snapshot.agentId", "thread": "snapshot.threadId" },
    { "type": "agent-task-conversation",  "rule": "task",     "agent": "snapshot.agentId", "task": "taskId" },
    { "type": "agent-tasks-changed",      "rule": "snapshot", "filter": "tasksSnapshot" },
    { "type": "agent-input-resolved",     "rule": "request",  "agent": "agentId", "request": "requestId" },
    { "type": "usage-limit-reached",      "rule": "ids",      "agent": "agentId" },
    { "type": "sidebar-pins-changed",     "rule": "prefs" }
  ],
  "noAgentEvents": ["channels-changed", "status", "usage-changed"],
  "droppedEvents": ["waits-changed", "goal-changed", "message-pins-changed", "error"]
}
```

How the file is used: a scoped agent is in the hidden set of the request, except when the request matches a row
(`01-design.md` §4.1).

The complete lists of rows are the tables R2 and E1 of `03-connection-map.md`. WO-1 writes the file from those tables.
The two example paths `agent-queue/cancel` and `sidebar-pins/save` show the shape only; the exact path strings come
from the map rows. An event is looked up in the rule list **first**; only an event with no row is dropped for a scoped
agent.

| Rule (route) | Meaning |
|---|---|
| `agent` | Allowed. No chat content. With `"all": true` (the 17 routes of the member's own settings, row CP-113): the body may name **several** agents; the handler runs with today's hidden set without the scoped agents, and the second net (body scan) is not run. |
| `main` | The main chat must be in the scope. With `"queueIds": true`: each delivery id of the body must be in the agent's queue list. |
| `task` | `field` holds a task id; it must be in the scope. `"nullIsMain": true`: null or absent means the main chat. |
| `create` | Makes a thread. Needs level `chat`. The host records the thread in the caller's started record (see `projects/chats/start`). |
| `byId` | `kind` is `turn`; `field` holds the turn id. The host finds its thread; it must be in the scope. |
| `resolve` | The route names no agent. `kind` is `attachment`, `request` or `tab`. The host finds the owner agent and chat. Hidden agent, or scoped agent with a chat outside the scope: 404. |
| `list` | Allowed. `filter` names a response filter. |

Filter names in the file (added in WO-1):

| Filter | Cuts the answer or event to |
|---|---|
| `agentSummaries` | the agent summaries; main-chat fields are cut when the main chat is closed |
| `tasksSnapshot` | the tasks of the scope |
| `conversationReads`, `threadReads` | the read marks of the open main chat; of the threads of the scope |
| `archivedThreads` | the archived threads of the scope |
| `threadQueue`, `threadRequests` | the queue entries and the open requests of the threads of the scope |
| `prompts` | the pending prompts of open chats |
| `messagePins`, `messageSearch` | the pins and the search hits of open chats |
| `runtimeSnapshot` | the turns and the attention of open chats |

| Rule (event) | Meaning |
|---|---|
| `thread` | `thread` is the path of the thread id. Pass when it is in the scope. |
| `task` | `task` is the path of the task id. Pass when it is in the scope. |
| `mainOnly` | Pass when the main chat is in the scope. |
| `snapshot` | `filter` names a function that cuts lists inside the event. |
| `mainOnly` and the others above take the agent id from the path `agent`. | |
| `ids` | Pass for a scoped agent. Only `usage-limit-reached` (row CP-136): it is about the agent, not a chat. |
| `request` | `agent-input-resolved`, `browser-takeover-resolved`: pass only when the host's in-memory map `requestId -> threadId` names a thread in the scope (`01-design.md` §4.3). |
| `prefs` | The member's own settings (pins, colours, notification levels; 8 types, row CP-136b). Sent with today's hidden set, **without** the scoped agents, so that a pin on a scoped agent is not lost. |
| (no row) | Dropped for a scoped agent. Each such type is named in `droppedEvents`, so that the completeness test can tell "dropped on purpose" from "forgotten". |

Lookups that the rules need (all read in the code):

| Kind | TS | Rust |
|---|---|---|
| main thread id of an agent | `AgentSummary.threadId` | the same field of the agent value |
| task id ↔ thread id | the task list: `AgentTask.id`, `AgentTask.threadId` | channel `agent:tasks:list` |
| turn → thread | `activeTurns[].threadId` of the runtime snapshot; for an ended turn the column `thread_id` of `turn_step_details` (`src/backend/turn-step-details-store.ts`) | the same column (`crates/core/src/prefs/turn_steps.rs`) |
| delivery in the main queue | the ids of `listQueue(agentId)` (`src/backend/mailbox-store.ts`; it leaves out messages with a `taskId`) | the ids of `list_queue` (`crates/agent-host/src/mailbox/queries.rs`; the same filter `execution_message_ids`) |
| request → agent, thread | the pending prompt, approval or takeover with that `requestId`; each holds `agentId` and `threadId` | the same values (`attention.rs`: `pending_approval`, `pending_prompts`, `runtime_attention`) |
| attachment → agent, chat | the function `attachmentOwners(id)` in `mailbox-store.ts` (there since `525aaa469`; it answers `{ agentIds, channelIds }`). It gets one more field with the chats: a list of `{ agentId, taskId }`, `taskId: null` for the main chat. One file can be in more than one chat. **No second function.** | `attachment_owners` in `crates/agent-host/src/mailbox/queries.rs` and the struct `AttachmentOwners` in `crates/host/src/api_routes/agents.rs`, the same field |

### The port for the agent's tools (backend and agent host must not import the host layer)

```ts
export interface SharingAudiencePort {
  readersOf(agentId: string, chat: "main" | { taskId: string }): string[];
  canRead(memberId: string, agentId: string, chat: "main" | { taskId: string }): boolean;
  limitedMembers(agentId: string): string[];
  addStarted(agentId: string, memberIds: string[], newTaskId: string): void;
}
```

`readersOf`: the plain members whose scope on the agent is `scoped` and holds the chat. `canRead`: scope `full`, or
`scoped` with the chat in it. `limitedMembers`: the plain members whose scope on the agent is `scoped`.
`addStarted`: records the new thread as started for the given members; the caller passes only the members who sent
a message of the calling turn in that chat (`senderMember` of a user delivery of the turn; not `requesterIds` of an
agent message) and whose scope on the agent is `scoped`. It changes no entry. Rust: the same 4 functions on
`ToolEnv` (`crates/agent-host/src/tools/env.rs`), snake case. With no port (a host with no share store): every list
is empty and `canRead` is true, so everything is as today.

The carried audience is **not** a stored field and not on the wire (`01-design.md` §4.5).

An attachment is open for a scoped member when one of these is true: an owner agent is fully visible; one of its chats
is in the scope; one of its channels is visible. The agent that **sent** a message counts as an owner today, but its
chat is not known: a scoped sender opens nothing.

Attachment cases: a **draft** (just uploaded, in no message) stays open as today; the draft record has no owner. A
file of `generated_attachments` (Rust `resolve_attachment` has this third source) has no message: the builder reads
its record; if it names no agent and thread, it is refused for a member who has a scoped agent.
Today `requireVisibleAttachment` / `require_visible_attachment` open every file with no owner, so a draft and a
generated file with no owner look the same: the builder must tell them apart.

When a lookup cannot be built on a host, the rule row is removed from the file for both hosts, and the route stays
closed for scoped members. Never guess a chat.

## 8. The shared case table

The rule table is `01-design.md` §3 (11 ordered rows). The case file holds **every combination** of the 7 inputs:
`plans/019-project-sharing/fixtures/project-sharing-cases.json`, 25920 rows in a compact form (29 KB, test data only). WO-1 copies it unchanged to
`scripts/fixtures/project-sharing-cases.json`. The TS tests and the Rust tests read that same file. Nobody writes
rows by hand and nobody records rows from one host for the other.

File shape: `inputs` is the ordered list of the 8 inputs with their values; row number n (from 0) is the n-th
combination in that order, **the last input changes fastest**; `answers` maps a letter to
`[level, scope, main, tasks, rule]` (26 letters); `codes` is one string, `codes[n]` is the letter of row n; `count`
is 25920. A test walks the product of the inputs in order and reads one letter per row. The file says this itself
in `about`.

| Column | Values | How the test sets it |
|---|---|---|
| `who` | `own`, `adm`, `powner`, `mem`, `gone` | Server owner; admin; the member who owns project `p1`; a plain member `b`; a member id that is not in the member list. |
| `place` | `active`, `archived`, `outside` | Agent `g1` is in `p1`; `p1` is archived; `g1` is in no project. |
| `file` | `ok`, `damaged`, `noindex` | A good file; a file that does not decode; the access function is called before the index exists. |
| `ownEntry` | `none`, `view-picked-0` (nothing picked), `chat-picked` (main of `g1` and thread `t1`), `view-all`, `chat-all`, `manage-all` | The entry of `b` in `p1`. For `powner`, `own`, `adm` the test writes the entry straight into the store state (a save refuses it); the answer must not change. |
| `everyoneEntry` | `none`, `view-picked` (thread `t2`), `chat-picked` (thread `t2`), `view-all` | The Everyone entry of `p1`. |
| `agentAccess` | `none`, `view`, `chat`, `manage` | The agent access file: `view` by the Everyone role, `chat` by a custom role that only `b` has, `manage` by the maker rule (`owners`). |
| `capability` | `true`, `false` | The client sent `project-sharing-v1` or not. |
| `started` | `none`, `visible`, `hidden` | The started record of `b` in `p1`: empty; thread `t4`; thread `t4` with a hidden mark. |
| `level`, `scope`, `main`, `tasks` | the expected answer | `main` and `tasks` are read only when `scope` is `scoped`. |
| `rule` | 1 to 11 | The row of the rule table that decided. For the failure text only. |

How the tests use it: the store tests of both hosts call `effectiveAccess` / `effective_access` for all 25920 rows (pure
function, no server; fast). The host E2E (T-CASES, served part) runs the 1152 rows of the rules 7 to 11 through the real routes
(`GET /v1/agents` and one chat read).

Named rows that the plan refers to (all are in the file; the 7 values are the inputs in order, and `started` is
`none`):

| Name | Row | Answer |
|---|---|---|
| an entry with all chats sets the level too | `mem, active, ok, view-all, none, manage, true` | `view`, full |
| pick wins over the maker rule | `mem, active, ok, chat-picked, none, manage, true` | `chat`, scoped, main yes, {t1} |
| pick wins over the Everyone role | `mem, active, ok, view-picked-0, none, view, true` | `view`, scoped, main no, {} |
| the level is from the deciding entry only | `mem, active, ok, none, view-picked, manage, true` | `view`, scoped, main no, {t2} |
| own pick is not opened by Everyone `all` | `mem, active, ok, chat-picked, view-all, none, true` | `chat`, scoped, main yes, {t1} |
| own pick and Everyone pick are not merged | `mem, active, ok, chat-picked, view-picked, none, true` | `chat`, scoped, main yes, {t1} |
| own pick with nothing, Everyone `chat` pick, role higher | `mem, active, ok, view-picked-0, chat-picked, manage, true` | `view`, scoped, main no, {} |
| picked nothing plus Everyone view | `mem, active, ok, view-picked-0, view-picked, none, true` | `view`, scoped, main no, {} |
| archive does not reopen a role grant | `mem, archived, ok, chat-picked, none, view, true` | `none`, none |
| archive, no entry | `mem, archived, ok, none, none, view, true` | `view`, full |
| damaged file closes a role grant | `mem, active, damaged, none, none, view, true` | `none`, none |
| damaged file, agent in no project | `mem, outside, damaged, none, none, view, true` | `view`, full |
| Everyone `all` does not open an own pick | `mem, active, ok, view-picked-0, view-all, none, true` | `view`, scoped, main no, {} |
| Everyone `all`, no own entry | `mem, active, ok, none, view-all, manage, true` | `view`, full |
| old client | `mem, active, ok, chat-picked, none, none, false` | `none`, none |

Cases that are not level cases (the same file, key `"other"`; WO-1 adds them by hand): a chat that `b` started is
**not** in the scope of another shared person `c` (records are per person); `manage` with a pick is refused at save (`sharingManageNeedsAllChats`); an entry of `p1` does not reach an
agent that moved out of `p1`; a member who becomes admin gets rule 2.

Named rows for started chats (in the file):

| Name | Row (`who, place, file, own, everyone, access, capability, started`) | Answer |
|---|---|---|
| Everyone `chat` pick plus a started chat | `mem, active, ok, none, chat-picked, none, true, visible` | `chat`, scoped, main no, {t2, t4} |
| the same after Everyone changes to `view` | `mem, active, ok, none, view-picked, none, true, visible` | `view`, scoped, main no, {t2, t4} (reads the started chat, cannot write) |
| the same after Everyone is removed | `mem, active, ok, none, none, none, true, visible` | `none`, none (rule 7) |
| own `view` pick plus an older started chat | `mem, active, ok, view-picked-0, none, none, true, visible` | `view`, scoped, main no, {t4} |
| the owner hid the started chat | `mem, active, ok, none, chat-picked, none, true, hidden` | `chat`, scoped, main no, {t2} |

Save cases: a stale revision gives `Stale`; a chat start by `b` records the task in `b`'s started record, changes no
entry and keeps the revision; a chat start by `c` who has only Everyone makes **no** entry for `c`; the 2001st start
of one person is refused; `set` with `hiddenStarted` for `c` sets the marks of `c` and of nobody else; a `set` that
does not name `c` keeps the started record of `c`; a `set` that removes `b`'s entry while no Everyone entry exists
drops `b`'s started record; prune removes `c` after `c` leaves the member list; prune removes `t1` after the thread is
deleted; 201 members are refused; a damaged file is not written by a chat start (the start is refused for the
sharee, who has no access then).

## 9. IPC (renderer to main)

`packages/contracts/src/ipc-endpoints.ts`, group `projects` (`:1953-1981` V), in the style of its neighbours:

```ts
getSharing:     scopedRequest<string, ProjectSharing>()("projects:get-sharing"),
setSharing:     scopedRequest<SetProjectSharingInput, ProjectSharing>()("projects:set-sharing"),
listShareChats: scopedRequest<ListProjectShareChatsInput, ProjectShareChatsPage>()("projects:list-share-chats"),
leave:          scopedRequest<string, void>()("projects:leave"),
sharingChanged: event<ProjectSharingChangedEvent>()("projects:sharing-changed"),
```

Mirrors that must change in the same commit (`packages/contracts/AGENTS.md`, "One channel list, two mirrors"):

| Mirror | File |
|---|---|
| Preload bridge and decoders | `src/preload/index.ts`, `src/preload/project-decoding.ts` |
| Preview mock (a real in-memory implementation) | `src/renderer/src/preview/mock-codebot.ts`, `src/renderer/src/preview/mock-projects.ts` |
| Electron handlers | `src/main/ipc/project-handlers.ts`, `src/main/ipc/project-inputs.ts` |
| Tauri core | `crates/core/src/channels/projects.rs`: `GROUP.events` (WO-1); `GROUP.requests` and `GROUP.remote` with the handlers (WO-2B-1, row CP-162). Until then the coverage document shows 4 `PORT` rows |
| Tauri remote client | `crates/workflow-app/src/projects/remote.rs` `route()` (`:43-73` V), with `Some("project-sharing-v1")` |
| Generated Rust contracts | `bun run gen:rust-contracts` writes `crates/contracts/src/generated.rs` from `ipc-endpoints.ts` (`scripts/gen-rust-contracts.ts:1-3` V). Its default groups are `providers`, `explorer`, `app` (`:25` V); `projects` is not in them, so the output does not change (checked in WO-1). |
| Rust route codecs | `bun crates/team/tests/ts/record-wire.ts` writes `crates/team/data/wire-schemas.json`; it must hold the 4 new routes. `record-team.ts` in the same folder refreshes the capability fixtures. |
| Coverage document | `bun crates/tauri-shell/tools/ipc-coverage.ts --write` refreshes `docs/rust-migration/status/tauri-ipc.md` |

Local server (the host owner at the host): the handlers talk to the share store with the local owner as actor.
Joined server: POST to the Team API; without the capability: `error.project.serverTooOld`.

## 10. Texts

All in `packages/i18n/src/messages/en/project.ts` and `en/error/project.ts`. English only (`AGENTS.md`). The UI texts
are in `05-screens.md`. New error texts:

| Key | Text |
|---|---|
| `error.project.sharingOwnerOnly` | Only the project owner or a server admin can change who this project is shared with. |
| `error.project.sharingStale` | Someone else changed the sharing of this project. Check the list and save again. |
| `error.project.sharingNeedsTrust` | People who can chat can make these agents run commands on this computer. Confirm that you trust them, or set the folder lock to Strict or Normal first. |
| `error.project.sharingUnknownMember` | One of these people is not a member of this server, or is an owner or admin who already has access. |
| `error.project.sharingUnknownChat` | One of the selected chats no longer exists. Open the list again. |
| `error.project.sharingManageNeedsAllChats` | A person who can manage a project sees all its chats. Choose "All chats", or a lower level. |
| `error.project.sharingNotShared` | This project is not shared with you by name, so you cannot leave it. |
| `error.project.chatNotShared` | This chat is not shared with you. |
| `error.project.sharingLimit` | A project can be shared with at most {limit} people. |
| `error.project.sharingEntryChatLimit` | One person can have at most {limit} picked chats in a project. |
| `error.project.sharingProjectChatLimit` | A project can have at most {limit} picked and hidden chats over all people together. |
| `error.project.sharingChatLimit` | You started too many chats in this project. Ask the owner to delete old chats, or to choose "All chats". |

Existing text that changes: `error.project.ownerOnly` stays as it is (old clients show it).

## 11. Old and new versions

| Host | Client | Member is | Result |
|---|---|---|---|
| new | new desktop | sharee, `full` | Project in the list with `sharing`; agents grouped; all chats. |
| new | new desktop | sharee, `scoped` | Project in the list; agents grouped; only chats in the scope; closed main chat shows the state S-9. |
| new | old desktop, phone, web without the capability | sharee, `full` | No shared project in list, search or activity. The agents show, ungrouped, with the right level. |
| new | old desktop, phone, web without the capability | sharee, `scoped` | The agents are hidden. Nothing shows. |
| new | any | not a sharee | As today. |
| old | new | any | Capability absent. No Share action, no People tab, no "Leave". |
| new TS host | new Rust client, and the reverse | any | The same wire. The same rule file. |
| new | old desktop, phone, web without the capability | has a role grant on the agent **and** an entry | The entry wins. With a pick the agents are hidden from that client; with all chats they show with the level of the entry. The page warned the owner before the save (`takesAway`, `takesAwayLevel`). |
| new host, then downgrade | any | sharee | The share file is ignored. No access through shares. **An entry no longer narrows a role grant**: a person with a role or Everyone grant on an agent has its level and all its chats again, as before the feature. The changelog says so. |

No released protocol changes its meaning. Protocol 10 gets one optional capability. `bun run test:team-legacy-clients`
and `bun run test:team-protocol-v10` must pass.
