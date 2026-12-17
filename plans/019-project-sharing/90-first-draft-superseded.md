> **SUPERSEDED on 2026-12-16. Do not build from this file.** It gave one level per agent and no chat selection.
> Read `00-index.md`. This file stays only as a record of the first design and its evidence.

# Plan 019: Share a project and its agents with members of the same server

> **Executor instructions**: Each phase is a separate job for one builder. A builder reads the whole plan first,
> then does only its phase. Follow the steps in order. If a STOP condition occurs, stop and report.
>
> **Drift check**: `git diff --stat caf04a496..HEAD -- crates/host/src/api_routes/projects.rs crates/host/src/api_events.rs crates/host-admin/src/access.rs crates/core/src/channels/host crates/core/src/channels/projects.rs crates/workflow-app/src/projects src/main/team-api/route-projects.ts src/main/team-api-server.ts src/main/agent-access-store.ts packages/contracts/src/ipc-projects.ts packages/contracts/src/team-protocol/projects-v1.ts packages/contracts/src/team-protocol/current.ts src/renderer/src/features/projects`.
> Every line number in this plan is from commit `caf04a496`. Read a file again before you rely on a line number.

## Status

- **Priority**: P1
- **Effort**: L (about 9 builder jobs)
- **Risk**: HIGH (access control, two host implementations, released wire protocol)
- **Depends on**: the bug-fix branches in "Branch and merge order"; user answer Q1 before phase 1 (Q2, Q3, Q4 can wait)
- **Category**: feature, security
- **Planned at**: commit `caf04a496` of `ibrahimbisen/CodeBot`, 2026-12-16
- **Scope of this document**: planning only. No app code was changed.

## Why this matters

Today a project on a server belongs to one person. A member sees only the projects that they made. The server
owner cannot give another member one project without work on the Roles page, and a member cannot give their project
to a colleague at all. The user asked: "share projects and the agents within them within servers and within other
users of this application that are registered in the server".

Most of the access machinery exists. The missing parts are small and exact: a share list per project, one more input
to the agent level, a wider project filter, three routes, one screen, and safe behaviour when access ends.

## Words in this plan

| Word | Meaning |
|---|---|
| host | The computer that runs the server and its agents. |
| member | A person who joined the server. Server roles: `owner`, `admin`, `member` (`TeamRole`). |
| project owner | The member whose id is in `ProjectSummary.ownerId`. `null` means the host owner made it. |
| share | One entry: a member id and a level, for one project. |
| level | `view`, `chat` or `manage`. The same words as `agent-access-v1`. |
| sharee | A member who has a share. |
| TS host | The TypeScript host: `src/main`, `src/backend`. Linux builds and Linux home servers run it. |
| Rust host | The Rust host: `crates/`. The Mac and Windows apps run it. |

Do not call the feature "sharing" alone in code or UI text. `ServerSharingPanel.tsx` and `host-borrow-v1` already use
"sharing" for "share this computer". Use "project sharing" and `projectShares` / `project_shares`.

## Current state (with evidence)

### C1. Two host implementations ship

- `docs/codebot/releases.md:22-29`: since 2026-12-15 the Mac and Windows builds are the Rust/Tauri app. "Linux is
  still the Electron build."
- `.github/workflows/release.yml:74-78, 318-322, 633, 792`: the jobs `build-macos` (Electron), `build-macos-tauri`,
  `build-windows`, `build-linux`.
- So each host change in this plan is made twice: in `src/main` + `src/backend`, and in `crates/`. The renderer
  (`src/renderer`) and the contracts (`packages/contracts`) are shared.
- The phone app is in another repository, `ibrahimbisen/CodeBot-Phone`, with copies of `packages/` (`README.md:22-38`).
  It is not in this worktree.

### C2. Server, members, roles, sign-in

- Server roles are `owner`, `admin`, `member`. `canAdministerServer` in `packages/contracts/src/ipc-team-host.ts` is
  the one role check (`docs/architecture/team-api.md`, "Mobile member controls").
- Accounts, memberships and invitations are in the account service (D1 `remote_memberships`, `remote_invites`).
  Chats, files and agents stay on the host (`AGENTS.md`, "Product constraints").
- Rust request path: `TeamHost::handle` (`crates/team/src/host.rs:337`), then `host_routes`
  (`crates/host/src/api_server.rs:949`), `authenticate_session` (`crates/team/src/store.rs:1524`), then
  `RouteServices::route` (`crates/host/src/api_routes/mod.rs:554`). The handler gets `request.member` with `id` and
  `role`. (From a scout report; the file names are verified, the line numbers are not.)
- Any member can read the member list: `GET /v1/team/members` (`crates/team/src/host.rs:498`,
  `src/main/team-api/route-team.ts:128`). It returns email addresses to every member (`plans/README.md`, finding 10).

### C3. Agent access levels exist (reuse them)

- `agent-access-v1`: each member has a level per agent: `none`, `view`, `chat`, `manage`
  (`docs/architecture/servers.md:1698-1752`).
- TS: `agentAccessLevel` (`src/main/agent-access-store.ts:38-54`). Rust: `level`
  (`crates/host-admin/src/access.rs:238-260`). Both: owner and admin get `manage`; the member who made the agent
  (`owners`) gets `manage`; else the highest of Everyone and the member's roles.
- **The default is `none`**, not `manage`: `state.everyone[agentId] ?? "none"` (`agent-access-store.ts:46`).
  `docs/architecture/servers.md:1711` says `manage`. The doc is wrong. So a plain member sees only the agents that
  they made, plus what a role gives.
- The state is a preference file, `codebot-agent-access-v1.json`, by server id, with a revision and a 409 on a stale
  save. It is not in the database and has no migration (`servers.md:1728-1737`).
- Every level check goes through one function per host:
  - TS: `TeamApiServer.agentLevel` and `#blockedAgentIds` (`src/main/team-api-server.ts:2842-2861`), plus
    `agentAccessSnapshot` in `src/main/team-api/route-agent-access.ts:28,43`.
  - Rust: the `TeamAgents::level` port, implemented by `AppAgents::level`
    (`crates/core/src/channels/host/team_routes.rs:87-92`). `AgentView::hidden_ids`
    (`crates/host/src/api_routes/agent_view.rs:115-153`) and `require_level` use it.
- Levels are read on each request and on each event send. They are not cached per connection
  (`team-api-server.ts:2842-2847`, `1986-1995`; Rust `broadcast_agent_event`, `crates/host/src/api_events.rs:308`).
- Roles UI exists: `ServerRolesSection.tsx`, `packages/ui/src/features/servers/ServerRoles.tsx`, and the role menu in
  `ServerMembersSection.tsx`. There is no per-project and no per-agent access screen.

### C4. Gaps in the Rust host (they matter here)

| Gap | Evidence |
|---|---|
| `agent-access-v1` routes are not served. A member of a Mac or Windows host cannot read their own levels (`mine`). | `crates/host/src/api_routes/host_more.rs:14-16`, `crates/host/tests/host_more.rs:113` |
| `agent-access-changed` is never sent. | `crates/host/src/ports.rs:149` (empty default) |
| A removed member is not removed from roles, and member changes are not audited. | `crates/host/src/app.rs:130` (`NoMemberStores`), `crates/host/src/ports.rs:363-387` |
| The audit route has no handler in the Rust host. | scout report; route only in `crates/team/src/api.rs` (not verified by me) |

### C5. Projects: one owner, no share list

- Tables `cb_projects` and `cb_project_chats`, 3 migrations, the same in TS
  (`src/backend/projects/migrations/0001..0003`) and Rust (`crates/db/src/project_migrations.rs:82-86`).
  `cb_projects` has `owner_id` (one id) and `agent_ids_json`. There is no member or share table.
