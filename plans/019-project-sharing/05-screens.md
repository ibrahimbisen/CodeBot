# 05. Screens and states

Desktop only in this version. All text goes into `packages/i18n/src/messages/en/project.ts` under the key prefix
`project.sharing.` (English only). The key is the name in the first column. A builder must not write a text in a
component.

Rules for every screen:

- Use the existing parts of `packages/ui` (dialog, tabs, list rows, checkbox, radio, banner, avatar). Do not make a new
  kind of control. U: the exact part names; the UI builder reads `ProjectSettingsDialog.tsx` and
  `ServerRolesSection.tsx` and reuses what they use.
- Never decide by the server kind (`kind === "local"`). Decide by the capability and by `sharing.myLevel`.
- Never show an empty list when a read failed. Show the old data and a retry row.
- Every control works with the keyboard and has a name for a screen reader.

## S-1. Project settings, tab "People"

Shown when: the server has `project-sharing-v1`, and `sharing.myLevel === "owner"`.

```
People                                                        [ Add people ]
Choose who on this server can use this project and its agents.

  Owner   Olga Petrova
  ─────────────────────────────────────────────────────────────────────────
  (o) Everyone on this server     [ No access      v ]
  (b) Ben Carter                  [ Can view       v ]   3 chats      [ Change chats ] [ Remove ]
  (a) Anna Lee                    [ Can chat       v ]   All chats    [ Change chats ] [ Remove ]

  Admins of this server always have full access.
                                                            [ Cancel ] [ Save ]
```

| Key | Text |
|---|---|
| `tab` | People |
| `intro` | Choose who on this server can use this project and its agents. |
| `owner` | Owner |
| `ownerHost` | The owner of this server |
| `ownerLeft` | (left the server) |
| `everyone` | Everyone on this server |
| `level.none` | No access |
| `level.view` | Can view |
| `level.chat` | Can chat |
| `level.manage` | Can manage |
| `level.view.hint` | Reads the chats that you pick and the project files. |
| `level.chat.hint` | Also writes to the agents, starts chats, and answers the agents' approval questions. |
| `level.manage.hint` | Also changes the agents' instructions, memories and routines. Sees all chats. |
| `chats.all` | All chats |
| `chats.count` | {count} chats |
| `chats.none` | No chats yet |
| `changeChats` | Change chats |
| `remove` | Remove |
| `add` | Add people |
| `adminsNote` | Admins of this server always have full access. |
| `save` | Save |
| `saved` | Sharing saved. |
| `takesAway` | {name} can use {count} of these agents through a server role today. After you save, {name} sees only the chats that you pick here, and can at most chat. |
| `takesAwayLevel` | This lowers the access of {name} to “{level}”. (`{level}` is the level label of S-2, as it is.) |
| `takesAwayEveryone` | Every member can use {count} of these agents through the Everyone role today. After you save, members see only the chats that you pick here. |
| `startedPart` | Chats that members started |
| `everyoneRemoved` | After you save, members without their own settings lose this project. Chats that they started are no longer shared with them, also if you add "Everyone" again later. |
| `ownReplaces` | This person's own settings replace the settings for everyone. |
| `fallsBack` | After you remove {name}, the settings for everyone apply to {name}: {level}, {chats}. That is more than {name} has now. |

States:

