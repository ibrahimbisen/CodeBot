# Restart after a crash or freeze

macOS desktop app only. Code: `crates/restart-guard`, `features/restart_guard.rs` in the shell and
`restart_resume.rs` in the agent host.

## Watcher

- The app starts its own program with `--codebot-restart-watcher <data folder>`. It is a separate
  process in its own process group. There is one for each data folder (`restart-guard/watcher.lock`).
- The sign of life comes from the agent host tick. It needs the async runtime and the agent thread.
- Only a missing sign of life counts, not the process state. A frozen app restarts after 30 minutes
  of awake time. An app that is gone without a quit restarts after 1 minute.
- A quit, an update and a shutdown of the computer do not cause a restart.
- While the data folder takes no new file (a full disk), a missing sign of life does not count.
- The update check for other copies of the app does not count the watcher.
- At most 3 restarts in 2 hours.
- The watcher ends only processes that it saw come from the app (process number and start time).

## Messages to the agents

- `restart-guard/working.json` lists the agents that work. It is written while the app runs.
- After an unclean end, each of these agents gets one message. The sender is the agent itself, so
  the message is never an approval. The chat shows it as a CodeBot line.
- Agents start 2 at a time, and only while the free memory is above the limit of the memory hold.
- An end that is older than 24 hours is only shown.

## Test

`scripts/restart-after-freeze-e2e.ts` runs a hidden app with its own data folder. Set
`CODEBOT_E2E_SHELL_BIN` to a debug build of `codebot-tauri-shell`. A debug build turns the feature on
only with `CODEBOT_SHELL_TEST_RESTART=tick,frozen,crash,soft` (seconds).