- `access_level` on a project is the **folder lock** (`strict`, `normal`, `edit`, `open`), not member access.
- An older build refuses project tables with a newer migration: `NewerProjectSchemaError`
  (`src/backend/projects/project-schema.ts:28-33, 105-107`). So a new migration breaks a downgrade.
- Project routes, Rust (`crates/host/src/api_routes/projects.rs`) and TS (`src/main/team-api/route-projects.ts`), do
  the same thing:
  - `mine(project)` = admin, or `ownerId == member.id` (Rust `:177-179`, TS `:107`).
  - `list` returns only `mine` projects (Rust `:246-249`, TS `:124-128`).
  - `own()` guards get, update, archive, restore, delete, folders, agents, list-chats, start-chat. `own_chat()` guards
    the chat routes. Search and activity are filtered (Rust `:276-368`, TS `:129-214`).
  - `add-agent` is admin only (Rust `:317-325`, TS `:174-179`).
  - A member creates projects only below `Member projects/<member id>`, with the Strict or Normal lock (Rust
    `:250-268`, TS `:131-142`).
  - A member with no `memberProjectsRoot` gets 403 on every project route (Rust `:236-239`, TS `:102`).
  - The explorer routes let a member in only for an agent of a project that they own (Rust `:400-410`).
- Project events on the wire: `projects-changed`, `project-chats-changed`, `project-activity-changed`
  (`packages/contracts/src/team-protocol/projects-v1.ts:70-74`).
  - Rust host: admins get all; a member gets the events of projects they own, from a cache that only a project list
    fills (`projects.rs:419-506`).
  - TS host: **admins only** (`src/main/team-api-server.ts:1036-1046`).
- The project wire payload is free JSON (`plainJson`, `projects-v1.ts:42-57`), and `isProjectSummary`
  (`packages/contracts/src/ipc-projects.ts:180-202`) checks known fields only. A new optional field on
  `ProjectSummary` passes old codecs and old clients.

### C6. Live updates are incomplete today

- `encode_for` in `crates/host/src/api_events.rs:151-179` drops an event type that its encoder does not know. Joined
  computers then miss live updates (proved by the coordinator for thread events).
- Desktop clients on the WebRTC transport drop project events (TS `src/main/team-webrtc-client-transport.ts:1468-1482`,
  Rust `crates/servers/src/webrtc.rs:1396-1415`; scout report, not verified by me). Branch
  `fix/project-list-live-sync` changes exactly these files.
- No client reloads projects after a reconnect or an `event-reset` (scout report). The same branch adds
  `projects-reload.test.tsx`.
- "Unassigned" in the sidebar is the fallback when the section `project:<id>` of an agent does not exist
  (`packages/ui/src/features/sidebar/stores/data-store.ts:444-447`, `WorkspaceSidebar.tsx:293-310`). An agent whose
  project the client does not have lands there.

### C7. What an agent can reach on the host

| Fact | Evidence |
|---|---|
| The default agent access is `full`. | `packages/contracts/src/ipc-agents.ts:36` |
| Auto-approve is on by default; only an admin changes it. | `packages/contracts/src/ipc-approvals.ts:79`, `src/main/team-api/route-agent-admin.ts:63` |
| A project's folder lock replaces the agent's access. `open` means no lock. | `src/backend/lock/lock-level.ts:14-21` |
| Member agents run as the same OS user as the owner. Only the provider sandbox keeps a shell command in. | `docs/architecture/servers.md:1199-1203` |
| Any member with `chat` on an agent can answer its prompts and approvals, not only the sender. | `src/main/team-api/route-agents.ts:101-105, 336`; Rust `crates/host/src/api_routes/agents.rs:297-307` |
| An approval can be owner-only (`ownerOnly`), used today for Vault card fill and feedback. | `src/backend/agent/attention-registry.ts:872-873` |
| There is no private chat per member. `view` reads every thread of the agent. | `src/main/team-api/route-agent-conversation.ts:45-57` (scout) |
| Each message records its sending member (`senderMember`). | `src/backend/mailbox-store.ts:687` (scout) |
| Memories are per agent, not per member. `view` reads them, `manage` edits them. | `src/main/team-api/route-agent-memories.ts:33`, `route-agents.ts:238` (scout) |
| Vault, provider accounts, connectors, browser profiles, Computer Use: admin only to manage. The agent can use what it is allowed to use. | `route-vault.ts:101`, `route-provider-accounts.ts:92`, `route-connectors.ts:22`, `route-browser-profiles.ts:49`, `route-agent-admin.ts:93` (scout) |
| A member who sees an agent can open, drive and preview its browser tabs that are not private. | `src/main/team-api/route-browser.ts:63-73, 117-167` (scout) |
| With `mcp-member-access-v1`, a member reads the MCP server list with `env` and header values. | `docs/architecture/integrations.md:93` (scout) |
| Attachments by id, and the whole shared folder, have no agent check. | `servers.md:1747`, `src/main/team-api/route-files.ts:76-139` (scout) |
| Usage is stored per agent, with no member column. The "person" of an agent is its maker, so a sharee spends the maker's provider accounts. | `src/backend/migrations/0015-agent-usage.ts:7-20`, `src/main/host-borrow-service.ts:210-218` (scout) |
| A level drop or a member removal does not stop a running turn or remove queued messages. | scout; the only `stopTurns` caller is `host-borrow-service.ts:367` (verified: `grep stopTurns`) |
| Any `chat` member can edit, cancel and interrupt queue items of another member. | `src/main/team-api/route-agents.ts:386-396` (scout) |
| The audit log has 8 kinds; older clients skip an unknown kind. Sends and approval answers are not logged. | `packages/contracts/src/ipc-server-audit.ts:22-36`, `servers.md:1768` |

### C8. Clients

| Client | Projects today | Evidence |
|---|---|---|
| Desktop (Mac, Windows, Linux) | Full project UI. `ProjectSettingsDialog.tsx:88-94` has tabs general, folders, agents, providers, danger. No share UI. | verified |
| Web client | Shows no projects and drops the project events. | `src/renderer/src/features/web-client/web-runtime.ts:632-638` (verified) |
| Phone | Other repository. No project UI text in `packages/i18n/src/messages/en/mobile/` (scout). | UNVERIFIED |

### What already exists and is reused