| State | What shows |
|---|---|
| Loading | The rows area shows the loading part of the dialog. "Add people" and "Save" are off. |
| Empty | Only the Everyone row (No access) and the line `empty`: "This project is not shared with anybody." |
| Error on read | `readError`: "Could not load the sharing list." and a button "Retry". No rows. "Save" is off. |
| File damaged (Q-13) | `damaged`: "The sharing list could not be read. Save it again to repair it." Empty rows. "Save" is on. |
| Offline | Banner `offline`: "No connection to the server. You can look, but not save." All controls off. |
| Unsaved changes | "Save" is on. Closing the dialog asks `discard`: "Discard your changes to sharing?" [Discard] [Keep editing]. |
| A row whose person is in `exposure.otherAccess` and whose draft is "All chats" with a level below `highest` | The warning `takesAwayLevel` under the row. "Save" asks once: [Save] [Cancel]. |
| A row whose person is in `exposure.otherAccess` and whose draft is "Only the chats I pick" | The warning `takesAway` under the row. For the Everyone row: `takesAwayEveryone`. "Save" asks once: [Save] [Cancel]. |
| The Everyone row's chat page, when people with no own row started chats | A part `startedPart` under the agents: one row per started chat with the person's name, ticked unless hidden. The untick stores a hidden mark for that person (`hiddenStarted`); it does not make a row for the person in S-1. |
| The Everyone row is removed in the draft | The warning `everyoneRemoved` under the list. "Save" asks once: [Save] [Cancel]. The same text shows in S-5 when the last deciding entry of a person who started chats is removed. |
| A member row while an Everyone row exists (`everyone` is not null) | The line `ownReplaces` under the row, always. |
| A member row is removed in the draft while an Everyone row exists, and Everyone gives a higher level or a chat that the own entry did not | The warning `fallsBack` under the row and in S-5. "Save" asks once: [Save] [Cancel]. The same check runs when the Everyone row is added or widened: it does **not** reach people with an own row, and the page says `ownReplaces`. |
| Stale (409) | Banner `stale` = the text of `error.project.sharingStale`. The list is the new one from the host. Draft changes that still apply stay marked. |
| A row with level set and no chat | The count shows `chats.none` in the warning colour, with the hint `nothingShared`: "This person sees no chat yet. Choose chats." |
| Level `manage` | The chat part shows `chats.all` and "Change chats" is off, with the hint `manageAll`: "A person who can manage sees all chats." |
| Long list (200 people) | The rows area scrolls. A filter field `filter`: "Find a person" shows above 10 rows. |
| Limit reached | "Add people" is off, hint = `error.project.sharingLimit`. A pick over a chat limit: the save shows `error.project.sharingEntryChatLimit` or `error.project.sharingProjectChatLimit` (`projectShareLimitPassed` before the save). |
| No permission (a manager sharee, a member) | The tab is not shown. |
| Old host | The tab is not shown. |

Keyboard: Tab goes row by row; inside a row: level, Change chats, Remove. The level control is the standard select.
Screen reader name of a row: "{name}, {level}, {chat count}". Remove: "Remove {name}".

## S-2. Add people

A picker over S-1. It lists server members with the role member, without those who already have a row.

| Key | Text |
|---|---|
| `add.title` | Add people |
| `add.search` | Search members |
| `add.empty` | Everybody on this server is already in the list. |
| `add.noMatch` | No member with that name. |
| `add.adminsHidden` | Owners and admins are not listed. They already have access. |
| `add.next` | Choose chats |

Many members can be ticked. All get the same level and the same first pick; each can be changed later.
States: loading (member list), error ("Could not load the members." Retry), offline (off).
Keyboard: arrow keys move, Space ticks, Enter goes on. Each row: "{name}, not selected / selected".

## S-3. Choose chats (the selection page)

Opens after S-2 and from "Change chats". Full height of the dialog.

```
Chats that Ben can read                                            [ x ]

 ( ) All chats, also new ones
 (•) Only the chats I pick                           3 of 148 selected

 [ Search chats                    ]        [ Select all ] [ Clear ]

 v  Atlas                                             [ ] all of Atlas
      [x] Main chat          whole history, with reports of all threads
      [x] Fix login bug                               2 days ago
      [ ] Tax notes                                   5 days ago
      [x] Deploy plan              started by Ben     today
 >  Scout                                             [ ] all of Scout
 v  Archived (12)

 ! What picking chats does not hide
   - The agent remembers things from all its chats and can repeat them.
   - Files that the agent made are in the project folders. Ben can read them.
   - The main chat shows a short report of every thread.
   - Folder lock is Normal: a person who can chat can make the agent read
     other files on this computer.  [ About folder lock ]

                                                   [ Back ] [ Share ]
```

