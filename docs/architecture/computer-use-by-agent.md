# Use of each computer by agent

My computers divides the CPU and the memory of each online computer into parts that make 100%: each agent, CodeBot, the
rest of the computer, and the part that is not used. "Show what uses each computer" in Settings > App behavior turns it
off. The choice is per app, and it is on at first.

## Who measures, and when

The host measures only when an app asks. The page asks every 5 seconds while it is open, the window is visible and the
setting is on. There is no timer on the host. Answers younger than 2 seconds are used again, so ten open pages cost the
same as one. After 30 seconds without a question, the host takes a new first read and waits 1 second.

One sample reads all processes one time (`crates/os/src/process_use.rs`):

| System | Source | Starts a program |
| --- | --- | --- |
| macOS | `proc_pid_rusage` and `proc_pidinfo` | Only `vm_stat`, for the free memory, as the present memory bar does |
| Linux | `/proc/<pid>/stat` and `/proc/<pid>/statm` | No |
| Windows | `sysinfo` (`GetProcessTimes`) | No |

## Whose process it is

`crates/core/src/computer_usage/owners.rs` gives each process one owner, with the parts of
[Memory use](memory-use.md) as its base:

- An agent owns its provider process, its dev servers and all their child processes.
- A process whose parent ended stays with its agent. A process that lost its parent before the first sample is found by
  the mark `CODEBOT_AGENT_PROCESS=1` and by its folder in the workspace of the agent. The host asks this one time for
  each process.
- One provider process can serve more than one agent (Codex, ACP). Its commands go to the agent whose workspace is their
  folder. The process itself, and commands in another folder, are "Shared by" these agents.
- All other processes of the app are CodeBot. The other processes are the rest of the computer.

## The numbers

`crates/core/src/computer_usage/divide.rs` calculates them.

- CPU: the processor time between two samples, divided by the time and by all cores. One full core of eight is 12.5%.
- A child that ended between two samples counts through the child time of its parent, minus the time that was counted
  before. Windows has no child time: there, a program that starts and ends between two samples is in the rest.
- Memory: the physical footprint on macOS, resident minus shared memory on Linux, and the smaller of the working set and
  the private memory on Windows. When the sizes of all processes are more than the used memory (macOS counts compressed
  memory at its full size), all sizes become smaller by the same factor.
- The rest is the used share minus the known parts. Processes that the system does not let the app read are in it.
- Each part is smoothed with a moving average of 6 seconds. All parts get the same weight, so they stay 100%.
- A computer with a CPU or memory limit (cgroup v2) shows the share of its limit, and no program names.

The graphics chip is not divided. macOS and Linux do not give its use for each process at low cost.

## Who sees what

The host decides (`crates/host/src/api_routes/machine_usage.rs`), before it answers `POST /v1/host/machine/usage`
(`machine-usage-v1`, protocol 10):

| Person | Agents | Names of the largest programs |
| --- | --- | --- |
| Owner, admin | All, by name | Up to three |
| Member | By name, only agents that this member can see in full. The others are one part, "Other agents" | None |
| Guest of a chat | The route is closed | None |

A part that agents share has names only when the member can see all of them. The answer has no path, command, process
number or picture address. A host without the capability gets no request, and its row stays as before.
