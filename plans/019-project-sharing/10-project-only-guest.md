# 10. Guests and group chats (project-only guest, group chat on channels)

Branch `feature/project-sharing-guest`, from `feature/project-sharing` at `3a2cea2c7`, 2026-12-17. This is a plan. No code.
Marks: **(V)** I opened the file. **(U)** not opened, or not proven. Names of functions decide; line numbers move.

Open work orders of plan 019 at this commit: **WO-4** (in work in `ps-wo-4`, not committed) and **WO-6** (docs). WO-0 to WO-3b, WO-5A/5B are merged.

## 0. The answer in 10 lines

1. A guest is a person who joined the server by an invite and has a **guest mark** on the host. A guest sees only what is **granted** to them: one project, or one group chat. Everything else is closed. The default is closed, not open.
2. The mark lives on the host (`codebot-guests-v1.json`) and, for a complete result, on the account service (a `guest` flag on the membership and on the invite). The wire role stays `member`, so no old app breaks on a new role.
3. The host gets **one new gate in front of every route, event, upgrade and push**: a guest passes only the rows of one allow-list file. Plan 019 hides *scoped agents*; this gate hides *everything* that has no row. Plan 019 then decides the chat scope inside the granted project.
4. People talk to each other in **channels** (the "New channel" entry). A channel gets people, a "people talk" mode and a join point. A message between people starts **no** agent and costs **no** AI usage, unless it names an agent.
5. One entry in the "+" menu: rename "New channel" to **"New group chat"**. One dialog: people, agents, both optional.
6. A project has one project chat (a channel that the host makes when the first share is made). Project guests and group-chat guests use **one** guest mechanism: a guest has a list of grants (`project:<id>` or `chat:<id>`).
7. The account service **needs a small change** for a clean result (section 5). Without it a guest can still read the member list and (to be proven) the server credit wallet through the account service. This is a live deploy: **the user decides**.
8. The group chat between people who are already on the server needs **no guest, no account change**. It can ship first (Track A).
9. If the owner's computer is off, the guest cannot read or write, and gets no push (section 8). No message waits on a server.
10. Size: **16 work orders** (section 11): group chat 6, guest 6, account/phone/tests/docs 4. Two can start today (WO-A0, WO-B0).

## 1. How a person joins a server now, and the smallest change (question 1)

Checked in code (V unless marked):

1. The server owner or an admin makes an invite: `RemoteControlPlane.createInvite` (`apps/auth-api/src/server/remote-control-plane.ts`). Roles of an invite: `admin` or `member` only (`:970`). The invite can have an email, or be a permanent link (5 at most, 50 open at most). Only an account that is `owner` or `admin` can make or keep one (`INVITE_STILL_GRANTED_SQL`).
2. The person opens the link and signs in with their account. `acceptInvite` checks the email of an email-bound invite, then the **seat** (`#memberSeat`), then writes `remote_memberships(role = invite.role, status = 'active')`. The role column has `CHECK (role IN ('owner','admin','member'))` (`migrations/0012`).
3. The app of the person asks `startSession`, then `issueSessionTicket`. The ticket is signed with `membershipId` and `role`.
4. The host checks the ticket (`verifyClientTicket` in `src/main/team-webrtc-host-peer.ts`), then `TeamStore.openRemoteSession` makes a local session. `syncRemoteDirectory` (`src/main/team-store.ts`) copies the account member list (id = `membershipId`, role, email, name) into the host's `members`. The Rust host does the same in `crates/host`, `crates/team-webrtc` (U: not opened line by line).
5. Every route of the Team API then treats the person as a plain member. Plain member = today's open default (`01-design.md` §1 and rule row 7).

**Smallest change.** Keep the invite, the account sign-in, the ticket and the peer connection **as they are**. Add only:

| Part | Change |
|---|---|
| Account service | invite has `guest` (0/1); membership copies it; the directory sends it. (Section 5.) |
| Host | `GuestStore` with the guest marks and the grants; `GuestGate` in front of every request. |
| Wire | Role stays `member`. A new optional field `guest: true` in the member summary. New capability `guest-v1`. |

I did **not** choose a new role `guest`. The role list `owner | admin | member` is repeated in at least 12 places (V: `packages/contracts/src/team-protocol/v1.ts:49,2315`, `provider-aware-codec.ts:82,2480`, `signal-protocol/ticket.ts:7`, `decode.ts:279`, `src/main/remote-team-decoding.ts:18`, `remote-server-stored-shape.ts:187`, `team-webrtc-bridge.ts:89`, `central-auth-records.ts:33,72`, `crates/team-webrtc/src/messages.rs`, the table `CHECK` above). An old app or host throws on an unknown role. A flag does not.

**Host rule (the one that makes it safe).** `isGuest(member)` is true when the guest file marks the member id, **or** the member's email matches a pending guest invite, **or** the directory says `guest`. It stays true with zero grants. Only an explicit "Make full member" by the owner or an admin removes it. So an end of the share leaves a closed person, never an open one.

## 2. What exists for people talking to each other (question 1 of the second message)