1. Members, invitations, sign-in, sessions. No change.
2. The four agent levels and all their route gates, event filters, push filters and the agent tool rule
   (`list_agents` and `send_message` keep the sender's levels, `servers.md:1716-1726`).
3. The preference-file store pattern with revision and 409 (`AgentAccessStore`).
4. The audit log store and its screen.
5. Project routes, the project event filter per member (Rust), `claimAgents`.
6. `stopTurns` in both hosts (`src/backend/agent-service.ts:2618`, `crates/agent-host/src/people.rs:44`).
7. `ownerOnly` approvals in the attention registry.
8. The capability system for old and new peers (`TEAM_CAPABILITY_REGISTRY`, protocol 10).

Nothing of project sharing itself exists: no store, no route, no screen, no text.

## The design

### D1. Data: one new preference file on the host

File `codebot-project-shares-v1.json` in the same folder as `codebot-agent-access-v1.json`:

```json
{
  "version": 1,
  "servers": {
    "<serverId>": {
      "revision": 4,
      "projects": {
        "<projectId>": {
          "everyone": null,
          "members": { "<memberId>": "chat" },
          "trustedFullAccess": false
        }
      }
    }
  }
}
```

- `everyone`: `null`, or a level for every member of the server.
- `members`: at most 200 entries. Levels: `view`, `chat`, `manage`.
- `trustedFullAccess`: the owner confirmed the warning of D6 for this project.
- One revision per server. A save sends the revision that it read; a stale save gets 409; the client reads again.
- A file that does not decode closes all project shares (no grant) until the next save. This is the rule of the
  agent access file.
- No database migration. An older build ignores the file and does not rewrite it, so a downgrade and a later upgrade
  keep the shares. During the downgrade the shares give no access (fail closed).
- Nothing goes to the account service.

### D2. Effective agent level

```
effective(member, agent) =
  manage                         if the member is owner or admin        (today)
  max( agentAccessLevel(...),                                           (today)
       projectLevel(member, projectOf(agent)) )                         (new)

projectLevel(member, project) =
  none                           if there is no project, or it is archived
  manage                         if project.ownerId == member.id
  max( share.everyone, share.members[member.id] )   else, or none
```

- The host keeps an in-memory index `agentId -> projectId` and `projectId -> { ownerId, archived }`. It builds the
  index at start-up, before the Team API accepts a request, and again on each `projects:changed`. With no index the
  project part is `none`.
- An agent is in at most one project: `addAgent` takes it out of its source project
  (`src/backend/projects/project-service.ts:892-904`). If an index build still finds an agent in two projects, use
  the highest level.
- Because the level is derived, an agent that moves into a shared project is open to the sharees at once, and an
  agent that moves out is closed at once. No copy of levels can go stale.
- All existing gates, event filters, push filters and the agent tool rule use the effective level without a change
  of their own, because they all call the one level function (C3).
- New effect for today's servers: a project owner gets `manage` on an agent that an admin put into their project.
  Today that member already reads its chats and files through `own_chat` and the explorer check. State it in the
  changelog.

### D3. Project permission table

"Project owner" is the member in `ownerId`. Server owner and admins can do everything, as today.

| Action | view | chat | manage | project owner | server owner / admin |
|---|---|---|---|---|---|
| See the project and its agents in the sidebar | yes | yes | yes | yes | yes |
| Read all chats of its agents, also those of other people | yes | yes | yes | yes | yes |
| Read agent files and the file tree (explorer read, git status, log, diff) | yes | yes | yes | yes | yes |
| Read agent memories | yes | yes | yes | yes | yes |
| Send a message, start a project chat, side question | no | yes | yes | yes | yes |
| Interrupt, edit the queue, pin or archive a chat, set the chat model | no | yes | yes | yes | yes |
| Answer the agent's questions and approvals (see D6 for the limit) | no | yes | yes | yes | yes |
| Make the agent run commands and change files (through chat) | no | yes | yes | yes | yes |
| Change files directly (explorer write, create, rename, trash) | no | no | yes | yes | yes |
| Edit agent settings, instructions, routines, memories, skills | no | no | yes | yes | yes |
| Edit project name, colour, instructions, reply rule, default model | no | no | yes | yes | yes |
| Add, create or remove agents; folders; folder lock; provider use; archive; restore; delete | no | no | no | yes (as today) | yes |
| Agent runtime access, auto-approve, Computer Use, browser profile, vault, provider accounts | no | no | no | no | yes (as today) |
| See who the project is shared with; share, change levels, stop sharing | no | no | no | yes | yes |
| Leave the project | yes | yes | yes | no | no |

Why three levels: the hosts already enforce exactly these three on every agent route. Fewer levels would need new
gates; more levels would need a new concept.

Why `manage` cannot add or create agents: the maker of an agent keeps `manage` on it for ever through `owners`
(`agent-access-store.ts:45`). A sharee who made an agent would keep it after the share ends.

### D4. Wire protocol

New capability `project-sharing-v1`, appended at the end of `TEAM_CAPABILITY_REGISTRY` with `V10`
(`packages/contracts/src/team-protocol/current.ts:939` is the last entry today). New file
`packages/contracts/src/team-protocol/project-sharing-v1.ts`.

| Route (POST, body `{ input }`) | Who | Answer |
|---|---|---|
| `/v1/projects/sharing/get` `{ projectId }` | project owner, admin | `ProjectSharing` |
| `/v1/projects/sharing/set` `{ projectId, revision, everyone, members, trustFullAccess? }` | project owner, admin | `ProjectSharing`; 409 `error.project.sharingStale`; 400 `error.project.sharingNeedsTrust` (D6) |
| `/v1/projects/sharing/leave` `{ projectId }` | a sharee | `{}` |

```ts
export type ProjectShareLevel = "view" | "chat" | "manage";
export interface ProjectShareMember { memberId: string; level: ProjectShareLevel }
export interface ProjectSharing {
  projectId: string;
  revision: number;
  everyone: ProjectShareLevel | null;
  members: ProjectShareMember[];
  trustedFullAccess: boolean;
  /** Facts for the warning box of the share screen. */
  exposure: { folderLock: ProjectAccessLevel; fullAccessAgents: number; autoApproveAgents: number };
}
```

`ProjectSummary` gets one optional field, set by the host for the member who asks:

```ts
sharing?: { myLevel: ProjectShareLevel | "owner"; shared: boolean };
```

- `myLevel` is `"owner"` for the project owner and for server owners and admins.
- `shared` is true when the project has at least one share. A sharee does not get the list of the other sharees.
- The host adds `sharing` only for a client that sent `project-sharing-v1`.

New optional event `project-sharing-changed` `{ projectId }`, sent with the capability to the members who see the
project before or after the change. Add its decoder to `optional-events.ts` and to `eventCapability`
(`src/main/team-api-server.ts:3412-3443`). After a change the host also sends, to each connection:
`projects-changed` (member-filtered list) and a new `agents-changed`, so sidebars change without a reload. On the
TS host also `agent-access-changed` (`team-api-server.ts:2901`).

Compatibility:

| Pair | Behaviour |
|---|---|
| New host, old client that is a sharee | The agents show, with the right level, outside a project group ("Unassigned"). The project list does not include the shared project, so the old client shows no owner-only button that fails. |
| Old host, new client | The capability is absent. The Share action and the People tab are hidden (`AGENTS.md`, "Gate the client on the host capability"). |
| New TS host, new Rust client, and the reverse | Same wire. Phase 2a and 2b use one recorded fixture. |
| Web client, phone | They show no projects today. They see the shared agents with the right level. No project grouping. |

No released protocol changes its meaning. Protocol 10 gets one more optional capability. Check
`bun run test:team-legacy-clients` and `bun run test:team-protocol-v10` (capability limits, both directions).

### D5. IPC (renderer to main)

In `packages/contracts/src/ipc-endpoints.ts`, group `projects`: requests `projects:get-sharing`,
`projects:set-sharing`, `projects:leave`; event `projects:sharing-changed`. They are server-scoped like the other
project endpoints. Types in `packages/contracts/src/ipc-projects.ts`. Mirrors: `src/preload/index.ts` (and
`src/preload/project-decoding.ts`), `src/renderer/src/preview/mock-codebot.ts` + `mock-projects.ts`,
`src/main/ipc/project-handlers.ts` + `project-inputs.ts` (Electron), `crates/core/src/channels/projects.rs`
(`GROUP.requests`, `GROUP.remote`, `GROUP.events`) and `crates/workflow-app/src/projects/remote.rs` (`route`) for
the Tauri app. For the local server the handler talks to the share store. For a joined server it posts to the Team
API and refuses with `error.project.serverTooOld` when the capability is absent.

### D6. Security and privacy

**What a sharee gains.** A share is not only "see a chat". It is the use of an agent that runs on the host:

| Level | The person gains |
|---|---|
| `view` | Every chat of the project's agents, old and new, of every person. The agents' memories. The files of the agents' workspaces and project folders (read). The agents' open browser tabs that are not private (C7). The MCP server list with its `env` values when `mcp-member-access-v1` is on (C7). |
| `chat` | All of `view`. Plus: the agent acts for them on the host as the host's OS user. With the folder lock `open`, or an agent with `full` access and no lock, that is every file of that OS user, the shell, the signed-in browser profile of the agent, the vault items that the agent may use, the connectors, Computer Use when it is on, and the provider subscription of the agent's maker. They can answer approvals. |
| `manage` | All of `chat`. Plus: edit the agent's instructions, memories, routines and skills, and change project files directly. A routine keeps running after the share ends. |

**Limits that this plan adds (all on the host, not only in the UI):**

1. **Trust gate.** `sharing/set` refuses to give `chat` or `manage` to a member (or to Everyone) when the project's
   folder lock is `open`, or when one of its agents has no enforced lock (`lockEnforced` is false,
   `src/backend/lock/lock-level.ts:20-22`), unless the request has `trustFullAccess: true`. The answer is 400
   `error.project.sharingNeedsTrust`. The host stores `trustedFullAccess` and writes an audit entry. A later change of
   the lock to `open` on a shared project by the project owner (a member) is already refused
   (`refuse_open_access`, `projects.rs:150-156`); an admin who does it gets the same trust question in the UI
   (phase 5).
2. **Only the levels of D3.** A sharee cannot change the folder lock, folders, agents, runtime access, auto-approve,
   Computer Use, browser profile, vault or accounts. These stay with the project owner or the admins (C5, C7).
3. **Approvals.** Rule for the first version: a member with `chat` can answer the prompts and approvals of the agent,
   as with roles today. An `ownerOnly` approval stays owner-only. Phase 6 adds a project switch "Only the owner or an
   admin approves" that marks the approvals of project agents `ownerOnly`. See Q3.
4. **Revocation at once.** Levels are read on each request and each event (C3), so access to routes and events ends
   with the save. Phase 5 adds: on a level drop below `chat`, on leave, on member removal and on an agent that moves
   out of the project, the host stops the running turns that this member started on the affected agents and removes
   this member's queued messages. It uses the sender of the turn (`senderMember`, `requesterIds`) and `stopTurns`.
   Work that already ran, files that the agent changed and routines that a `manage` sharee made are not undone. The
   UI says so.
5. **Audit.** New kinds in `server-audit-v1`: `project-shared` (member or Everyone, level), `project-share-level`
   (old and new level), `project-unshared`, `project-left`, `project-trust` (the trust gate was confirmed). Each keeps
   the project name and member name of that time, like the existing kinds. Older clients skip unknown kinds.
6. **Fail closed.** No index, no file, a file that does not decode, an archived project, an unknown member id: no
   grant. A share for a member who is no longer in the member list gives nothing and is removed at the next save and
   at start-up.
7. **Names only.** The share screen shows member names and pictures from the member list. A sharee gets
   `sharing.shared` and their own level, never the list of other sharees.
8. **Secrets.** No new route returns a secret. `ProjectSharing.exposure` holds counts only. Logs of the share store
   hold ids and levels, never file content. Keep the redaction rules of `AGENTS.md`.

**Accepted risks in the first version (stated to the user, not fixed here):**

- No private chats: a sharee reads the owner's old chats with these agents (Q1).
- Memories are common to all users of an agent. What one person tells the agent can come back to another person.
- Cost: a sharee's work uses the provider accounts of the agent's maker (C7). There is no limit and no report per
  member. `senderMember` on each message is the only record.
- Any `chat` member can interrupt another member's turn and edit their queued messages (C7).
- The known limits of `agent-access-v1` stay: attachments by id, the common shared folder, channel messages,
  `read_agent` and `send_to_channel` from an agent (`servers.md:1744-1752`). An agent with `full` access can read the
  files of other agents on the host.
- The project tools of an agent list every project (`crates/agent-host/src/tools/projects.rs:83`, scout). A sharee can
  ask a shared agent for the names of other projects.
- Do not share a project with a person that you do not trust with the host's OS user, unless the lock is Strict or
  Normal. The share screen says this in plain words.

### D7. Live updates, offline, conflicts, simultaneous use

- **Live.** After each share change, project change, agent move, member removal: the host sends
  `project-sharing-changed`, member-filtered `projects-changed`, and `agents-changed`. The project event filter of
  both hosts changes from "owner" to "visible" (D2). The TS host starts to send project events to members (today
  admins only).
- **The host is the source of truth.** A client keeps no copy of the share list. It reads it when the People tab
  opens and on `project-sharing-changed`.
- **Reconnect.** After a reconnect or an `event-reset` the client reads agents, projects and (when the People tab is
  open) the share list again. The project reload comes from `fix/project-list-live-sync`.
- **Offline host.** No share change is possible; the client shows the usual offline state. Nothing is queued.
- **Conflicts.** Two people who edit the share list: the second save gets 409 and reads again (as on the Roles page).
  A share change during a project delete: the delete wins; the store drops entries of projects that do not exist at
  each save and at start-up.
- **Several people on one agent.** Messages queue in order. Consecutive messages join one turn only when the sender
  is the same (`src/backend/mailbox-store.ts:2061`, scout). Each message shows its sender. No change in this plan.

### D8. User experience

**Share (project owner or admin, desktop).**

1. Open the project menu in the sidebar, or Project settings. Choose "Share project…". This opens the new tab
   "People" of `ProjectSettingsDialog`.
2. The tab shows: the owner row; a row "Everyone on this server" with a level menu (Off, Can view, Can chat, Can
   manage); one row for each sharee with a level menu and Remove; and "Add people", a search of the server members
   who are not owner or admin and are not in the list.
3. A grey box "What they get" lists, from `exposure`: the folder lock, the number of agents with full access, the
   number of agents with auto-approve. Text in plain words, from D6.
4. If the trust gate applies, Save opens a confirmation: "People who can chat can make these agents run commands on
   <host name> with your files and accounts. Share only with people you trust." Buttons: "Share anyway", "Cancel",
   and a link "Set the folder lock to Normal first".
5. Save. On 409 the tab reads the list again and says "Someone else changed this. Check and save again."
6. There is no invitation step and no email. The sharee is already a member. A person who is not a member gets a
   normal server invitation first (the tab links to Server settings > Members).

**The sharee.**

1. The project shows in the sidebar and in the Projects page at once, with a small "Shared" mark and the owner's
   name. Its agents group under it.
2. With `view`, the composer is off and says "You can view this project. Ask <owner> for chat access." (Today the
   composer of a `view` agent is not off, `servers.md:1746`; this plan fixes it for project agents through
   `sharing.myLevel`.)
3. Project settings shows only what the level permits. Tabs that the level cannot use are hidden. A "Leave project"
   action is in the project menu.
4. Leave asks for confirmation, then the project and its agents go from the sidebar.

**Change, stop, edge cases.**

| Event | Result |
|---|---|
| Level changes | At once. The sharee's open screens update through the events. |
| Stop sharing with one person, or leave | The project and agents go from their sidebar. Their running turns stop and their queued messages are removed (phase 5). An open chat shows "You no longer have access to this project." |
| Agent moves into a shared project | Sharees get it at once. The mover sees first: "N people who share this project will get access to <agent>." |
| Agent moves out, or the project is deleted | Access through the project ends at once. Access through a role stays. A deleted project's share entry is removed. The agents stay with the host, as today. |
| Project archived | Shares give no access while it is archived. Restore brings them back. |
| Agent deleted | Nothing to do; the index is rebuilt. |
| Member removed from the server, or leaves it | Their shares are removed. Their sessions close, as today. |
| Member becomes admin | They have full access anyway. The share entry stays and is harmless. |
| Project owner is removed from the server | The project keeps its `ownerId`. Admins still manage it and its shares. Out of scope: transfer of project ownership. |

## Branch and merge order

- Worktree: `/Volumes/WD 4TB/WD 4TB/Open Bot Code Work/project-sharing`. Branch: `feature/project-sharing`, from
  `caf04a496` of `ibrahimbisen/CodeBot` (remote name `codebot`). All code work stays in the folder
  `/Volumes/WD 4TB/WD 4TB/Open Bot Code Work/`.
- The CloudSync folder `Applications/Open Bot Code/CodeBot/` is an old copy from about 2026-12-08 with no `crates/`
  and no `.git`. Do not read, build or edit code there.
- Builds and tests run on this Mac mini, in the worktree, with
  `CARGO_TARGET_DIR="/Volumes/WD 4TB/WD 4TB/Open Bot Code Work/target"`. Run one heavy command at a time.
- Never push to `main`: a push to `main` of `codebot` ships a release. A push needs the user's word. Broad checks and
  E2E run on GitHub from a branch `test/project-sharing` (`AGENTS.md`, "E2E on GitHub"); that push also needs the
  user's word.
- Commits are the user's. No AI author, committer or co-author line.
- Sibling branches at the same base, and what this feature needs:

| Branch | Files in common with this plan | Needed before |
|---|---|---|
| `fix/project-list-live-sync` | `crates/host/src/api_events.rs`, `crates/servers/src/events.rs`, `crates/servers/src/webrtc.rs`, `projects-context.tsx` | **Must be merged before phase 2b and phase 3.** The feature depends on live project events and on the reload after reconnect. |
| `fix/joined-server-subagents` | `packages/contracts/src/team-protocol/current.ts`, `crates/team/data/capability-registry.json`, the capability fixtures | **Must be merged before phase 1.** Both append to the capability registry and re-record the same fixtures. |
| `fix/thread-view` | `crates/host/src/api_events.rs`, `crates/host/src/api_routes/threads.rs` | Merge before phase 2b (same file). A sharee who watches a thread needs its fix. |
| `fix/side-panel-options` | `src/renderer/src/features/servers/server-capabilities.ts`, `scripts/ci-e2e-suites.ts` | Merge before phase 3 and phase 4, or accept a small conflict. |

- When the fixes are on `main`: in the worktree run `git fetch codebot && git merge codebot/main` (merge, not rebase:
  `docs/codebot/agent-brief.md:64`). Then start phase 1.
- Each phase is one or more commits on `feature/project-sharing`. Builders that run side by side use their own
  worktree and branch from `feature/project-sharing` (`feature/project-sharing-2a`, `-2b`, `-3`) and merge back in
  phase order.

## Commands you will need

Set first: `export CARGO_TARGET_DIR="/Volumes/WD 4TB/WD 4TB/Open Bot Code Work/target"`.

| Purpose | Command | Expected result |
|---|---|---|
| Install (new worktree) | `bun install --frozen-lockfile` | exit 0 |
| Contracts types | `bun run typecheck:contracts` | exit 0 |
| Node types | `bun run typecheck:node` | exit 0 |
| Renderer types | `bun run typecheck:renderer` | exit 0 |
| Rust contract data current | `bun run check:rust-contracts` | exit 0 |
| Capability limits | `bun run test:team-legacy-clients` and `bun run test:team-protocol-v10` | pass |
| One TS test file | `bun run test:desktop -- <path>` | pass |
| Tests of changed TS files | `bun run test:changed` | pass |
| Rust tests of one crate | `cargo test -p <crate> --locked` (`codebot-host-admin`, `codebot-host`, `codebot-core`, `codebot-workflow-app`, `codebot-team`, `codebot-servers`) | pass |
| Lint changed files | `bunx biome check --max-diagnostics=none <paths>` | exit 0 |
| Team API E2E of the TS host | `bun run test:team-api-routes` | pass |
| New E2E | `bun scripts/project-sharing-e2e.ts` | report in `.codebot-build/project-sharing-e2e/report.json`, all checks true |

Do not run `bun run typecheck`, `bun run format` or the full test suites (`AGENTS.md`, "Checks").

## Phases

Order and what runs side by side:

```
phase 0  (merge the fixes)
   |
phase 1  contracts            <- one builder, blocks all
   |
   +-- phase 2a  TS host   --+
   +-- phase 2b  Rust host --+--  side by side, no common file
   +-- phase 3   desktop UI --+
   |
phase 4  IPC glue + E2E      <- after 2a, 2b, 3
   |
phase 5  access end + cleanup  (5a TS, 5b Rust side by side)
   |
phase 6  owner-only approvals (optional, needs Q3)
phase 7  docs, changelog, release notes  (can start after phase 4)
```

Each phase leaves the app working: until phase 4 no screen can reach the feature, and a host without the capability
behaves as today.

### Phase 0: Base

1. Wait until `fix/joined-server-subagents`, `fix/project-list-live-sync` and `fix/thread-view` are on `main`.
2. `git fetch codebot && git merge codebot/main` in the worktree. Run the drift check at the top of this plan. If a
   file of "Current state" changed, read it again and correct the line numbers in this plan in the same commit.

**Done when**: `git log` shows the three fixes, and `cargo test -p codebot-host --locked` passes.

### Phase 1: Contracts (one builder; blocks all others)

Files:

- New `packages/contracts/src/team-protocol/project-sharing-v1.ts`: capability name, the three routes, codecs
  (`adminRoute(request, payload)` like `projects-v1.ts:59-64`), the event decoder.
- `packages/contracts/src/team-protocol/current.ts`: append `[PROJECT_SHARING_CAPABILITY, V10]` at the end.
- `packages/contracts/src/team-protocol/optional-routes.ts`: spread the codecs into `CODECS`.
- `packages/contracts/src/team-protocol/optional-events.ts`: add the event decoder to the union and the `??` chain.
- `packages/contracts/package.json`: the export of the new file (as `library-folders-events-v1` did, `:389`).
- `packages/contracts/src/ipc-projects.ts`: `ProjectShareLevel`, `ProjectShareMember`, `ProjectSharing`,
  `SetProjectSharingInput`, guards and parsers, the optional `sharing` field on `ProjectSummary` (also in
  `isProjectSummary`: accept `undefined` or a valid value), `ProjectOperations` methods, the changed-event type.
- `packages/contracts/src/ipc-endpoints.ts`: the three requests and the event of D5.
- `packages/contracts/src/ipc-server-audit.ts` and `team-protocol/server-audit-v1.ts` (`KNOWN_CHANGES`): the five
  kinds of D6.
- `packages/i18n/src/messages/en/project.ts` and `en/error/project.ts`: all texts of D8 and the new errors
  (`error.project.sharingStale`, `sharingNeedsTrust`, `sharingOwnerOnly`, `sharingUnknownMember`). English only.
- `src/preload/index.ts`, `src/preload/project-decoding.ts`: bridge and decode the new endpoints.
- `src/renderer/src/preview/mock-codebot.ts`, `mock-projects.ts`: a working mock (it stores shares in memory and
  returns `sharing` on summaries; not an empty answer).
- Temporary stubs so that types pass: `src/main/ipc/project-handlers.ts` answers `error.project.serverTooOld` for
  the three requests. Phase 4 replaces the stubs. (This is the one permitted stub: no screen reaches it yet.)
- Rust data: `crates/team/data/capability-registry.json`, `crates/team/data/wire-schemas.json`, and the fixtures
  under `crates/team/tests/fixtures/` that list capabilities. Regenerate them with their recorders
  (`crates/team/tests/ts/record-team.ts`, `record-wire.ts`) and `bun run gen:rust-contracts`. UNVERIFIED: the exact
  recorder commands; read `docs/rust-migration/status/p4-team.md` and the top of each recorder first.
- `crates/team/src/audit.rs`: the five audit kinds.
- `crates/workflow-app/src/projects/remote.rs`: `is_project_summary` accepts the optional `sharing` field.
  UNVERIFIED whether it already accepts unknown fields; add a test with the field present.

Tests:

- `bun run typecheck:contracts`, `typecheck:node`, `typecheck:renderer`.
- `bun run check:rust-contracts`, `bun run test:team-legacy-clients`, `bun run test:team-protocol-v10`.
- `cargo test -p codebot-team --locked`.
- Add fixtures for the new codecs to the decoder edge test of plan 018 (find it with
  `grep -rn "project-scaffold-v1" scripts`).
- Preload decoding is a protected area: add cases for the three payloads to the existing preload decoding test.

**Done when**: all commands above pass; a `ProjectSummary` with and without `sharing` decodes in TS and Rust; an old
capability list is unchanged (the fixture diff shows only the appended name).

**STOP if**: the protocol 10 capability list is over its limit (256); or a released fixture changes in a way other
than the appended name.

### Phase 2a: TS host (side by side with 2b and 3)

Files:

- New `src/main/project-share-store.ts`: class `ProjectShareStore` modelled on `AgentAccessStore`
  (`load`, `get(serverId, projectId)`, `set(...)` with revision and `ProjectSharesStale`, `removeMember`,
  `removeProject`, `prune(existingProjectIds, memberIds)`, `subscribe`). Pure function
  `projectShareLevel(state, member, project)` of D2.
- `src/main/team-api-server.ts`: `agentLevel` and `#blockedAgentIds` (`:2842-2861`) use the effective level of D2.
  `#sendProjectEvent` (`:1036-1046`) sends to each member the events of the projects that the member sees, with a
  filtered list (port of `send_project_event`, `crates/host/src/api_routes/projects.rs:446-506`). A new
  `projectSharesChanged()` sends the three events of D4. Add the capability to the served list and
  `project-sharing-changed` to `eventCapability`.
- `src/main/team-api/route-agent-access.ts`: `mine` uses the effective level.
- `src/main/team-api/route-projects.ts`: replace `mine` / `own` / `ownChat` with a level check from the table of
  D3: `can(project, "view" | "chat" | "manage" | "owner")`. Add `sharing` to each summary in answers. Add the three
  routes. A sharee with no `memberProjectsRoot` can still use the routes of shared projects (today `:102` refuses
  every route). `update` by a `manage` sharee accepts only `name`, `color`, `instructions`, `replyRule`,
  `defaultRuntime`; any other field answers 403 `error.project.ownerOnly`.
- `src/main/team-api/route-explorer.ts` (`:61-67`, verified: the gate is `project.ownerId === member.id`): read routes for `view` and above, write routes
  (`write`, `create`, `rename`, `trash`) for `manage` and above.
- `src/main/team-api/dependencies.ts`, `src/main/host-service.ts` (`:184`, `:542`), `src/main/application-services.ts`
  (near `:3689`): create the store, load it before the server listens, pass it in, feed it the project list at
  start-up and on each project change, call `prune`.
- `src/main/server-audit-store.ts`: record the five kinds from the store's audit hook (pattern:
  `agentAccessAuditChanges`).
