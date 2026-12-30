# Terminals and dev servers of a server

A member can open a terminal on a joined server and use its dev servers. The requests use the Team API,
so they go over the same encrypted connection as the chats. No port opens on the server.

| Part | File |
| --- | --- |
| Terminals, access policy and limits | `crates/host/src/remote_tools.rs` |
| Routes of the host | `crates/host/src/api_routes/remote_tools.rs` |
| App channels, and the dev servers of this computer | `crates/core/src/channels/remote_tools.rs` |
| Wire contracts | `packages/contracts/src/team-protocol/remote-terminals-v1.ts`, `remote-dev-servers-v1.ts` |
| Terminal client for the desktop app and the phone app | `packages/team-client/src/remote-terminal.ts` |

## Access

The host keeps one policy for terminals and dev servers in `codebot-remote-tools-policy-v1.json`:
`owner` (default), `admins` or `members`. One policy is sufficient, because the start of a dev server also
runs a command. A damaged file gives `owner`. Only the app on the host itself can change the policy.

- The host checks the policy for each request. A refused request gets 403 and ends all terminals of the
  member.
- A terminal belongs to one member and one device session. For another member or device it does not
  exist (404).
- The host ends the terminals when a member is removed or disabled, gets a role without access, or when
  the device session ends. It also checks every 5 seconds, so a waiting read ends too.
- The folder lock does not apply to a terminal, as on the local computer. A dev server that an agent
  started keeps its folder lock when a person restarts it.
- The activity log of the server records `terminal-opened` and `terminal-closed` with the member. It
  has no command and no output.

A client without the capability gets 400. A client shows the terminal and the dev servers only for a
host with the capability. A member who is not the owner sees them only after the host accepted a `list`
request.

## Terminals (`remote-terminals-v1`)

All routes are POST.

| Route | Request | Answer |
| --- | --- | --- |
| `/v1/terminals/open` | `key`, `cwd` (or null), `cols`, `rows` | `id`, `shell`, `cwd`, `startedAt`, `running` |
| `/v1/terminals/list` | empty | `terminals` of this device session |
| `/v1/terminals/output` | `id`, `after`, `waitMs` | `data`, `from`, `next`, `inputSequence`, `running`, `exitCode` |
| `/v1/terminals/input` | `id`, `sequence`, `data` | `sequence` |
| `/v1/terminals/resize` | `id`, `cols`, `rows` | empty |
| `/v1/terminals/close` | `id` | empty |

- **Open.** The client makes `key`. A repeated request with the same key gets the same terminal, so a lost
  answer does not open a second one.
- **Output.** `after` is the position up to which the client has the output, 0 at the start. The answer
  waits up to `waitMs` (at most 10 seconds) for new output. The next request uses `next`. After a break the
  client sends the same `after` again and gets the missed output. When `from` is more than `after`, the host
  dropped output: the client shows a note.
- **Input.** `sequence` starts at 1 and increases by 1. The host does not write a sequence again that it
  has. A sequence that skips a number gets 409. `inputSequence` gives a new client the last sequence.
- **End.** `running` is false only in the answer with the last output.

Limits: 8 running terminals for each member, 16 for each host, 1 MB of kept output for each terminal, and
32,768 characters for each input. While a client reads, the program waits when 256 KB are not read. Without a
reader, the program continues and the oldest output is dropped. A terminal without a reader ends after
30 minutes. An ended terminal stays for 5 minutes, so that the client can read the last output.

`openRemoteTerminal` in `@codebot/team-client/remote-terminal` does the positions, the sequences and the
new tries. Use it in each client.

A program that ignores the hang-up signal (for example `nohup`) continues after its terminal ends, as in
each terminal.

## Dev servers (`remote-dev-servers-v1`)

All routes are POST under `/v1/dev-servers/`: `list`, `start`, `stop`, `restart`, `remove`, `logs`,
`set-path`, `open`, `scripts` and `scripts/save`. They use the same service as the dev servers of the local
app. There are no events: a client reads the list and the output again while it shows them.

`open` (`id`, `port`, optional `agentId` and `threadId`) shows the page of a dev server in the
[browser of the host](browser.md), and returns `tabId`. The client shows that tab with the browser view that
it already has.

- The host makes the address: `http://localhost:<port>` and the saved path of the dev server. It never
  takes an address from the client.
- The port must be in the `ports` of that dev server at this time (else 400).
- The owner of the tab follows the rules of `/v1/browser/open`.
- A tab with the same page and the same owner is used again.
