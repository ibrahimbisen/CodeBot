### Fixed

- `/clear` (and `/new`, `/reset`) in the side dock chat, in a thread or from the phone now clears the
  context of that chat or thread. The chat shows a "New chat started" line, the old messages stay above
  it, and the next message starts a new session. Before, CodeBot sent `/clear` to the agent as a
  message, and the thread failed with "ended the turn with no answer". A joined server must also be on
  the new version.
- When a slash command shows no result, the error now names the command and says that CodeBot cannot
  show its output, instead of "ended the turn with no answer".
