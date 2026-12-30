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
