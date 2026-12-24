### Fixed

- Stop the program of a Claude chat that had no work for 15 minutes. Before, each chat that you used kept its program and
  several hundred MB of memory. The next message starts it again. A chat with a background command, a
  subagent or a server keeps running.

### Added

- Show a message when your computer is almost out of memory, with the program that uses the most memory.