| Key | Text |
|---|---|
| `pick.title` | Chats that {name} can read |
| `pick.titleEveryone` | Chats that everyone on this server can read |
| `pick.all` | All chats, also new ones |
| `pick.picked` | Only the chats I pick |
| `pick.count` | {selected} of {total} selected |
| `pick.search` | Search chats |
| `pick.selectAll` | Select all |
| `pick.clear` | Clear |
| `pick.allOfAgent` | All of {agent} |
| `pick.main` | Main chat |
| `pick.mainHint` | Whole history, with reports of all threads |
| `pick.mainChatReports` | If you share this main chat, thread reports in it show only "A thread finished. Its result is not shared in this chat." when a person here cannot read the thread. This is so for you too. You open the thread with one click. |
| `report.withheld` | A thread finished. Its result is not shared in this chat. |
| `report.openThread` | Open thread |
| `pick.startedBy` | Started by {name} |
| `pick.untickStarted` | {name} started this chat. {name} will no longer see it. |
| `pick.archived` | Archived ({count}) |
| `pick.newNote` | Chats made later are not shared. Come back here to add them. |
| `pick.allNote` | {name} reads every chat of these agents, also chats made later. |
| `pick.notice.title` | What picking chats does not hide |
| `pick.notice.memories` | The agent remembers things from all its chats and can repeat them. |
| `pick.notice.files` | Files that the agent made are in the project folders. {name} can read them. |
| `pick.notice.reports` | A chat is shared whole. The main chat shows the thread reports that are already in it and messages that other agents send to it. |
| `pick.notice.lockStrict` | Folder lock is Strict: the agent's tools are limited to this project and the agent's own files. |
| `pick.notice.lockNormal` | Folder lock is Normal: a person who can chat can make the agent read other files on this computer. |
| `pick.notice.lockOpen` | There is no folder lock: a person who can chat can make the agent read and change anything on this computer. |
| `pick.notice.sessions` | A person who can chat can ask the agent to read its own earlier chats from its files, also chats that you did not pick. |
| `pick.notice.history` | In a chat that you share, the agent reads and uses only what every person in that chat can read. This also limits you there: ask in a chat that is not shared. |
| `pick.notice.projects` | A person who can chat can ask the agent for the list of all projects on this server, with their folders and instructions. |
| `pick.notice.sharedFolder` | Every member of this server can read the server's shared folder. |
| `pick.notice.cost` | {name}'s work with these agents uses your provider accounts. There is no limit per person. |
| `pick.notice.others` | A person who can chat can stop a reply and change waiting messages of other people in a chat that both can read. |
| `pick.notice.screen` | This server lets every member control this computer's screen. {name} can see every chat there. Change it in Server settings, Remote desktop. |
| `pick.notice.channels` | In a channel, these agents answer from their memories, as for every member of the channel. |
| `pick.notice.approve` | A person who can chat can also answer the agent's approval questions. |
| `pick.notice.autoApprove` | {count} agents approve their own actions. |
| `pick.lockLink` | About folder lock |
| `pick.share` | Share |
| `pick.saveChats` | Done |
| `pick.back` | Back |

Rules:

1. The default radio is "Only the chats I pick", with nothing ticked.
2. The notice is always visible above the buttons. It is not a tooltip and cannot be closed. The lock line is chosen
   from `exposure.folderLock` and `exposure.unlockedAgents`. The lines `sessions`, `approve`, `autoApprove`, `cost` and
   `others` and `projects` show when the level is `chat` or `manage`. `sessions` shows at every folder lock level. `history`,
   `channels` and `sharedFolder` always show. `screen` shows when `exposure.remoteScreenAllMembers` is true, in the warning colour, first
   in the list. The notice holds every risk of `01-design.md` §6.2 and §6.4 that the owner can act on.
3. "Select all" ticks every row of every agent, also archived ones. It is off until all pages are read.
4. "All of {agent}" ticks the rows of that agent that exist now. It is not "also new ones".
5. A chat that this person started shows the label `pick.startedBy`. It is ticked unless the owner hid it, also when it is not in the pick. Unticking it asks `pick.untickStarted` [Hide it] [Cancel] and puts it into `hiddenStarted`; ticking it removes the mark. It does not count for the limit of 2000 picked chats.

