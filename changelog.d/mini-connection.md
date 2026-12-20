### Fixed

- A server stays open when one of its answers cannot be read. Before, one such answer (for example in the usage check
  every 5 minutes) ended the connection, and the server stayed closed until you pressed Try again.
- A server that stopped because of bad data is tried again when you open it, and a gap in its events makes a new
  connection.
- The log names the request of another computer that failed, without names or contents.
- The phone and the web client stay connected when one answer or one event cannot be read, when a large message pauses
  for more than 30 seconds, when the network changes, and when the connection service does not see the host for a moment.
- The Server settings of a joined computer open without the red bar "Server settings unavailable. Could not connect."
  The app asked for the identity of the computer at an address that only works for old connections. When one part of the
  settings cannot load, the other parts now show.