| Need | What the code has now | Reuse? |
|---|---|---|
| Group chat | Channel (`ChannelStore`, `ChannelService`, `packages/contracts/src/ipc-chat-channels.ts`). Members of a channel are **agents only** (`ChannelMember { agentId }`). Each person sees every channel. (V: `docs/architecture/channels-and-messaging.md` "Shared channel chats"; `route-channels.ts` `requireVisibleChannel` checks agents only.) | Yes, this is the base. |
| Person message in a channel | Exists: `ChannelMessage.author.kind = "member"`, name, picture by member id, attachments (images, files), replies, per-person read position, `unreadCount`, `lastMessage`. | Yes. |
| **Person-to-person without an agent** | **Missing.** Every person message is routed: a routing turn on the lead's provider, or a lead-only answer for a greeting (V: `channel-service.ts` routing prompt, "goes to the lead only"). It uses the owner's AI usage. | Add "people talk" mode. |
| Who is in the chat | **Missing.** No people list. A channel is open to all members. | Add `people`. |
| Private chat | **Missing.** | Add. |
| Mention a person | **Missing.** Only `@agent` and `@everyone` (agents). | Add. |
| Typing | Exists for **direct messages** only (`DirectTypingRealtimeEvent`, `TYPING_TIMEOUT_MS` in `team-api-server.ts`). Not in channels. | Add for channels, same pattern. |
| Push for a person message | **Missing.** The phone gets "no channel reply notification" (V: `channels-and-messaging.md` iPhone notifications). Push is agent events only. | Add. |
| 1:1 messages | Exist (`/v1/direct/*`, both hosts: `route-direct.ts`, `crates/host/src/chat.rs`). Text only, 20 000 characters, typing, read state. **No phone screen** (V: no direct file in `apps/mobile` of CodeBot-Phone). | Keep as it is. A 1:1 with a guest is a group chat of two. |

**Recommendation: one entry or two?** One. Rename "New channel" to **"New group chat"** (the code keeps the word channel). The dialog has two optional lists, People and Agents. Only agents = today's channel (agent routing). Any person = "people talk" mode. Two entries (a "New group chat" and a "New channel") would do almost the same thing and split the sidebar. The screenshot menu has: New project, New agent, New channel, New folder (V: image).

## 3. Design

### 3.1 The guest

```
GuestRecord (per server id, per member id)
  memberId        TeamMember.id (= membershipId)
  email           normalized, as the invite had it
  grants[]        { kind: "project", projectId } | { kind: "chat", channelId }
  since           iso time
  invitedBy       member id
PendingGuestInvite   email -> grants, expires with the invite (14 days)
```

File: `codebot-guests-v1.json` beside `codebot-agent-access-v1.json` (like `codebot-project-shares-v1.json`, `02-contracts.md` §5). No database change. Same writer rules. A file that does not decode: **every** guest is closed to everything (fail closed), owner and admins work as before.

Grants:
- `project`: the guest gets, for that project, the entry that plan 019 stores in `codebot-project-shares-v1.json` (level, picked chats). The guest is a normal "sharee" of plan 019 **plus** the closed rest. So 019 is the rule inside the project; this plan is the rule around it.
- `chat`: the guest is a person of that channel. Nothing else.

A guest with a `project` grant also gets the project chat (a channel with `projectId`). The project share page has "Invite by email". The same invite works for a person who is already a member (then no guest, only a plan 019 share).

### 3.2 The guest gate (deny by default)

One function in each host, `guestScope(member)`, answers `none` (not a guest) or the allow-list. It runs **before** the plan 019 gate, at these points (each host):

| Point | TS host | Rust host |
|---|---|---|
| HTTP route | the block after `#requestContext` in `src/main/team-api-server.ts` | `route()` in `crates/host/src/api_routes/mod.rs`, before `require_visible_target` |
| WebSocket upgrade | `server.on("upgrade")` in `team-api-server.ts` (note: `remoteScreen` and `browserView` upgrades run **before** the token check, so the guest gate must be in those handlers too) | `crates/host/src/remote_screen*`, `browser_view.rs` |
| Event stream | the `#connectEvents` filter; a guest passes only events of the allow-list for granted ids | `member_view` in `api_events.rs` |
| Push, Live Activity | `PushNotificationService`, `LiveActivityPushService` take the guest scope | `api_routes/push.rs`, live_activity |
| Agent tools of a guest's turn | audience rule of plan 019 §4.5, extended: a guest is a limited person on every agent | `crates/agent-host/src/tools` |
| Data-channel streams (file transfer, desktop, browser egress) | `team-webrtc-host-peer.ts` already sends through the local API with the member token, so the route gate covers files; desktop streams are only `remote-screen` and `browser-view` paths (V: `#openDesktopSocket`) | `crates/team-webrtc` |

The allow-list is **one JSON file**, `packages/contracts/src/team-protocol/guest-scope.json`, copied byte-equal to `crates/team/data/guest-scope.json` (the pattern of `project-sharing-scope.json`). Each row: method, path pattern, grant rule (`ownProfile`, `project`, `chat`, `capabilities`, `push-registration`). A route with no row answers **404** with the text of a missing route, so a guest cannot map the server by comparing 403 and 404.

Rows that a guest has (all with a grant rule):

| Row | Rule |
|---|---|
| bootstrap, capabilities, protocol, `GET /v1/team/me` | own profile only |
| `GET /v1/projects`, project of a grant | only granted projects; plan 019 filters further |
| agents list and chat routes of the granted project | plan 019 scope gate |
| channels list, page, read, send, typing, mention list of a granted chat | `chat` grant |
| `POST /v1/push-notifications/registration` | own registration |
| `POST /v1/team/people` (new, empty body): the people of the granted chats and projects | only those people |
| attachments of a granted chat | by owner chat (`resolve` rule of plan 019) |

