### Fixed

- Repair an internal error that could occur at the start of CodeBot. After this error, the copies of the Vault
  keys for your agents did not get an update until the next change or start, and a second, incomplete host could
  stay in the app.
- Record in the log why the connection to another computer did not start.
