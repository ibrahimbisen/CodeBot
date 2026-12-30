### Fixed

- Windows: an update now closes CodeBot in the normal way before the installer runs. Before, the app stopped at once:
  the window place, open live pages and unsaved edits were lost, and dev servers kept running.
- Windows: you can move agents, channels, sections, servers, queued messages and accounts with the mouse again. Before,
  the pointer showed a "no" sign and the item went back.
- Windows: a terminal shows that it ended when you type `exit`. Closing a terminal that still writes does not stop the
  app on older Windows versions.
- Windows: a save now waits a moment when an antivirus or cloud program holds the file. Before, it failed at once. An
  agent whose folder is in use can be deleted again.
- Windows: stopping a dev server ends only the programs of that dev server. Before, it could end other programs.
- Windows: the Google sign-in for Antigravity no longer breaks the search path of its programs.
- Windows: the test of an MCP server ends the server when the test ends. Before, the server could keep running.
- Windows: `~` in the command of an MCP server and in the agent scan is your user folder.
- Windows and Linux: the menus say "Show in folder". Before, they said "Show in Finder".
- Windows: when the web part of the app stops or stays frozen, CodeBot now opens its windows again by itself. Agents
  keep working. Before, the window stayed dead until the computer restarted.
- Windows: Windows starts CodeBot again after a crash, unless "restart after a crash" is off.
- Windows: the low memory protection now also sees when Windows has almost no memory left to give, not only when the
  memory chips are full.
- Windows: a shutdown of the computer no longer counts as a crash of CodeBot.
- Updates: while an update waits for your agents, CodeBot downloads a newer one at most every 12 hours, not every hour.
  Required updates and "Check for updates" still take the newest one at once. The log says which agents it waits for.
- Windows: CodeBot removes the old installers that its updater left in the temporary folder.
- Windows: temporary folders of short AI answers are removed also when a program holds them for a moment.
- Windows: Python that an agent runs reads and writes text as UTF-8, unless you chose another encoding.
- When Computer Use is off for the whole server, an agent can now tell you so and say where to turn it on.