### 3.3 Group chat on channels

Stored in `channel_json` (no migration; unknown fields are kept by old builds? U — to prove in WO-A1T/R, see test T-CHAT-OLDFIELD):

```
Channel += {
  people?:   { memberId, since: sequence | "start" }[]   // absent = today: every member, agents only
  talk?:     "agents" | "people"                        // default "agents"; "people" when people exist
  projectId?: string                                   // the project chat
}
```

Rules:

1. **People mode does not call an agent.** A message of a person starts an agent only when it opens with `@Agent` or `@everyone-agents` (the existing leading-address rule, `leadingAddress`) or the person uses the "Ask agents" button. No routing turn, no lead answer, no AI usage for any other message. The check is in `ChannelService` before routing. Test: zero provider spawns and zero usage rows for 100 person messages.
2. **Who reads.** Only the people in `people`. The server owner and admins do **not** read a chat that is not theirs (same as 1:1 messages today). The computer's own user can still open the database; the page says so.
3. **Older messages for a new person.** Default: **from the moment they are added** (`since` = the next sequence). The owner can tick "Show earlier messages" for one person when adding. A page request below `since` is cut in the host (the page, the search, the cursor, the unread count, the attachments). Safe default recommended; the user can change it (low risk, no cost).
4. **Agents in the chat** answer from their own memory and the chat. In a chat with a guest, the audience rule of plan 019 §4.5 applies: an agent in the chat uses only what every person in the chat may read. Memories are the known limit (`01-design.md` §6.2) and the dialog says it.
5. **End of access.** When a person is removed, or a guest grant ends: at once the chat leaves their lists, their open stream stops, their typing stops, their unread and push stop, their running turns in that chat stop (reuse WO-5A/5B hooks).
6. **Project chat.** The host makes one channel with `projectId` when the first share of a project is made. People = owner + every sharee (member or guest). A sharee with a **picked** share (not all chats) gets the project chat only if the owner ticks it; the chat is not a project chat of the agents, it is a room of people. Agents in it: the project's agents, as the owner picks.
7. **Mentions of people** (`@Name`, by member id in the message, so a renamed person still matches). A mention raises that person's notification level to "all".
8. **Typing**: `channel-typing` event, 5 s timeout, only to the people of the chat (same code path as `DirectTypingRealtimeEvent`).
9. **Push**: a new event kind `chat-message` in `PushNotificationService` / `push.rs`. It goes to each person of the chat who is away, not the sender, respects mute and the level (`all`, `mentions`, `none`; default `all` for a group chat of people). The sealed text is "name: preview" (the existing seal; the Worker route is unchanged and sees only sealed bytes).

New capability `group-chat-v1` (registry append, never in the middle, as `02-contracts.md` §1). A client without it: a channel with `people` is **hidden** from its list when the person is a guest; for a member it shows with the people faces and the host still enforces rules 1, 2, 3 (an old client cannot bypass them).

### 3.4 What the guest sees

| Client | Result |
|---|---|
| Desktop | The server shows as a joined server. The sidebar has the granted project (agents, picked chats, project chat) and granted group chats. No Settings of that server, no Members, no Usage, no Providers, no Vault, no Files tab of the server, no live pages, no browser, no search outside. The "+" menu shows only "New group chat" if the guest has a chat grant that allows it (default: no create). |
| Web client | The same list, from the same host answers. Web has no project grouping or share page (plan 019 decision 4). |
| Phone | The phone shows the shared agents and chats where it shows agents and channels. Needs the phone work order P1 for people chats, the people list, typing, push. Without it the phone shows the chat as a normal channel and gets no person push. |
| Old app on the guest side | Sends no `guest-v1`: the host still applies the gate (the gate does not depend on the client). The old app may show empty lists or an error for routes it asks and the host answers 404. It never shows data. |
| Old host on the owner side | **Fail open.** An old host does not know the guest mark and treats the invited person as a normal member. The new app makes a guest invite only when the host it talks to has `guest-v1`; a later downgrade of the host app is a manual act. Listed in section 12 as a decision. |

## 4. Closed places for a guest (question 2)

The default is closed. The table lists the groups; the exact list is the file `guest-decisions.json` (every route string of search R1 of `03-connection-map.md`, every event type, every send function: one decision each), and tests T-GUEST-ROUTES and T-GUEST-EVENTS fail when the code has one that the file does not name.

