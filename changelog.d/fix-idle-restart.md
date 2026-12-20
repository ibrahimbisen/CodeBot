### Fixed

- An automatic update, a restart when idle and a restart that an owner or admin asks for from another computer now
  wait while a chat or task has background work: background subagents, background commands and waits that wake the
  agent. Before, only a running turn held the restart, so an update could cut off the background subagents of a chat
  whose turn had ended. The quit question counts this work too.
- The notice of a scheduled update restart says what the restart waits for. To restart at once, use the restart
  button in Settings > Updates.
- The provider CLI of an agent's own account is no longer stopped as idle while it has background work.
