# 020. Group chat on channels (contracts and work orders)

Split from plan 019 (`10-project-only-guest.md`, branch `feature/project-sharing`). Group chat ships before project sharing. This plan holds the group chat part only. Guests, grants and project chats are not here.

Branch `feature/group-chat` comes from `main`. The contracts (WO-A0) are done and in it. No host serves the capability yet.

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

## 5. Desktop UI seam (WO-A3, branch `feature/group-chat-ui`)

The renderer reaches the host through `src/renderer/src/features/channels/group-chat-port.ts`. It reads these members of `window.codebot.agent` and turns the feature off when one is missing:

| Member | Form |
|---|---|
| `listTeamPeople()` | `Promise<TeamPerson[]>` (route `POST /v1/team/people`) |
| `setChannelPeople(input)` | `SetChannelPeopleInput` in, `{ channelId, revision }` out (route `POST /v1/channels/people/set`) |
| `setChannelTyping(input)` | `ChannelTypingInput` in (route `POST /v1/channels/typing`) |
| `onGroupChatEvent(listener)` | listener gets `{ type: "typing", channelId, memberId, typing }` or `{ type: "people-changed", channelId }`; returns an unsubscribe function |

The dialog saves a new chat with `people` (creator first, `since: "start"`) and `talk: "people"` when it has people, and `members` for the agents. A send carries `mentionMemberIds` (people named with `@Name` in the text) and `askAgents` (the "Ask agents" button). Removal shows when a chat with `people` leaves the channel list while it is open. The host stays the judge of rules 1 to 5.