5b. When the owner ticks the row of a main chat, the line `pick.mainChatReports` shows under that row before the save
   and stays while the row is ticked.
5c. In the conversation view (S-9 area): a report message with the text `report.withheld` shows the button
   `report.openThread` when the viewer can read the thread named by `exchange.senderTaskId`; the click opens that
   thread. No button for a viewer who cannot read it.
6. Search filters the rows by title in the client. It does not change ticks of hidden rows. The count is of all rows.
7. With nothing ticked and "Only the chats I pick": "Share" stays on, and the confirmation `pick.nothing` shows:
   "{name} will see the agents but no chat. With Can chat, {name} can start new chats." [Share anyway] [Back].
8. Routine threads are not listed.

States:

| State | What shows |
|---|---|
| Loading first page | The list shows the loading part. Radios and buttons off. |
| Loading more | A loading row at the end. "Select all" shows `pick.loadingAll`: "Loading all chats…". |
| Empty project (no agents) | `pick.noAgents`: "This project has no agents yet." Only the radio "All chats, also new ones" can be used. |
| Agent with no thread | Only its "Main chat" row. |
| Error | `pick.readError`: "Could not load the chats." Retry. Ticks made so far stay. |
| Error on more pages | End row `pick.moreError`: "Could not load more chats. Retry". "Select all" off. |
| Offline | Banner as S-1. Everything off. |
| 2000 ticked | `pick.limit`: "Choose All chats, or fewer than 2000." Unticked rows are off. |
| Long list | The list is virtual (U: the existing virtual list part; the builder reuses the one of the chat picker `ProjectChatPicker.tsx`). Agent groups fold. |
| A chat was deleted (400 on save) | `pick.gone`: "One chat no longer exists. Check the list and save again." The list is read again. |

Keyboard: Tab to radio group, search, Select all, Clear, list. In the list: Up and Down move between rows, Left and
Right fold and open a group, Space ticks, Home and End jump. Screen reader: the list is a tree; a row says
"{title}, {agent}, {date}, selected / not selected"; the count line is a live region that says the new count after a
tick; the notice is a region with the name of `pick.notice.title`.

## S-4. Confirm trust (the trust gate)

Shows when the host answers `sharingNeedsTrust`, or before the save when `exposure.needsTrust` is true and a draft
entry has `chat` or `manage`.

| Key | Text |
|---|---|
| `trust.title` | These people can use this computer through the agents |
| `trust.body` | This project has no Strict or Normal folder lock, or one of its agents has full access. A person who can chat can make an agent run any command as you on this computer, and read any file, also other chats. |
| `trust.list` | {count} people get this access: {names} |
| `trust.confirm` | I trust these people with this computer |
| `trust.cancel` | Cancel |
| `trust.lock` | Change the folder lock instead |

The confirm button is not the default. Enter does not confirm. Escape cancels. The dialog has the alert role.

## S-5. Remove a person

`remove.title`: "Stop sharing with {name}?"
`remove.body`: "{name} loses this project at once. A reply that an agent is writing for {name} stops. Chats that
{name} started stay in the project."
`remove.fallsBack`: the text `fallsBack` of S-1, shown when an Everyone row exists (in the warning colour when it gives
more; else: "The settings for everyone then apply to {name}."). Then `remove.body` does not say "loses this project".
`remove.manager`: "Routines and memories that {name} made stay." (only for a `manage` entry)
Buttons: `remove.confirm` "Stop sharing", `remove.cancel` "Cancel". The removal is part of the draft; it is saved with
"Save".

## S-6. Move an agent (not built: the dialog does not exist)

Searched twice (2026-12-17, WO-3b): the repo has no dialog or page that moves an agent from one project to another.
An agent changes project only by a drop on a project in the sidebar (`WorkspaceSidebar.tsx`, `mutateLayout`), which calls
`projects.addAgent` at once, with no dialog. So there is no place for the line `move.sharedNote`, and the key does not
exist. The drop is allowed only for the owner of the target project (`sharing.myLevel === "owner"`) and an admin.
If a move dialog is added later, add the line then: "This changes who can reach this agent." Shown when the source or the
target project has `sharing.shared === true`.

