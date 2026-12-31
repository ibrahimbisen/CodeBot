### Added

- Open a terminal on a joined server, with the same terminal panel as for this computer. It stays open
  when the connection stops for a short time, and shows the missed output after that. A program that
  runs in it can continue for up to 24 hours without a connection.
- Start, stop and restart the dev servers of a joined server, read their output, and open their pages
  in the browser panel. No open port is necessary.
- Choose on the server who can use its terminal and dev servers, in the Remote desktop settings. The
  default is only the owner, and you can also let the admins use them. The activity log shows when a
  person opens or closes a terminal, starts a dev server, or changes the scripts of a project.
- A restart that waits until CodeBot is idle also waits for a command in a terminal that another device
  opened (Mac and Linux).
