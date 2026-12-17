# Memory use

Settings > Memory use shows what the memory (RAM) of this computer is spent on. It is local: no sample and no report
leaves the computer.

## Parts

`crates/os/src/memory.rs` lists the processes of the app. `crates/core/src/memory_usage/parts.rs` puts each process in
one part.

| Part | Processes |
| --- | --- |
| Main app and server | The app process. The server runs in it. |
| App windows | The web content processes of the app windows. |
| Graphics | The graphics process of the web views. |
| Browser | The browser that the agents use. |
| One part for each agent | Its provider process, its tools and its dev servers, as separate sizes. |
| Other agent processes | A provider process that more than one agent uses, or that has no known agent. |
| Dev servers | Dev servers without an agent. |
| Local servers | Server processes that this app started. |
| Other helpers | All other processes of the app, the network process of the web views included. |

Claude subagents run in the process of their chat. The tracker cannot show them separately. Codex and ACP providers
share one process between chats.

## Systems

| System | What the tab shows |
| --- | --- |
| macOS | Physical footprint, the same value as Activity Monitor. Web processes are found through WebKit. |
| Windows, Linux | Resident memory of the process tree. Shared memory counts more than once, and the tab says so. |
| Linux on Wayland | The idle time of the user is not known, so the app, windows, graphics and browser get no leak mark. |
| Joined servers, web client | Nothing. The tab covers this computer only. |

## Samples

- One sample each 60 seconds, plus one reading each 10 seconds while the tab is open.
- `memory-history.ndjson` in the user data folder keeps them, with mode 0600. A line has a time, part identifiers and
  sizes. Part identifiers contain agent identifiers, never names, paths or commands.
- The file keeps 1 sample a minute for 24 hours, then 1 for each 15 minutes, up to 7 days. Its limit is 2 MB.

Measured on a Mac mini with about 640 processes, 180 of them in the app (debug build, Mac under load): one sample takes
about 2 ms of processor time, 7 days of samples with 17 parts take 4.4 MB of memory and 2 MB of disk. The question to
WebKit for its process identifiers is not in this number.

## Possible leak

`crates/core/src/memory_usage/leak.rs` has two rules and their tests. The tab shows the mark when one of them is true. It is
a hint, not proof. A restart of the app starts both rules again.

**Growth while idle.** Only idle samples count:

- An agent is idle when it has no running turn.
- The app, windows, graphics and browser are idle when no turn runs and the user gave no input for 60 seconds.
- Each other part is idle when no turn runs.
- The first 5 samples after work, after the start or after a gap of more than 3 minutes do not count.

The rule adds the growth between idle samples over the last 30 and the last 240 idle samples, cuts it in 6 equal groups
and takes the median of each. All of these must be true:

1. At least 4 of the 5 steps between the groups rise by 1 MB or more, and no step falls by more than 1 MB.
2. The growth is at least 50 MB and at least 10 % of the size.
3. The part still holds at least half of the growth.

The mark goes away when the growth stops or the memory comes back.

**Growth during work.** All samples count, with or without work. The rule looks at the largest single process of the part,
so more chats, tabs or windows do not look like a leak. It takes the lowest size in each of 6 equal groups of the last 30
and the last 240 samples, because a leak does not give memory back. All of these must be true:

1. The lowest size grew by at least 512 MB and at least 50 %.
2. At least 4 of the 5 steps have 5 % or more of the growth, and no step falls by more than that.

The mark goes away when the process gives back half of the growth or ends. A main process that grows from 264 MB to 7 GB in
3 hours gets the mark after 30 minutes.

The processes that agent tools start do not count in either rule, because a build can grow for a good reason. Dev servers
count.

## Report

"Copy report" (`crates/core/src/memory_usage/report.rs`) writes sizes, process counts and leak marks. Agents appear as
"Agent 1 (claude)". It has no names, chats, paths, commands or keys.
