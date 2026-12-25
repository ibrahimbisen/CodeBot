### Fixed

- A long chat that stays open releases its old messages, also while the agent works. Before, the window kept each
  message until you opened another chat. The old messages come back when you scroll up.
- A hidden window that uses 3 GB or more is loaded again to free its memory also when agents work. The agents
  continue. A draft, an open dialog, or a call still stops this.
- The memory of the window in the health log counts only the pages of this app, not the pages of test copies.
