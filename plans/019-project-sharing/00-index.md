# Plan 019: Share a project, its agents and chosen chats with members of the same server

Planned at commit `caf04a496` of `ibrahimbisen/CodeBot`, 2026-12-16. WO-0 is done: the base is `525aaa469` (v0.80.325);
what changed is in `03-connection-map.md` §15, which wins over an older row of the map.
Every line number in this set is from `caf04a496` and is a hint only. The **function names** decide; lines move when
the fix branches merge.

## Status

- **Priority**: P1
- **Effort**: XL (13 work orders; see `07-work-orders.md`)
- **Risk**: HIGH (access control per chat, two host implementations, released wire protocol)
- **Database change**: none
- **Depends on**: 6 fix branches released first (`07-work-orders.md`, WO-0)
- **Category**: feature, security

## Reading order

| # | File | What it holds | Who must read it |
|---|---|---|---|
| 1 | `00-index.md` | This page: decisions, words, open points | everyone |
| 2 | `01-design.md` | The model: levels, chat selection, the scope gate, security limits, alternatives, risks | everyone |
| 3 | `02-contracts.md` | Every new or changed type, route, event, capability, error, stored file; example data; limits; old and new versions; the shared case table | every builder |
| 4 | `03-connection-map.md` | Every place that reads, sends, stores or shows a project, agent, chat or approval, on both hosts and in each client, with the searches that made the list | builders of the host and the reviewer |
| 5 | `04-sequences.md` | Step-by-step flows, with failures | builders and testers |
| 6 | `05-screens.md` | Every screen and state with its text | the UI builder |
| 7 | `06-bug-list.md` | Bugs that are likely, and the test that catches each | every builder, the reviewer |
| 8 | `07-work-orders.md` | One stand-alone order per builder, branch and build rules | the coordinator, every builder |
| 9 | `08-two-computer-test.md` | The final test on two real computers, in plain steps | the user |
| - | `09-verification.md` | A record of the second pass (what was opened, what it changed, the access gaps found). **Not needed to build**: every fact is in files 01 to 08. | the reviewer |
| - | `90-first-draft-superseded.md` | The first design. Do not build from it. | nobody |

## Decisions of the user (2026-12-16)

1. **Chats**: the person who shares picks, on a page, which chats the other person can read. All chats can be
   picked. A chat that is not picked must not be readable.
2. **Risky actions**: a person who can chat can also answer the agent's approval questions. The share page shows a
   clear warning. There is no "only the owner approves" switch in this version.
3. **Same server only.** No sharing or copying to another server.
4. Not asked, so the recommendation applies: **desktop first**. Web and phone show the shared agents and the picked
   chats where they already show agents and chats; they get no project grouping and no share page.

## The design in 12 lines

1. A share is: one member (or "Everyone on this server"), one level (`view`, `chat`, `manage`), and a chat choice.
2. The chat choice is "all chats, also new ones" or a list of picked chats. A new share has nothing picked.
3. A chat is a whole chat: the main chat of an agent, or one thread. There is no cut-off date inside a chat.
4. A sharee who can chat can always start new chats. A chat that they start is kept in a separate record for that
   person, never in an entry; it counts while an entry applies to them, and the owner can hide it. They write in an
   existing chat only when it is picked.
5. Shares live in one new host file, `codebot-project-shares-v1.json`. There is no database change.
6. The host works out two things at each check: the level on the agent, and the **chat scope** (`full`,
   `scoped` to a set of chats, or `none`).
7. The level and scope come from one table of 11 ordered rows (`01-design.md` §3). One entry decides for each
   person: the own entry, else the Everyone entry; never a mix.
   A person with **no** project entry keeps today's access exactly. A person with a `picked` entry reads only the
   picked chats of that project's agents, also when a role or the maker rule gives them more: the owner's choice wins, for the chats and for the level. Owner
   and admins always have everything.
8. For a `scoped` member, the agent is **hidden on every route and event** except on a short allow-list, and each
   entry of that list has a chat check. A route that names an agent and that nobody listed is closed. Routes and
   events that name no agent each have a written decision, and a test fails when a new one has none.
9. The allow-list is one data file that both hosts read, so the two hosts cannot differ.
10. The audience rule: an agent reads and quotes only what every person who can read the chat where the answer
    lands may read. It follows the request to other agents, subagents, threads, routines and reports. It limits the
    owner too in a chat that the owner shared.
11. The page says plainly what a chat pick cannot hide: the agent's memories, the files in its folders, the agent's
    own session files (a person who can chat can ask the agent to read them), and, when the folder lock is not
    Strict, the rest of the computer.
12. A canary test puts a secret word in a chat that is not picked, then calls every route and listens to every
    event as the sharee, and fails if the word shows anywhere.

## Words

| Word | Meaning |
|---|---|
| host | The computer that runs the server and its agents. |
| TS host | The TypeScript host (`src/main`, `src/backend`). Linux builds and Linux home servers run it. |
| Rust host | The Rust host (`crates/`). The Mac and Windows apps run it. |
| member | A person who joined the server. Server roles: `owner`, `admin`, `member`. |
| project owner | The member in `ProjectSummary.ownerId`. `null` means the host owner made the project. |
| share | One entry for one project: a member (or Everyone), a level, a chat choice. |
| sharee | A member who has a share. |
| level | `view`, `chat` or `manage`. The words of `agent-access-v1`. |
| main chat | The agent's own chat. It has no task id. Its thread id is `AgentSummary.threadId`. |
| thread | A second chat of an agent. Code and wire call it a task (`taskId`). A project chat is a thread. |
| chat | A main chat or a thread. |
| chat scope | What a member can read of one agent: `full`, `scoped` (main yes or no, plus a set of task ids) or `none`. |
| scoped member | A member whose scope on an agent is `scoped`. |
| canary | A unique word that a test puts where a sharee must not read. |

Do not name the feature "sharing" alone in code or text. `ServerSharingPanel.tsx` and `host-borrow-v1` mean "share
this computer". Use "project sharing", `projectShares`, `project_shares`.

## Numbers

- Connection points in `03-connection-map.md`: 204 rows, plus 15 rows of WO-0 (§15). Opened in the code by the planner: 192. Group decisions by
  route name: 4. New code with the place named: 7. Cannot be known here: 1 (the phone app).
- New capability: 1. New routes: 4. New events: 1. New IPC requests: 4, events: 1. New stored file: 1. New audit
  kinds: 6. New error texts: 10. Level rule: 11 ordered rows; case file: 25920 combinations
  (`fixtures/project-sharing-cases.json`, made by `fixtures/make-cases.py`).

## Open points

Nothing blocks WO-0 and WO-1. No question for the user blocks stage 1.

Builder rules (own worktree, own Rust target folder, the build queue `build.sh`, no push): `07-work-orders.md` §2.

Files 01 to 08 hold the final facts. `09-verification.md` is a record only.

Still open, and where it is handled:

| # | Open | Handled by |
|---|---|---|
| 1 | The phone app is in another repository. Assumed: it does not send the capability. The host then hides scoped agents from it. | `02-contracts.md` §11; test T-OLD |
| 2 | Whether a provider can read its other session files under the Strict lock in practice. | Test T-SESSION, run first; the page says "yes" until it is proven "no" |
| 3 | The exact trigger of each desktop request of `05-screens.md` S-14. | WO-3 step 6; test T-UI |
| 4 | Answered by WO-0: it added `attachmentOwners(id)` / `attachment_owners`, with agents and channels but no chat. WO-2A-2 and WO-2B-2 add the chat to that function (`02-contracts.md` §7). | done |