| Place | Today a member gets | Guest |
|---|---|---|
| Routes: other agents, their chats, settings, memories, routines, skills, files, folders | open by role default (`manage` for an agent not listed, `agent-access-store.ts:46` V) | closed (404) |
| Routes: projects (list, create, add-agent) | own projects | granted project only (plan 019 filters) |
| Routes: channels list, page, send, settings | every channel (`requireVisibleChannel` by agents only) | chats of grants only |
| Routes: direct messages `/v1/direct/*` | any member to any member (`#requireDirectRecipient`: only "not disabled") | closed in v1. (Reason: it would let a guest message everyone and map the member list.) |
| Routes: team members, roles, audit, usage, billing, provider accounts, vault, admin tools | by role; the member list is readable by every member | closed; `people` of own chats only |
| Routes: workspace-files, shared-files, storage, attachments, conversation files | by agent level | closed except attachments of granted chats |
| Routes: live pages, browser, browser view, remote screen, computer use, live voice | by agent level | closed |
| Routes: workflows, routines, MCP, connectors, hosted sites, library folders, sign-in relay | by role | closed |
| Events WebSocket | all events of visible agents, sidebar, prefs, presence | only events of granted ids; `presence` of chat people; no `member-*`, no `agents-changed` of others |
| Event send paths outside the broadcast (`#sendToMembers`, `#sendLiveVoice`, …) | per member | decided per function in the file |
| Push, Live Activity (summary mode counts all working agents) | agent events of visible agents | granted chats only; summary mode off |
| Agent tools in a guest's turn: `list_agents`, `send_message`, `send_to_channel`, `list_projects`, `history_*` | limited by requesters | `list_projects` lists only granted; others by the audience rule |
| Search (global, thread messages, memories) | all visible | granted only (plan 019 `list` filters) |
| Account service: member list `listMembers` (V `:1106`, any active member), host logo (`:1149`), set-host-hidden (`:2422`) | any member | needs the Worker change (section 5) |
| Account service: server credit wallet (`credit-service.ts:235`, `credit-spending.ts:174`) | any active member sees and, to be proven, spends | needs the Worker change; **U: how far a plain member can spend** |
| Upgrade handlers `remote-screen`, `browser-view` run before the token check | own session checks (U) | gate must be added and tested |

## 5. Seats, cost, and the account server (questions 3 and 5)

**Seats.** In the present code a guest is an active membership. `MEMBER_SEAT_AVAILABLE_SQL` counts every active membership of the host and `LICENSE_SEAT_AVAILABLE_SQL` counts every distinct user of the owner's servers (V). So a guest **uses a seat and a license user**. In **this copy** of the code the limit is `ACCOUNT_MEMBER_LIMIT = 1_000` and `#ownerLicense` returns `null` (V: `:79`, `:3435-3447`), so no seat limit can bite. `docs/architecture/servers.md` "Commercial license" describes a real hard limit. **I cannot tell which one the live Worker runs** (U).

**Does the account server need a change?** For a full guest: yes, small. For the group chat between existing members: no.

| Change (`apps/auth-api`, source of truth in the Mac repo; `CodeBot-Servers` has a copy: `AGENTS.md` there says do not edit it) | Why |
|---|---|
| Migration `0078_membership_guest.sql`: `ALTER TABLE remote_invites ADD COLUMN guest INTEGER NOT NULL DEFAULT 0`; same on `remote_memberships`. No table rebuild, the `role` CHECK stays. | Authoritative mark, no race, no email trick |
| `createInvite` takes `guest: true`; `acceptInvite` copies it (also on a re-join) | |
| `listMembers` for a guest returns only the owner and the guest | Closes the member list leak |
| Seat SQL (`MEMBER_SEAT…`, `LICENSE_SEAT…`) skips `guest = 1` | Guests are free |
| Credit wallet queries skip `guest = 1` | A guest cannot see or use the server wallet |
| Directory sent to the host carries `guest` | Host reads the mark |

Deploy order: Worker first, then the app. The app asks `GET` capabilities of the Worker (U: where the app learns that the Worker supports `guest`; WO-S1 finds it) and shows "Invite as guest" only when the Worker does. An old Worker ignores the unknown field: the invite then makes a normal member, so **the app must refuse the guest invite when the Worker does not confirm the flag**.

Without the change (phase 1) the host-only email mark works for the routes of the host, but a guest could read the member list (names, emails) and maybe the credit wallet from the account service. **Recommendation: ship the group chat first (no change), and ship guests only together with the Worker change.** This is a live deploy and a money question, so it is the user's call.

## 6. Other ways (question 6)

| Way | Reason for or against |
|---|---|
| Guest mark + gate (chosen) | One mechanism for project and chat; no new role; works on both hosts; the project stays on the owner's computer. |
| A separate server per project, made behind the scenes | Against: each server has its own agents, keys, signal registration, a folder lock and seat/plan; the agents of the project would have to move or be copied; two hosts per computer double the load and the cut-connection risk in `AGENTS.md`. |
| A copy of the project on the guest's computer | Against for this wish: no live chat, the guest's agents use the guest's AI usage and keys, files diverge. For: works with the owner's computer off. Keep it as a later "export", not this plan. |
| Guest as a normal member with the Everyone role set to `none` | Against: roles cover agents only. Channels, member list, settings, files, usage, providers stay open (section 4). |
| New wire role `guest` | Against: 12+ closed role lists; old apps throw. |
| Guest by link with no account | Against: no identity for audit, push and end of access. |
| Always-on hosted server for the project | For: solves "owner's computer off". It costs money; it is a product choice of the user, not this plan. |

## 7. Every user can be an owner (item 4)

Each computer is its own server and its owner is that computer's signed-in user (V: AGENTS/README, `servers.md` "Servers on this computer"). The guest feature lives in the host that every app has, so **any user can invite guests to their own server** with no central switch. Their brother runs the app, shares his project, invites this user's email; this user joins as a guest on his server, shown as a joined server. Both can be guest on the other's server. Limits:

