# 020. Group chat on channels (contracts and work orders)

Split from plan 019 (`10-project-only-guest.md`, branch `feature/project-sharing`). Group chat ships before project sharing. This plan holds the group chat part only. Guests, grants and project chats are not here.

Branch `feature/group-chat` comes from `main`. The contracts, the Rust host and the desktop screens are done. `feature/group-chat-final` merges them.

## 1. Rules

1. **People mode does not call an agent.** A message of a person starts an agent only when it opens with `@Agent` or `@everyone-agents` (the existing leading-address rule, `leadingAddress`) or the person uses the "Ask agents" button. No routing turn, no lead answer, no AI usage for any other message. The check is in the channel service before routing. Test: zero provider spawns and zero usage rows for 100 person messages.
2. **Who reads.** Only the people in `people`. The server owner and admins do not read a chat that is not theirs (same as 1:1 messages today). The computer's own user can still open the database; the page says so.
3. **Older messages for a new person.** Default: from the moment they are added (`since` = the next sequence). The owner can tick "Show earlier messages" for one person when adding. A page request below `since` is cut in the host (the page, the search, the cursor, the unread count, the attachments).
4. **Agents in the chat** answer from their own memory and the chat. Memories are a known limit and the dialog says it.
5. **End of access.** When a person is removed: at once the chat leaves their lists, their open stream stops, their typing stops, their unread and push stop, their running turns in that chat stop.
6. **Mentions of people** (`@Name`, by member id in the message, so a renamed person still matches). A mention raises that person's notification level to "all".
7. **Typing**: `channel-typing` event, 5 s timeout, only to the people of the chat (same code path as `DirectTypingRealtimeEvent`).
8. **Push**: a new event kind `chat-message` in the push service. It goes to each person of the chat who is away, not the sender, respects mute and the level (`all`, `mentions`, `none`; default `all`). The sealed text is "name: preview" (the existing seal; the Worker route is unchanged).

Stored in `channel_json` (no migration). Whether old builds keep unknown fields is to prove in test T-CHAT-OLDFIELD.

A client without the capability: a channel with `people` shows with the people faces, and the host still enforces rules 1, 2, 3 (an old client cannot bypass them).

## 2. Contracts (done, WO-A0)

Capability `group-chat-v1` (registry end, `since` 10, not bootstrap). TS: `packages/contracts/src/team-protocol/group-chat-v1.ts`. Rust: `crates/team/src/side.rs` (`with_channel_group_chat`, `with_channel_draft_group_chat`, option `group_chat`), `events.rs`, `audit.rs`. Test: `crates/team/tests/group_chat.rs` and the steps of `scripts/team-protocol-decoder-e2e.ts`.

| Part | Form |
|---|---|
| Channel (stored and on the wire) | `people?: { memberId, since: "start" \| sequence }[]` (at most 200, no duplicate), `talk?: "agents" \| "people"`, `projectId?`. All three optional. A stored person must have `since`. |
| Channel draft (save command) | `people?: { memberId, since?: "start" \| sequence }[]`, `talk?`. The host keeps the `since` of a person that is already in the chat, gives the next sequence to a new person, and takes a client `since` only when it is `"start"`. A save with `people` is the whole list. People are set in the same save as the chat, so a private chat is never open for a moment. |
| Send command | `mentionMemberIds?: string[]` (at most 50, no duplicate), `askAgents?: boolean`. |
| Wire carry | The channel codec drops fields it does not know. The new fields pass only when the side-route option `groupChat` is true (`TeamSideRouteOptions`, `SideOptions.group_chat`), the same pattern as `channelPicture`. An old peer never gets them. |
| `POST /v1/channels/people/set` | In `{ channelId, revision, people[], talk? }` (the whole list, a stale revision answers 409). Out `{ channelId, revision }`. |
| `POST /v1/channels/typing` | In `{ channelId, typing: boolean }`. Out `{}`. |
| `POST /v1/team/people` | In `{}`. Out `{ people: { memberId, name, avatarUrl? }[] }`, at most 1000. No email. It is a POST because optional route codecs are keyed by path and the data channel allows a body-less GET only for a fixed list. |
| Events | `channel-typing { channelId, memberId, typing }`, `channel-people-changed { channelId }`. Optional events: an old client ignores them. |
| Push | Kind `chat-message` in `PushNotificationKind` (`packages/team-client/src/push-notification-seal.ts`), constant `GROUP_CHAT_PUSH_KIND`. |
| Audit | `chat-person-added`, `chat-person-removed`, each `{ kind, channel: {id,name}, member: {id,name} }`. |
| Errors and texts | `error.chat.*` in `packages/i18n/src/messages/en/error/chat.ts`. Texts `channel.group.*` in `en/channel.ts`. |

Not in WO-A0: every host route, the `groupChat` option wired in each peer, IPC endpoints for the renderer, the push sender, the phone.

## 3. Work orders

