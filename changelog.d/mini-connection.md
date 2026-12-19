### Fixed

- A server stays open when one of its answers cannot be read. Before, one such answer (for example in the usage check
  every 5 minutes) ended the connection, and the server stayed closed until you pressed Try again.
- A server that stopped because of bad data is tried again when you open it, and a gap in its events makes a new
  connection.
- The log names the request of another computer that failed, without names or contents.