- Only the server **owner or an admin** can make an invite (`INVITE_STILL_GRANTED_SQL`). A plain member who owns a project cannot invite a new person. Recommendation: keep it (no account change); that member asks an admin.
- The invite needs the owner to be signed in to the account service and the host to be online.
- A guest cannot invite anyone and cannot share a project of the host.

## 8. The owner's computer is off (item 3)

The project, the chat and the agents live on the host. When the computer is off or asleep: the guest's app shows "This computer is offline" (new text), keeps the unsent text in the composer, and cannot read old messages (the guest app keeps no copy of a chat after the stream ends; U: confirm what the desktop cache keeps and clear it at the end of access). Push cannot be sent, because the host sends it (V: the Worker only relays the sealed bytes the host sends). No message is held on any server. This is a privacy gain and a limit. A hosted always-on server (section 6) is the way to remove the limit; a relay that holds messages needs a live Worker change and stores private chats outside the computer: **the user decides**, not in this plan.

## 9. Contracts (written by WO-A0 for the group chat; WO-B0 writes the guest part)

Capability `group-chat-v1` (registry end, `since` 10, not bootstrap). TS: `packages/contracts/src/team-protocol/group-chat-v1.ts`. Rust: `crates/team/src/side.rs` (`with_channel_group_chat`, `with_channel_draft_group_chat`, option `group_chat`), `events.rs`, `audit.rs`. Test: `crates/team/tests/group_chat.rs` and the steps of `scripts/team-protocol-decoder-e2e.ts`.

| Part | Form |
|---|---|
| Channel (stored and on the wire) | `people?: { memberId, since: "start" \| sequence }[]` (at most 200, no duplicate), `talk?: "agents" \| "people"`, `projectId?`. All three optional. A stored person must have `since`. |
| Channel draft (save command) | `people?: { memberId, since?: "start" \| sequence }[]`, `talk?`. The host keeps the `since` of a person that is already in the chat, gives the next sequence to a new person, and takes a client `since` only when it is `"start"` ("Show earlier messages"). A save with `people` is the whole list. People are set in the same save as the chat, so a private chat is never open for a moment. |
| Send command | `mentionMemberIds?: string[]` (at most 50, no duplicate), `askAgents?: boolean` (the "Ask agents" button). |
| Wire carry | The channel codec drops fields it does not know. The new fields pass only when the side-route option `groupChat` is true (`TeamSideRouteOptions`, `SideOptions.group_chat`), the same pattern as `channelPicture`. An old peer never gets them. |
| `POST /v1/channels/people/set` | In `{ channelId, revision, people[], talk? }` (the whole list, a stale revision answers 409). Out `{ channelId, revision }` (the client reads the channel again). |
| `POST /v1/channels/typing` | In `{ channelId, typing: boolean }`. Out `{}`. |
| `POST /v1/team/people` | In `{}`. Out `{ people: { memberId, name, avatarUrl? }[] }`, at most 1000. No email. The plan said GET: optional route codecs are keyed by path and the data channel allows a body-less GET only for a fixed list, so it is a POST. |
| Events | `channel-typing { channelId, memberId, typing }`, `channel-people-changed { channelId }`. Optional events: an old client ignores them. |
| Push | Kind `chat-message` in `PushNotificationKind` (`packages/team-client/src/push-notification-seal.ts`), constant `GROUP_CHAT_PUSH_KIND`. |
| Audit | `chat-person-added`, `chat-person-removed`, each `{ kind, channel: {id,name}, member: {id,name} }`. The guest kinds come with WO-B0. |
| Errors | `error.chat.*` in `packages/i18n/src/messages/en/error/chat.ts`. Texts `channel.group.*` in `en/channel.ts`. |

Not in WO-A0 (later orders): every host route, the `groupChat` option wired in each peer (hosts: `team-api-server.ts`, `team-webrtc-host-peer.ts`, `request-helpers.ts`; clients: `remote-peer.ts`, `team-webrtc-client-transport.ts`, `remote-server-manager.ts`, `remote-server-http.ts`), IPC endpoints for the renderer, the push sender, the phone.

Guest part (WO-B0): capability `guest-v1`; routes `POST /v1/guests/invite`, `/v1/guests/list`, `/v1/guests/grant`, `/v1/guests/revoke`, `/v1/guests/promote`; stored file `codebot-guests-v1.json`; audit kinds `guest-invited`, `guest-joined`, `guest-grant`, `guest-revoked`, `guest-promoted`; errors `error.guest.*`; files `guest-scope.json`, `guest-decisions.json`. Old versions: an old host ignores the files (downgrade risk, section 12); an old client never sees `guest` or `people` fields it cannot decode (they are optional).

## 10. Tests that prove a guest can read nothing outside the grant

All run on **both** hosts, through the real Team API, with a canary word.

