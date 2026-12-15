### Fixed

- When macOS blocks the folder of an agent (privacy settings, for example a cloud folder in
  `~/Library/CloudStorage`), the chat no longer stops with "Claude Code process exited with code 1" and no longer
  continues the same answer again and again. CodeBot checks the folder before it starts the agent. The chat names the
  folder and shows "Open Privacy settings" and "Try again". At the start, a banner names a blocked folder.
- macOS can now ask for access to the Desktop, Documents and Downloads folders, removable and network drives, and
  cloud folders, instead of refusing it without a question.
