### Added

- The background work popup (the blue robot number next to a chat) shows subagents as a tree. A subagent that
  started helpers has an arrow that folds them in or out, to any depth, and a folded row says how many helpers it
  has. A branch that works starts open and a finished one starts folded. Each row shows the state, the name, the
  time, the model and what it does now. Click a row for its task, who started it and its newest steps.
- "Open transcript" shows everything that one Claude subagent did, while it works and after it ends. If only a part is
  saved, the view says so.
- "Stop agent" stops one Claude or Codex subagent, and the helpers that it started, and not the main agent or the other
  subagents. It shows only while the agent works. A joined server does not have these two buttons yet.

### Changed

- The counts of running subagents (the blue number, the island and the Live Activity on the iPhone) now include the
  helpers that a Claude subagent started.