- The trust gate of D6.1 in the `sharing/set` route, with `lockEnforced` for each agent of the project.

Tests (E2E script, `AGENTS.md` "Tests"): new `scripts/project-sharing-e2e.ts`, modelled on
`scripts/agent-access-e2e.ts` and the project part of `scripts/team-api-routes-e2e.ts`. It starts a TS host with an
owner, an admin, member A (project owner), member B and member C. Checks, each with the HTTP status:

1. B cannot list, get or chat in A's project; B's agent list has none of its agents.
2. A shares with B as `view`: B lists the project with `sharing.myLevel = "view"`; B reads a chat and a file; B's
   send gets 403; B's explorer write gets 403; `sharing/get` by B gets 403.
3. A raises B to `chat`: send works; an approval answer works; agent settings PATCH gets 403; `update` gets 403.
4. A raises B to `manage`: settings PATCH works; `update` of the name works; `update` of `accessLevel` gets 403;
   `create-agent`, `remove-agent`, `delete`, `sharing/set` get 403.
5. Trust gate: with the lock `open` (set by the admin), `set` to `chat` without `trustFullAccess` gets 400; with it,
   200 and an audit entry `project-trust`.
6. Stale revision gets 409.
7. Events: B's event socket gets `project-sharing-changed`, `projects-changed` with the project, and
   `agents-changed`, after the share and after the unshare. C gets none of them.