| Test | What it proves |
|---|---|
| T-GUEST-ROUTES | For **every** route string in `guest-decisions.json`, a guest with zero grants gets 404 (or the allow-list answer); the canary never shows. Fails when the code has a route the file does not name. |
| T-GUEST-GRANTED | With a project grant, every route of the allow-list answers, and each of the 11 rows of plan 019 still holds inside the project. |
| T-GUEST-EVENTS | The guest's WebSocket gets no event of a non-granted agent, channel, member, usage or prefs. Typing, presence and unread of other chats do not leak. |
| T-GUEST-UPGRADE | `remote-screen`, `browser-view`, events upgrade, and the data-channel streams refuse a guest with no grant. |
| T-GUEST-PUSH | No push, no Live Activity text for a non-granted chat or agent. |
| T-GUEST-TOOLS | An agent in the guest's turn lists and reaches only granted agents and chats; `history_*` follows the audience rule. |
| T-GUEST-END | End of the last grant: streams close, turns stop, the chat disappears, the account membership is revoked (best effort), and if the revoke fails the person is still closed. |
| T-GUEST-RACE | A person who is in the directory before the host sees the invite is closed (the mark is read at every request, not only at join). |
| T-GUEST-PROMOTE | Only "Make full member" removes the mark. |
| T-GUEST-FILE | A damaged guest file closes every guest. |
| T-GUEST-OLD | Old app on the guest side, old host on the owner side (the app refuses the invite), new Worker with old app. |
| T-GUEST-ACCOUNT | Worker: `listMembers` for a guest returns two rows; seat counts skip guests; credit queries skip guests; an invite with `guest` and a re-join keep the flag. |
| T-CHAT-NOAGENT | 100 person messages in a people chat: zero provider spawns, zero usage rows, zero routing turns. `@Agent` starts exactly one. |
| T-CHAT-SINCE | A person added with `since` N cannot read below N by page, cursor, search, unread count or attachment. |
| T-CHAT-PRIVATE | A member who is not in the chat, and an admin, get 404 on page, list, events, push. |
| T-CHAT-CANARY | A word in chat A never reaches a person of chat B, and not a guest of project P. |
| T-CHAT-END | A removed person: list, stream, typing, push and turns stop at once. |
| T-CHAT-OLDFIELD | An old host reads and saves a channel with `people`/`talk` without dropping them (or the channel is read-only for an old build). |
| T-CHAT-PUSH | One push per away person per message, none to the sender, mute and level respected. |
| T-CHAT-OFFLINE | Host off: the client shows the offline state and sends nothing. |

## 11. Work orders (each stands alone)

A builder reads `00-index.md`, `01-design.md`, `02-contracts.md` of plan 019 and this file, then the order. Rules of `07-work-orders.md` §2 hold: own worktree, own Rust target folder, build queue, no push. "Owns" files below are the only ones a builder edits; if another file is needed, stop and report. Names of files are from the repository at `3a2cea2c7`; a builder confirms them first.

Order of work, and what must wait for plan 019:

```
Stage 0  (start now, side by side)   WO-A0 contracts for group chat | WO-B0 guest scope and decision files
Stage 1  (after A0 and B0 merge)     WO-A1T | WO-A1R | WO-B1T | WO-B1R | WO-A3 | WO-S1 (account)
Stage 2  (after stage 1)             WO-A2T | WO-A2R | WO-B2T | WO-B2R
Stage 3  (after WO-4 of 019 merges)  WO-B3 | WO-P1 | WO-C1
Stage 4                              WO-D (after WO-6 of 019)
```

| Waits for open plan 019 work | Which |
|---|---|
| Nothing | WO-A0, WO-B0, WO-A1T/R, WO-A3 (channel UI files only), WO-S1 |
| WO-4 merged (it owns `remote-server-manager.ts`, `project-handlers.ts`, `ProjectSettingsDialog.tsx`, the joined-server calls) | WO-B2T/R (desktop IPC, invite), WO-B3 (project share page invite), WO-C1 |
| WO-6 merged (it owns `docs/**`, `plans/019-project-sharing/**`) | WO-D |

Shared-file rule for stage 1: **WO-B1T owns `src/main/team-api-server.ts`; WO-B1R owns `crates/host/src/api_routes/mod.rs`, `api_events.rs`, `ports.rs`.** WO-A1T and WO-A1R do **not** edit them; they put channel logic in new files and WO-A2 adds the one hook line after B1 merged.

### WO-A0. Contracts for group chat (alone in stage 0; **start now**)
Owns: `packages/contracts/src/ipc-chat-channels.ts`, new `packages/contracts/src/team-protocol/group-chat-v1.ts`, `current.ts`, `optional-routes.ts`, `optional-events.ts`, `side-routes.ts`, `server-audit-v1.ts` (append only), `packages/contracts/package.json` (one export), `crates/team/data/*` (recorded), `crates/team/src/{side,events,audit}.rs`, `crates/team/tests/group_chat.rs`, `crates/team/tests/ts/wire-leaves.ts` (one leaf), `packages/contracts/src/ipc-server-audit.ts`, `packages/i18n/src/messages/en/channel.ts`, `en/error/chat.ts`, `en/source.ts`.
Also touched, because the build breaks without it (one line or one case each): `ServerAuditLog.tsx`, `team-api-server.ts` (the "not served yet" line), `remote-peer.ts`, `remote-server-event-stream.ts`, `team-webrtc-client-transport.ts` (skip the two new events), `push-notification-seal.ts`, the `SideOptions` literals in `crates/host/src/api_server.rs`, `crates/team-webrtc/src/{caps,host_peer}.rs`, `crates/servers/src/http.rs`, `crates/team/src/host.rs`, `crates/team/tests/adapter.rs`, `scripts/team-protocol-decoder-e2e.ts`.
Does: section 9. Done when: both hosts compile; old clients decode a channel with the new fields; `bun run test:team-protocol-decoders`, `test:team-protocol-v10` pass.

