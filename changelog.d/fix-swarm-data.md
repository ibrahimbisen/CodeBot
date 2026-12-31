### Changed

- Before an update changes the database, CodeBot makes a safety copy and now also reads the copy to check it. The copy
  has the name `codebot.db.before-update-<version>`. CodeBot keeps the two newest copies with this name. It does not
  touch the older `codebot.db.pre-rust-…` copies.
- When the copy or the check of the database takes more than a second, CodeBot shows the "Updating your data" window.
- An agent can no longer make an advanced schedule with a step of more than 59 minutes or 23 hours. Before, "every 90
  minutes" ran every hour. CodeBot now tells the agent to use an interval. Routines that you have do not change.

### Fixed

- When the disk has too little space for the safety copy before an update, CodeBot tells you how much space it needs and
  names the older copies of your data with their size.
  Before, an incomplete copy could stay and count as a good one.
- CodeBot closes its database when you quit, so the next start does not have to check the full database again.
- Chat history that was imported from Claude and Codex uses less space in the database. The messages in your chats do
  not change.
- One internal error can no longer undo the messages that you send after it.
- When a settings file cannot be read, the next change no longer replaces it. CodeBot reads the file again first, and
  keeps a damaged file as a copy with `.corrupt-` in its name. This applies to the look of the app, the owners and the
  access of MCP servers, the people who left a server, and the values of live pages.
- Changes in a live page that did not reach the server stay on this computer when you close the page or sign out.
  CodeBot adds them to the page when you open it again. Newer text on the server stays. If some of your changes do not
  fit, they stay on this computer and the page tells you.
- The export and the import of agents and channels tell you when files, messages or parts of chats could not
  be copied.
- The files of a deleted message no longer leave empty folders, and the rest of a send that stopped is removed after a
  day.
- With a large database, the deletion of an agent no longer reads the full history.
- A file that you save in the file explorer is safe on the disk before it replaces the old one.
