### Fixed

- The app window makes much less memory garbage while agents work. Before, each small step of an agent sent the
  whole chat to the window again. Now the app sends only the changes.
- A hidden window that uses 3 GB or more is loaded again to free its memory also when agents work. The agents
  continue. A draft, an open dialog, or a call still stops this.
- The memory of the window in the health log counts only the pages of this app, not the pages of test copies.
- A long chat that stays open releases its old messages when the user is at the end of the chat. The messages
  come back when the user scrolls up.