## S-7. The sharee: a shared project in the list

| Key | Text |
|---|---|
| `mark.shared` | Shared by {name} |
| `mark.sharedHost` | Shared by the server owner |
| `mark.sharedByYou` | Shared |
| `mark.level.view` | View only |
| `mark.picked` | Some chats |

The owner sees `mark.sharedByYou` on a project with `sharing.shared`. The sharee sees `mark.shared`, and
`mark.level.view` when `myLevel` is `view`, and `mark.picked` when `chats` is `picked`. The marks use the existing badge
part. Screen reader: the marks are part of the row name.

Project menu of a sharee: "Open", and `leave.action` "Leave project" (S-11) when the member has an own entry. No
archive, delete, folders, providers. With `manage`: "Settings" with the tabs general and agents.

## S-8. The sharee: project with no shared chat

`empty.view`: "No chat of this project is shared with you yet. Ask {owner}."
`empty.chat`: "No chat of this project is shared with you yet. You can start one." and the button `newChat` "New chat".

## S-9. The sharee: an agent whose main chat is closed

Shows in place of the main chat when `mainChatShared === false`.

`closedMain.title`: "The main chat of {agent} is not shared with you"
`closedMain.view`: "You can read the chats that {owner} picked. They are in the list."
`closedMain.chat`: "You can read the chats that {owner} picked, or start your own."
Button (level `chat`): `newChat` "New chat". It calls `projects/chats/start`.
No composer. No history. No preview text in the sidebar row; the row shows `closedMain.row`: "Shared chats only".
The client must not call a main-chat route for this agent (conversation, queue, pins, search, unread).

## S-10. The sharee: view only

The composer is read-only with `viewOnly.note`: "You can read this chat. {owner} did not allow you to write."
No approval buttons. No "New chat". This state is new: the desktop has no view-only composer today. Build it from `sharing.myLevel === "view"`.

## S-11. Leave project

`leave.title`: "Leave {project}?"
`leave.body`: "You lose this project and its agents. {owner} can share it again."
`leave.everyone`: "You still see this project, because it is shared with everyone on this server." (after a leave that
left Everyone access; shown as a notice)
`leave.confirm` "Leave", `leave.cancel` "Cancel".
A member with only the Everyone entry does not get the action.

## S-12. Access ended while the chat is open

`ended.title`: "This chat is no longer shared with you"
`ended.body`: "{owner} changed the sharing of {project}."
Button `ended.close` "Close". Text in the composer is dropped. The view does not try to read again.

## S-13. Server audit (existing page, new rows)

| Kind | Text |
|---|---|
| `project-shared` | {actor} shared the project {project} with {member} ({level}, {chats}) |
| `project-share-level` | {actor} changed {member} on {project} from {from} to {to} |
| `project-share-chats` | {actor} changed the chats of {project} that {member} can read (+{added}, -{removed}) |
| `project-unshared` | {actor} stopped sharing {project} with {member} |
| `project-left` | {member} left the project {project} |
| `project-trust` | {actor} confirmed full computer access for people on {project} |

`{member}` is `everyone` "everyone on this server" when the member is null.

## S-14. Requests that the host refuses for an agent with picked chats, and what the user sees

One client rule: `scopedAgent(agentId)` is true when the agent's project has `sharing.chats === "picked"`.
`chatOpen(agentId, taskId | null)` is true when the chat is in the member's lists (`mainChatShared`, the project chat
list). For such an agent the client **does not send** the automatic requests below and **hides** the actions. If a
refused answer still arrives (404 `error.team.agentNotFound` or `error.project.chatNotShared`) for a scoped agent, the
client shows nothing for an automatic request and S-12 for an open chat. **No raw error text and no error toast.**