### WO-A1R. Rust host: people in channels
Owns: `crates/db/src/channels.rs`, the Rust channel service file (search `ChannelService` in `crates/core`), `crates/host/src/api_routes/channels.rs`, new `crates/host/src/api_routes/channel_people.rs`, `crates/host/tests/group_chat.rs`.
Does: `people`, `talk`, `since`; people-mode rule 1 (no routing, mention only); private visibility rule 2; the `since` cut on page, search, cursor, unread, attachments; save of people; audit; `POST /v1/channels/people/set`. Wires `group_chat` in the host's `SideOptions` and serves the capability only when the routes work.
Tests: T-CHAT-NOAGENT, T-CHAT-SINCE, T-CHAT-PRIVATE, T-CHAT-OLDFIELD.

### WO-A2R. Rust host: typing, mentions, events, push
Owns: `crates/host/src/api_events.rs`, `api_routes/push.rs`, `crates/team-webrtc/src/host_peer.rs` (event encoding by hand), the Rust push service.
Does: `channel-typing` and `channel-people-changed` events sent only to the chat's people; `chat-message` push; mention levels; `POST /v1/channels/typing`; `POST /v1/team/people`.
Tests: T-CHAT-END, T-CHAT-PUSH, typing leak.

### WO-A3. Desktop and web: "New group chat"
Owns: `src/renderer/src/features/channels/**`, `src/renderer/src/features/sidebar/WorkspaceSidebar.tsx` (menu label only), `packages/ui/src/features/channels/**`, `packages/i18n/src/messages/en/sidebar.ts`, preview mocks.
Does: dialog with People and Agents; people list in the chat header; mention picker for people; typing line; "Show earlier messages" tick per person; "This computer is offline". The people picker lists server members. Mock host for tests until A1R merges. Test: `bun run test` for the channel features, no app start.

## 4. Rules for the builders

- Capability order is append-only. Do not move `group-chat-v1` in `TEAM_CAPABILITY_REGISTRY`.
- Do not edit generated files by hand (`crates/team/data/*`, `crates/team/tests/fixtures/*`). Record them again with `bun crates/team/tests/ts/record-team.ts` and `bun crates/team/tests/ts/record-wire.ts`.
- The released Mac app runs the Rust host. The TypeScript host (`src/backend`, `src/main`) gets no group chat work, only the small parts that keep the checks green (see the branch report).

## 5. Host interface for the screens (A1R and A2R, done)

IPC (renderer, `window.codebot`). Each one works on the local server and on a joined server (the desktop sends it to the route on the server).
| IPC | Input | Result | Route on a server |
|---|---|---|---|
| `agent.setChannelPeople` (`agent:channels:set-people`) | `SetChannelPeopleInput`: `{ channelId, revision, people: [{ memberId, since? }], talk? }`, scoped to a server | `{ channelId, revision }` | `POST /v1/channels/people/set` |
| `agent.channelTyping` (`agent:channels:typing`) | `ChannelTypingInput`: `{ channelId, typing }` | nothing | `POST /v1/channels/typing` |
| `servers.listPeople(serverId)` (`servers:list-people`) | server id | `TeamPerson[]` (`memberId`, `name`, `avatarUrl?`; no email, no disabled member) | `POST /v1/team/people` |

- A new chat: `agent.channelCommand({ type: "save", draft: { ..., people, talk: "people" } })`. The creator is added by the host. Send with `mentionMemberIds` and `askAgents: true`. Both are optional.
- A server without `group-chat-v1`: `setChannelPeople` fails with `error.chat.serverTooOld`. `channelTyping` does nothing. The screens must hide "New group chat" when `ServerSummary` has no `group-chat-v1`.
- `people` in a save and in `setChannelPeople` is the whole list. `since` is only an input for a new person: `"start"` lets them read earlier messages. Without it the host sets the cut to the next message. The stored `since` of a person never changes. The list may not be empty (`error.chat.peopleEmpty`). A stale `revision` gives `error.chat.peopleStale`: read the chat again.
- People mode: `people` set and `talk` not `"agents"`. A message then starts no agent and no routing. `@Agent` (`recipientAgentId`), `askAgents` or an agent name starts agents as before.
- Events reach the renderer as normal agent events: `channel-typing` (`{ channelId, memberId, typing }`, 5 s timeout, not sent to the typist) and `channel-people-changed` (`{ channelId, ... }`; a removed person still gets it once). `channels-changed` now goes only to the people of a chat.
- Reads: `listChannels`, `readChannel` and all other channel actions give a person only the chats they are in and only the messages from their `since`. The owner and admins are treated the same way. A chat that is not theirs answers "Channel not found".
- Push: "name: preview" (sealed, kind `chat-message`) goes to people who are away, not the sender. Server mute and level "nothing" stop it. A mention raises the level to "all".
- The route `/v1/agent-notification-levels/set` also takes the id of a chat that the member is in (mute).
- The preview mocks `src/renderer/src/preview/mock-codebot.ts` and `mock-team.ts` got one stub line each for the new methods (the commit hook needs them). Replace the stubs when you build the screens.

## 6. Desktop UI use of the host interface (WO-A3)