### WO-B0. Guest scope and decisions (**start now**, beside A0)
Owns: new `packages/contracts/src/team-protocol/guest-v1.ts`, `guest-scope.json`, `guest-decisions.json`, `crates/team/data/guest-scope.json`, `scripts/fixtures/guest-decisions.json`, `scripts/guest-decisions-check.ts`, capability `guest-v1` (append), audit and text files for guests (the same shared files as A0 only after A0 merges: B0 writes new files and hands the append lines to the coordinator).
Does: for every route string (search R1), event type and send function of `03-connection-map.md` §6 and §7, one decision; the allow-list rows of section 3.2; the stored-file shape; the guest routes. Opens the three open (U) points: `remote-screen` and `browser-view` upgrade auth, desktop stream auth, and how far the credit wallet is open to a plain member.
Done when: the check script lists zero routes without a decision on both hosts.

### WO-A1T. TS host: people in channels
Owns: `src/backend/channel-service.ts`, `channel-store.ts`, new `src/backend/channel-people.ts`, `src/main/team-api/route-channels.ts`, new `src/main/team-api/channel-people.ts`, tests `src/backend/channel-people.test.ts`.
Does: `people`, `talk`, `since`; people-mode rule 1 (no routing, mention only); private visibility rule 2; the `since` cut on page, search, cursor, unread, attachments; project chat creation hook; save of people; audit. Does not edit `team-api-server.ts`.
Tests: T-CHAT-NOAGENT, T-CHAT-SINCE, T-CHAT-PRIVATE, T-CHAT-OLDFIELD (TS).

### WO-A1R. Rust host: people in channels
Owns: `crates/db/src/channels.rs`, the Rust channel service file (the builder names it first; search `ChannelService` in `crates/core`), `crates/host/src/api_routes/channels.rs`, new `crates/host/src/api_routes/channel_people.rs`, `crates/host/tests/group_chat.rs`.
Does: the same as A1T. Same tests.

### WO-A2T. TS host: typing, person mentions, events, push
Owns: `src/main/team-api-server.ts` (after B1T), new `src/main/team-api/channel-typing.ts`, the push service file (the builder names it), `src/backend/channel-service.ts` (mention only).
Does: `channel-typing` and `channel-people-changed` events sent only to the chat's people; `chat-message` push; mention levels; `POST /v1/team/people`. Tests: T-CHAT-END, T-CHAT-PUSH, typing leak.

### WO-A2R. Rust host: typing, mentions, events, push
Owns: `crates/host/src/api_events.rs`, `api_routes/push.rs`, `crates/team-webrtc/src/host_peer.rs` (event encoding by hand, V in `02-contracts.md` §1), the Rust push service. Same as A2T.

### WO-A3. Desktop and web: "New group chat"
Owns: `src/renderer/src/features/channels/**`, `src/renderer/src/features/sidebar/WorkspaceSidebar.tsx` (menu label only), `packages/ui/src/features/channels/**`, `packages/i18n/src/messages/en/sidebar.ts`, preview mocks.
Does: dialog with People and Agents; people list in the chat header; mention picker for people; typing line; "Show earlier messages" tick per person; "This computer is offline"; the warning that memories are not hidden. The people picker lists server members now (guests later in B3). Mock host for tests until A1 merges. Test: `bun run test` for the channel features, no app start.

### WO-S1. Account service: guest flag (live deploy waits for the user)
Owns: `apps/auth-api/migrations/0078_membership_guest.sql`, `apps/auth-api/src/server/remote-control-plane.ts`, `credit-service.ts`, `credit-spending.ts`, `apps/auth-api/test/*guest*`, `packages/contracts/src/remote-*.ts` (field `guest`, optional).
Does: section 5 table. Tests T-GUEST-ACCOUNT on a local D1 only. **Builds and tests only. No deploy, no live call** (the user decides). Then `scripts/sync-shared-packages.ts` to `CodeBot-Servers` as a separate commit.

### WO-B1T. TS host: guest store and gate
Owns: new `src/main/guest-store.ts`, `src/main/team-api/guest-gate.ts`, `src/main/team-api-server.ts`, `src/main/team-store.ts` (`guest` on the member summary), `src/main/application-services.ts` (wiring), push and Live Activity files (one line each), `scripts/guest-e2e.ts`.
Does: section 3.1 and 3.2. Fail closed on a damaged file. Tests T-GUEST-ROUTES, EVENTS, UPGRADE, PUSH, FILE, PROMOTE, RACE.

### WO-B1R. Rust host: guest store and gate
Owns: new `crates/host-admin/src/guests.rs`, `crates/host/src/api_routes/guest_gate.rs`, `mod.rs`, `api_events.rs`, `ports.rs`, `crates/host/tests/guests.rs`. Same tests.