| Request | Where the desktop sends it | When | For a scoped agent |
|---|---|---|---|
| Main chat: read, page, mark read, mark unread | `features/conversation/conversation-context.tsx`, `conversation-port.ts` | on open | Not sent when `mainChatShared === false`. S-9 shows. |
| Agent queue: list | `turns.tsx`, `turns-port.ts` | on open, on event | Not sent when the main chat is closed. No queue strip. |
| Queue: cancel, edit, steer, update, reorder | `turns.tsx` | user action | Shown only in an open main chat. |
| Active queues list | `turns.tsx`, `turns-port.ts` | automatic | The host leaves the agent out. Nothing to do. |
| Waits: list, cancel | `turns.tsx`, `turns-port.ts` | on open | Not sent. No waits strip. |
| Routines list | `turns.tsx`, `global-search-sources.ts` | on open, on search | Not sent. No routine entries. |
| Pinned messages: list | `conversation-context.tsx` | on open | Sent; the host returns only pins of open chats. |
| Pin, unpin | message menu | user action | Shown in an open chat. |
| Reactions | `conversation/stores/message-actions.ts`, `conversation-runtime.ts` | user action | Hidden. |
| Branch from a message; branches list | `ConversationThread.tsx`, `ConversationTimeline.tsx`, `ConversationSideThread.tsx`, `conversation-scope.ts` | user action; on open | Hidden; the list is not sent. |
| Delete message, clear context, compact, delete history | `WorkspaceConversation.tsx`, `ProjectChatPanel.tsx`, `turns-port.ts` | user action | Hidden. |
| Side question | `ConversationComposer.tsx`, `project-side-question.ts` | user action | Shown in an open chat with level `chat`. |
| Memories, skills, routines, instructions, folders panels | `memories-port.ts`, `ConversationPanels.tsx` | panel open | Panels hidden. |
| Installed skills of the agent (`GET /v1/agents/:id/skills`, batch 3) | the skills panel of the agent | panel open | Not sent. Panel hidden. |
| Agent admin settings | `agents/remote-agent-admin.ts` | on open (joined server) | Not sent. |
| Goal | `slash-commands/goal-command.ts` | slash command | The command is not offered. |
| Usage, analytics of the agent | `usage/computers-usage.ts`, `files/storage-usage.ts` | page open | The host leaves the agent out. Nothing to do. |
| Conversation reads | `agents/agent-event-bridge.tsx`, `servers/server-scope.tsx` | on connect | Sent; the host cuts the entry when the main chat is closed. No unread mark for it. |
| Pending prompts list, pending approval read | `agents/agent-event-bridge.tsx`, `turns.tsx` | on connect, on event | Sent; the host returns only those of open chats. |
| Message search, file search | `navigation.tsx`, `global-search-sources.ts`, `conversation-context.tsx` | user search | Sent; results only of open chats; file results of the agent are absent. An empty result shows the normal "no results". |
| Browser tabs, browser view of the agent | agent dock, `BrowserFullViewAdapter.tsx` | panel open | Panel hidden. |
| Typing mark | composer | typing | Not sent when the main chat is closed. |
| Attachment download or preview of a closed chat | message view | - | Cannot happen: the message is not shown. A stale link answers 404 and shows the existing "file not found" state. |
| Step details of a turn | reply view | user opens a reply | Sent only for turns of an open chat. |

The "when" column is from the role of each file. The builder of WO-3 confirms each trigger while editing the file; T-UI
opens a scoped agent on a joined server and fails on any error toast or any request in this table that should not be
sent (the test reads the Team API log of the test host).

## Keys that WO-1 added to the texts of this file

Prefix `project.sharing.`: `row`, `removeName`, `discard.confirm`, `discard.keep`, `add.readError`,
`pick.shareAnyway`, `pick.hide`, `pick.row`, `selected`, `notSelected`, `remove.fallsBack`, `audit.shared`,
`audit.level`, `audit.chats`, `audit.unshared`, `audit.left`, `audit.trust`, `audit.everyone`. Plural forms exist for
the chat count, the auto-approve notice and the trust list. The retry button uses `common.retry`.

## What the sharee never sees

The list of other sharees. The pick of another person. Chats out of scope, their titles, their counts, their unread
marks, their previews. The People tab. Folder, provider, archive and delete actions.