8. An agent that the admin adds to the project shows for B; after remove it is gone for B.
9. B leaves: the project is gone for B; the audit log has `project-left`.
10. Everyone = `view`: C sees the project. Everyone = off: C does not.
11. A client without `project-sharing-v1` (B's second connection): the project list has no shared project; the
    agent list has the agents.
12. The share file is made unreadable: B sees nothing; the owner still sees everything.
13. Member B is removed from the server: the share entry is gone; the audit log has the removal.

Add the script to `scripts/ci-e2e-suites.ts` and a `test:project-sharing` entry to `package.json`.

**Done when**: the script's report has every check true; `bun run test:team-api-routes` still passes;
`bun run typecheck:node` passes; `scripts/agent-access-e2e.ts` and `scripts/agent-message-access-e2e.ts` still pass.

**STOP if**: `ProjectOperations.list()` is not synchronous in the host process (then the index of D2 needs another
source); or an agent can be in two projects and the levels would differ by caller.

### Phase 2b: Rust host (side by side with 2a and 3)

Files:

- New `crates/host-admin/src/project_shares.rs`: `ProjectShareStore`, the same file format and rules as 2a, and the
  pure `project_level`. Register it in `crates/host-admin/src/lib.rs`.
- New in the same crate or in `crates/host`: `ProjectIndex` (`agentId -> projectId`, `projectId -> owner, archived`)
  behind `Arc<RwLock<..>>`. It replaces the lazy `project_owners` cache of
  `crates/host/src/api_routes/projects.rs:419-441`, which is empty until the first project list.
- `crates/core/src/channels/host/team_routes.rs` (`AppAgents`, `:65-104`): `level` returns the effective level.
  `crates/core/src/channels/host/team_api_routes.rs` (`:172-178`, `:275`, `:465`): push and level snapshots use it
  through the same port.
- `crates/host/src/api_routes/projects.rs`: `Projects::mine/own/own_chat/my_project_ids` become level checks of D3;
  the three routes; `sharing` on summaries; the 403 for a missing member root no longer blocks shared projects
  (`:236-239`); the explorer gate (`:400-410`) by level; `send_project_event` filters by "visible" and the new
  `send_project_sharing_changed`; `CAPABILITIES` gets `project-sharing-v1`.
- `crates/host/src/api_events.rs`: make sure `project-sharing-changed` passes `encode_for` (`:151-179`) and the
  WebRTC host peer (`crates/team-webrtc/src/host_peer.rs:410-413` encodes project events by hand). This is the bug
  class of `fix/thread-view`: an event type that the encoder does not know is dropped without an error. Add a test
  that the event reaches a WebSocket client and a WebRTC client.
- `crates/core/src/channels/host/team_api_routes.rs` (`:29`, `:49`): build the store and the index at start-up, feed
  the index from the project service observer, call `prune`.
- The trust gate: the lock state of each agent comes from the agent service of the core. UNVERIFIED: the Rust name of
  `lockEnforced`; search `crates/agent-host/src` for `lock_level` / `lock_enforced`.
- Audit: `crates/host-admin/src/access.rs` `ServerAuditStore::record` (`:856`) for the five kinds.

Tests:

- Unit tests in `project_shares.rs` for `project_level`, the revision, prune, the closed state. Reuse the cases of 2a:
  record them from the TS store into `crates/host-admin/tests/fixtures/project-shares.json` with a small recorder
  beside `crates/host/tools/record-team-api.ts`, and replay them in `crates/host-admin/tests/parity.rs`.
- New `crates/host/tests/project_sharing.rs`: the 13 checks of phase 2a against the Rust routes (pattern:
  `crates/host/tests/host_more.rs`, `chat_more.rs`). There is no Rust test for `/v1/projects/*` today (scout), so this
  file also covers "member sees only own projects" for the old behaviour.
- `cargo test -p codebot-host-admin -p codebot-host -p codebot-core --locked`.

**Done when**: the tests pass; the recorded TS cases replay equal; a member of a Rust host who is a sharee gets the
three events over WebSocket and over WebRTC.

**STOP if**: `crates/core/src/channels/projects.rs` cannot reach the host-admin stores without a new dependency cycle
between crates. Report the two options (move the store to a lower crate, or pass a port) and wait.

### Phase 3: Desktop UI (side by side with 2a and 2b; works against the mock)

Read `src/renderer/AGENTS.md` and `packages/ui/AGENTS.md` first.

Files:

- New `packages/ui/src/features/projects/ProjectPeople.tsx` (+ story): the rows, level menus, member search, the
  "What they get" box, typed props only. Reuse the member row and level menu parts of
  `packages/ui/src/features/servers/ServerRoles.tsx` where they fit; do not copy them.
- New `src/renderer/src/features/projects/ProjectPeopleSection.tsx`: loads the member list
  (the call that `ServerMembersSection.tsx` uses) and the share list, saves, handles 409 and the trust confirmation.
- `ProjectSettingsDialog.tsx` (`:84-96`): tab "People", shown when the capability is present and
  `sharing.myLevel === "owner"`. Hide the tabs that the level cannot use.
- `projects-port.ts`, `projects-context.tsx`: `getSharing`, `setSharing`, `leave`, the `sharing-changed` listener.
  The temporary port (`projects-port-temporary.ts`) answers "not supported".
- `src/renderer/src/features/servers/server-capabilities.ts`: `canShareProjects`.
- Sidebar project menu and `ProjectsLeftBar.tsx`: "Share project…", "Leave project", the "Shared" mark and the
  owner's name. `ProjectDeleteDialog.tsx`: say how many people lose access.
- `ProjectChatPanel.tsx` and the conversation composer: off with the text of D8 when `sharing.myLevel === "view"`.
- The confirmation when an agent is dragged into a shared project (`project-folder-placement.ts`, the `addAgent`
  call in `projects-context.tsx:413`).
- `src/renderer/stories/`: one story of the People tab in each state (owner, trust warning, 409, sharee view).

Tests: Storybook stories for the look (no `play` functions). `bun run typecheck:renderer`. `check:ui` runs in the
pre-commit hook. No new renderer unit tests (`AGENTS.md`, "Tests").

**Done when**: in the preview (`mock-codebot`), an owner can add a person, change a level, see the trust warning,
remove a person; a sharee view shows the mark, the disabled composer for `view` and "Leave project"; types pass.

### Phase 4: IPC glue and end-to-end (after 2a, 2b, 3)

Files:

- `src/main/ipc/project-handlers.ts`, `project-inputs.ts`: real handlers. Local server: the share store, with the
  local owner as actor. Joined server: POST to the Team API (`:95-108` shows the remote branch). Forward
  `project-sharing-changed` to the renderer in `src/main/renderer-forwarders.ts` (`:695-720`) and decode it in
  `src/main/remote-server-event-stream.ts` (`:541-543`) and `src/main/team-webrtc-client-transport.ts`
  (`:1468-1482`).
- `packages/team-client/src/team-admin-requests.ts` and `remote-peer.ts` (`:1723`): the three requests and the event.
- `crates/core/src/channels/projects.rs`: the three requests in `GROUP.requests` and `GROUP.remote`, the event in
  `GROUP.events`, handlers for the local server. `crates/workflow-app/src/projects/remote.rs` (`route`, `:43-73`):
  the three routes with `Some("project-sharing-v1")`. `crates/servers/src/events.rs` (`:227`) and
  `crates/servers/src/webrtc.rs` (`:1396-1415`): pass `project-sharing-changed` to the app.
- Run `bun crates/tauri-shell/tools/ipc-coverage.ts --write` to refresh
  `docs/rust-migration/status/tauri-ipc.md`.

Tests:

- Extend `scripts/project-sharing-e2e.ts`: drive a desktop client that joined the host (pattern:
  `scripts/projects-e2e.ts`, `scripts/side-panel-joined-server-e2e.ts` of `fix/side-panel-options`), share from the
  owner's window, and wait for the project to show in the sharee's sidebar **without a server switch**. Wait for
  state, not for time.
- A manual check on two real computers is a user step: see "Needs the user".
- `cargo test -p codebot-core -p codebot-workflow-app -p codebot-servers --locked`, `bun run typecheck:node`.

**Done when**: on a Rust host and on a TS host, a share made on computer 1 shows on computer 2 in under 2 seconds
with no server switch, and an unshare removes it; the Share action is hidden against a host without the capability.

### Phase 5: When access ends (5a TS and 5b Rust side by side)

1. On a level drop below `chat`, a leave, a member removal, an agent that leaves the project, a project delete or
   archive: find the affected (member, agent) pairs; stop the running turn of the agent when this member started it;
   remove this member's queued messages for the agent. TS: `AgentService.stopTurns`
   (`src/backend/agent-service.ts:2618`) and the queue controls (`src/backend/agent/queue-controls.ts:76-84`). Rust:
   `crates/agent-host/src/people.rs:44`. UNVERIFIED: how to read "the member who started the running turn"; start at
   `requesterIds` in `src/backend/agent/turn-lifecycle.ts` and `crates/agent-host/src/mailbox/store.rs`.
2. Member removal removes the member's shares. TS: beside the `agentAccess.removeMember` call
   (`src/main/host-service.ts:1699-1723`). Rust: implement `MemberStores` for the real stores and replace
   `NoMemberStores` in `crates/host/src/app.rs:130` (`forget_member_roles`, `record_audit`, and a new
   `forget_project_shares`). This also closes two gaps of C4 for roles and audit.
3. The trust question when an admin sets the lock of a shared project to `open` (D6.1).
4. The sharee's client: an open chat of a lost project shows the "no longer have access" state, not an error toast.

Tests: add to the E2E script and to `crates/host/tests/project_sharing.rs`: a turn that B started is stopped by the
unshare (use the fake provider of `scripts/provider-fakes/`); a turn that A started on the same agent is not stopped;
B's queued message is gone, A's stays.

**Done when**: the checks pass on both hosts.

### Phase 6 (optional, needs Q3): Only the owner approves

A switch per project, `approvals: "members" | "owner"`, stored in the share file. With `owner`, the host marks each
approval of the project's agents `ownerOnly` (`attention-registry.ts:872`), where "owner" means the project owner,
the server owner or an admin. UNVERIFIED: `responder.owner` today means the server owner; the builder must read how
`ApprovalResponder` is built before a design is fixed. Not planned in detail.

### Phase 7: Documents (can start after phase 4)

- `docs/architecture/servers.md`: new section "Project sharing" after "Roles"; correct line 1711 (the default is
  `none`); add the capability to the table at `:1219`.
- `docs/codebot/server-mode.md` (`:173` says projects are owner-only), `docs/codebot/user-guide.md`.
- `docs/architecture/team-api.md` if the event list is named there. `PRIVACY.md`: no outbound data changes; state
  that in the PR.
- `changelog.d/project-sharing.md`: Added; and "The server must also be on the new version"; and the new `manage`
  of a project owner on agents that an admin added (D2).
- `plans/README.md`: add the row for plan 019.

## Rollback

- No database migration and no change to a released file format. To take the feature out: remove the capability
  from the served list of the host (one line per host). Clients then hide the UI. The effective level falls back to
  the agent access level when the share store is not loaded.
- A user who goes back to an older app version: the share file stays on disk and is ignored. Shares give no access.
  A later upgrade brings them back. Tell the user this in the changelog.
- Each phase is its own commits; `git revert` of a phase leaves the earlier phases working, because phase 1 only
  adds optional contract parts.

## Not in the first version

1. Sharing with a person who is not a member of the server. They need a normal invitation first.
2. Sharing or copying a project to another server (see Q2). Instance transfer and agent import exist and are the
   base for a later "Copy project to another server".
3. Project UI in the web client and on the phone. Both show the shared agents with the right level, not the project.
4. Private chats per member, memories per member (both need database changes).
5. Usage and cost per member, quotas per member.
6. Transfer of project ownership.
7. Fixes for the known limits of `agent-access-v1` (attachments by id, shared folder, channels, MCP list, agent
   tools that take another agent's id).
8. Serving `agent-access-v1` to members on the Rust host (C4, row 1). The client reads its project level from
   `sharing.myLevel`, so the feature does not need it.

## Alternatives considered

| Choice | Options | Decision and reason |
|---|---|---|
| Where the share list lives | (a) new preference file; (b) a field in `codebot-agent-access-v1.json`; (c) a column or table in `cb_projects` | **(a)**. (c) needs migration 4 in two hosts, is irreversible, and an older build then refuses the project tables (`NewerProjectSchemaError`). (b) loses the shares when an older build rewrites the file (`copyState` keeps known fields only, `agent-access-store.ts:102-109`). |
| How a share becomes agent access | (a) derive it at each check; (b) write a hidden custom role per project and keep it in step | **(a)**. (b) needs no change to the level function, but a copy can go stale when agents move, and old Roles screens would show and edit it. |
| Levels | (a) reuse view, chat, manage; (b) one level "member"; (c) new project roles | **(a)**. Every route already enforces these three. |
| Who can share | (a) admins only; (b) admins and the project owner | **(b)**. The request is "share my project". The trust gate limits the risk. |
| Share to Everyone | (a) only named people; (b) also "Everyone on this server" | **(b)**. One more field; it replaces the common use of the Roles page. |
| Wire | (a) new capability and routes; (b) new fields on `projects/update` | **(a)**. A share has its own revision, gate and audit; an old host must not accept it silently. |
| Old clients and shared projects | (a) list them; (b) leave them out of the list | **(b)**. An old client shows owner-only actions that would fail. |
| Approvals | (a) any `chat` member (today's rule); (b) owner only; (c) switch per project | **(a)** now, **(c)** as phase 6. (b) alone makes a sharee wait for the owner at each question. |
| Archived project | (a) shares stay active; (b) no access while archived | **(b)**. An archived project is out of use; fail closed. |

## Risks

| Risk | Size | Answer |
|---|---|---|
| A share gives a person the host's files and accounts through a full-access agent. | HIGH | Trust gate on the host, plain warning, audit, the lock stays with the owner. Q3. |
| The two hosts enforce different rules. | HIGH | One fixture of cases recorded from TS and replayed in Rust (phase 2b); the same 13 E2E checks on both. |
| A silent event drop: the sharee sees nothing until a server switch (the bug that the user saw). | HIGH | Phase 0 merges the fixes; phase 2b tests the new event on WebSocket and WebRTC; phase 4 tests "no server switch". |
| The index `agent -> project` is empty or old, and a grant is wrong. | MEDIUM | Built before the server listens; rebuilt on every project change; empty means no grant, never more access. |
| The capability registry and fixtures conflict with `fix/joined-server-subagents`. | MEDIUM | Merge order of phase 0. |
| A sharee's old client shows agents under "Unassigned". | LOW | By design (D4). The changelog says the sharee needs the new version. |
| The project owner's new `manage` on admin-added agents surprises an admin. | LOW | Stated in the changelog; the admin can move the agent out. |
| Scout findings that this plan uses but that I did not read myself are wrong. | MEDIUM | They are marked "(scout)" or UNVERIFIED. Each builder reads the file before it changes it. |

## Verified and unverified

Verified by reading the file at `caf04a496`: C1; C3 (both level functions, the default `none`, the level call sites);
C4 rows 1 to 3; C5 (both route files in full, the migrations, the wire file, `isProjectSummary`); `encode_for`; the
web client line; the lock function; the `ownerOnly` check; the sibling branches' changed files; the capability
registry's last entry; the settings dialog tabs; the crate names.

Not verified (builder must check before use):

1. Every item marked "(scout)" in C2, C6, C7 and C8.
2. That the Rust project service keeps the one-project rule of `addAgent` (the TS rule is verified).
3. The recorder commands for the Rust capability and wire fixtures.
4. Whether `crates/core/src/channels/projects.rs` can reach the host-admin stores (phase 2b STOP).
5. The Rust name of `lockEnforced`, and how a running turn names its starting member (phase 5).
6. That the agent tool rule (`CodeBotToolRouter.#reachableAgents` and its Rust port in
   `crates/agent-host/src/tools/`) takes its levels from the same level function that phase 2 changes.
7. What the phone app shows for projects, and whether it breaks on the optional `sharing` field (it should not:
   `isProjectSummary` ignores unknown fields).
8. The git checkout: the documents name `~/Developer/open-bot-code-rust`, which does not exist on this Mac mini. The
   worktrees on the SSD are the working checkouts.

## Needs the user

- Q1 (**before phase 1**): can a sharee read all chats of the project's agents, also the owner's old ones?
  Recommended: yes in the first version, with a clear warning. The other way needs database changes.
- Q2 (can wait): same server only, or also a copy to another server? Recommended: same server first.
- Q3 (can wait until before the first release; phase 6 depends on it): who answers a risky-action question when a sharee works with the
  agent? Recommended: people with "Can chat" (today's rule), plus the trust warning; the owner-only switch later.
- Q4 (can wait): desktop only first, or also web and phone? Recommended: desktop first.
- A manual test on two real computers after phase 4 and after phase 5.
- The word to push `test/project-sharing` for CI and E2E, and later to merge to `main` (a release).

## STOP conditions (all phases)

- A change would alter the meaning of a released protocol, or a released fixture changes beyond an appended name.
- A change needs a database migration.
- A builder finds a way for a member to get a higher level than D3 gives. Stop and report it as a security finding.
- A file that this plan names has changed so that the step no longer fits (drift check).
- A step needs a push, a release, a build outside the SSD folder, or a real account.

## Maintenance notes

- Every new project route and every new agent route must take its gate from the level function, never from
  `ownerId` alone.
- A new wire event of the host must be added to the encoders of `crates/host/src/api_events.rs` and the WebRTC host
  peer, with a test that a joined client receives it. An unknown event is dropped without an error.
- When a later change needs data per member in the database (private chats, cost per member), it needs a migration
  in both hosts with the fixtures that `src/backend/AGENTS.md` lists. Plan it separately.