### WO-B2T / WO-B2R. Invite, grants, end of access (TS / Rust)
Owns (T): `src/main/team-api/route-guests.ts`, `src/main/team-api/route-team.ts` (invite), `src/main/host-service.ts`, `src/main/ipc/team-handlers.ts`, `src/main/guest-store.ts` (grant functions). Owns (R): `crates/host/src/api_routes/guests.rs`, `crates/core/src/channels/team.rs`-like invite handler (builder names it), `crates/core/src/channels/projects.rs` (list only).
Does: the guest invite (email bound only, never a permanent link, refused when the Worker did not confirm the flag, refused when the person is already a member: then a plan 019 share or a chat add), grants, revoke, promote, last-grant end (revoke the account membership through the existing member removal, retry, owner button "Remove from server"), hooks of WO-5A/5B. Tests T-GUEST-GRANTED, T-GUEST-END, T-CHAT-END.

### WO-B3. Desktop and web: guest invite and guest view
Owns: `src/renderer/src/features/projects/**` (S-2 "Invite by email"), `src/renderer/src/features/servers/ServerMembersSection.tsx`, `src/renderer/src/features/sidebar/**` (guest sidebar), `packages/ui/src/features/servers/**`, texts.
Does: invite from the project share page and from the group chat people picker; guest list with "Remove" and "Make full member"; guest view without Settings and Members; offline text. Waits for WO-4.

### WO-P1. Phone (repository `ibrahimbisen/CodeBot-Phone`)
Owns (there): `apps/mobile/src/features/channels/**`, `apps/mobile/src/app/(app)/add-channel/**`, `channel-info/**`, `apps/mobile/src/features/push-notifications/**`, `apps/mobile/plugins/notification-service/NotificationService.swift`, `apps/mobile/modules/android-notifications/**`, `apps/mobile/changelog.d`. First `bun scripts/sync-shared-packages.ts phone <path>` from the Mac repo after A0/A1 merge.
Does: people in the create flow; people list; mentions; typing; offline state; guest view of the server; push kind `chat-message` in the Swift extension (an unknown kind shows "CodeBot" only); tap opens the channel by id. **Needs a phone build and an App Store release by the user.** The phone has no 1:1 message screen today; this plan does not add one.

### WO-C1. Cross-host and old-version tests (alone, stage 3)
Owns: `scripts/guest-chat-e2e.ts`, `crates/host/tests/guest_parity.rs`, `scripts/ci-e2e-suites.ts` (one line). Runs T-GUEST-OLD, parity of the two hosts on the same decision file, the two-computer test steps (added to `08-two-computer-test.md` by WO-D).

### WO-D. Docs and hand-over (alone, after WO-6 of plan 019)
Owns: `docs/architecture/servers.md`, `channels-and-messaging.md`, `changelog.d/guests-and-group-chat.md`, `plans/019-project-sharing/00-index.md` (decision 3 changed: "Same server only" becomes "a guest may be outside the server's members, closed by default"), `08-two-computer-test.md`.

16 orders: A0, A1T, A1R, A2T, A2R, A3 (6) + B0, B1T, B1R, B2T, B2R, B3 (6) + S1, P1, C1, D (4).

## 12. Risks and what only the user decides

Risks:
1. **Old host or downgrade fails open** (the person becomes a full member). Mitigation: the app refuses a guest invite to a host without `guest-v1`. A manual downgrade cannot be stopped.
2. **Two gates in two hosts.** The decision file and the byte-equal rule file are the control. A route added later with no row fails the test.
3. Paths before the token check (`remote-screen`, `browser-view`) are U.
4. A chat pick or a chat grant does not hide an agent's memories or what a person who can chat asks the agent to read (`01-design.md` §6.2). A guest with `chat` level on an agent can run the agent as the host's OS user. Recommendation: guest invites need the trust gate of plan 019 (§6.3) for any `chat` or `manage` level.
5. Plan 019 is not yet released; this plan stacks on it. A bug in 019's gate is a bug of the guest.
6. The phone is another repository and needs a store release.

Needs the user (each with my recommendation):

| # | Decision | Recommendation |
|---|---|---|
| 1 | Deploy the account service change (WO-S1). Live server, may change seat counts and credit access. | Yes, but after WO-S1 tests pass on a local D1. Ship group chat first. |
| 2 | Do guests use a paid seat? (Needs S1 to be free.) | No: guests are free. If the live Worker has a hard license limit, check it before the deploy. |
| 3 | A relay that holds messages while the computer is off (stores private chats outside the computer, live Worker change). | No for now. Offer an always-on hosted server instead. |
| 4 | Accept that a manual downgrade of the owner's app opens guests. | Accept; say it in the changelog. |
| 5 | Lower protection: a guest with `chat` level on an agent can ask it to read files (Normal lock). | Require Strict lock or the trust confirmation, as plan 019 §6.3. |

Decided by me (default, no cost, no lower protection): one "New group chat" entry; people mode starts no agent without a mention; new person reads from the moment they join; admins do not read private group chats; no 1:1 messages for guests; only owner or admin invite guests; email-bound invites only; the project chat is made with the first share.

## 13. Not checked

- The live account Worker (version, limit, license mode). I did not connect.
- The Rust copies of the invite, member sync and channel service (file names are guesses from the TS side; the builders name them).
- `remote-screen` and `browser-view` upgrade authorization; the exact spend rights of a plain member on the server credit wallet.
- Whether an old build keeps unknown `channel_json` fields.
- The phone app's code beyond its file list; the Notification Service Extension's handling of an unknown kind.
- The desktop cache of a joined server (what stays on disk after access ends).
- The route and event count is plan 019's (740 and 61); I did not recount.