- The renderer port `src/renderer/src/features/channels/group-chat-port.ts` calls `servers.listPeople(serverId)`, `agent.setChannelPeople` and `agent.channelTyping`. It reads `channel-typing` and `channel-people-changed` from `agent.onEvent`.
- The save draft has no creator in `people`. The host adds the creator. `since: "start"` is sent only for people picked at creation.
- The screens show "New group chat" and the people parts only when the server has `group-chat-v1`.
- `AgentEvent` in `packages/contracts/src/ipc-agent-events.ts` got the two event types so the renderer can read them.
- Open: `src/main/remote-server-event-stream.ts` drops `channel-typing` and `channel-people-changed` for joined servers (an empty branch). The typing line and the live people update need that branch to forward them.

## 7. Agents-only chat becomes a chat of people

Channel settings > People > Add people (`ChannelEditor.tsx`, `ChannelPeopleDialog.tsx` with `startInAdd`). `set_people` on a chat with no people converts it: `next_people` keeps the actor at `"start"` (listed or not), a new person gets the next sequence (or `"start"` when ticked), `talk` becomes `"people"`, and `end_agent_memory` cuts the agent memory at the newest start point. Only an owner or admin may convert on a server (`require_manager_for_conversion`, also on the save route). Test: `t_chat_convert_a_chat_of_agents_becomes_a_chat_of_people_with_the_history_limit`.

## 8. Invite people by email

Capability `chat-email-invites-v1`, route `POST /v1/channels/people/invites`, IPC `agent:channels:invites`. One call with
`action`: `list`, `invite { email, showEarlier }` or `cancel { inviteId }`. The answer is the list of open invitations of
the chat. The link is only in the answer that made it.

- **Who.** The owner or an admin of the server who is a person of the chat. A member gets 403, an admin outside the chat 404.
- **Suggestions.** The app makes them on the computer of the user (`src/renderer/src/features/people/known-people.ts`).
  Sources: the member lists that the user already sees, and the invitations of servers that the user administers.
- **New people.** The account service has no search and no lookup by email. A full address shows "Invite {email}" and
  nothing about an account.
- **Binding.** The host makes a one-time invitation with the role Member and the email. The account service refuses
  another account (`invite_email_mismatch`). The service does not check who owns an address, so the link is the secret.
- **Join.** The host keeps the open invitations in `codebot-chat-invites-v1.json` (no link, no token). It adds a person
  only when the invitation was used, a member has that email, and the inviter is still an admin in the chat. Then it
  removes the entry, so a person who is removed later does not come back.
- **Email.** Not sent. This needs an SMTP account for the account service. The user copies the link.

## 9. Chat guests: one chat and nothing else

Since this change, an invitation by email from a chat does not make a member of the server. It makes a guest of that chat
(`chat-guests-v1`, `POST /v1/channels/guests`, IPC `agent:channels:guests`). Section 8 stays only for a host that cannot
open a chat for guests. The old route makes a guest too when the host can.

- **One address for each chat.** The host registers a second, small host at the account service, with the name
  `Chat: <name>`. It has its own team file, its own gateway and its own Team API (`crates/host/src/guest_chats.rs`). A guest
  is a member of that address only. The account service needs no change. The server does not know the guest's id, so no
  route, list or push of the server can include them. An app that does not know guests never opens the address, so an old
  host gives a guest nothing.
- **Closed by default.** `crates/host/src/guest_door.rs` lists what a guest may call. Each call checks again that the guest
  is in the people of the chat. The answers are copied field by field. A route or event that is not on the list is closed.
  `crates/host/tests/guest_decisions.rs` fails when a route or an event has no decision in `guest-decisions.json`.
- **Versions.** The guest's app must send `chat-guest-view-v1`, else the answer is 426. The inviter's app makes no
  invitation when the host has no `chat-guests-v1`.
- **Agents.** Off by default. The owner turns on "Guests may ask the agents in this chat" per chat. When it is off, a send
  has `noAgents` and starts nothing. A guest sees no task, approval or question.
- **Removal.** The guest leaves the people of the chat first, so all reads stop at once. Then the sessions and the
  connections close, the open invitations are cancelled, and the membership at the account service ends. If the account
  service is down, the host tries again. The address of a chat without guests and invitations is removed.
- **Full member.** Only in Server settings > Members. It makes a normal server invitation. When the person accepts it, the
  member takes the place of the guest in the chat, and the guest access ends.
- **What a guest can still learn.** The account service lists the names and emails of the people of the address: the owner
  and the other guests of the same chat. The agents' messages in the chat are visible. Guests on the phone get no push yet.

## 10. Invitations without a link (Mac)

1. The inviter picks a person (`userId`) or types an email. The host makes the chat address, then the invitation, then writes the book, then cancels the older invitation.
2. A typed email uses the `userId` when the people list has that email and the person is known or has a confirmed email. Else the answer is a link.
3. The invited Mac shows the card from its inbox. Accept needs no fingerprint from a link: the key of the address comes from the account service.
4. Tests: `crates/core/tests/chat_guests_two_computers.rs` (inviter), `crates/servers/tests/join_account.rs` (accept), `crates/core/src/channels/chat_invitations/tests.rs` (inbox).
