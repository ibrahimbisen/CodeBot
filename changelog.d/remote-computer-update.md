### Added

- My computers shows the CodeBot version of each computer ("Online · v0.80.250"). When another computer has an older
  version, its row has an Update button. Select it to download the newest release on that computer and restart
  CodeBot there. The row shows "Updating…", then "Restarting…", then the new version. Only the owner or an admin of
  that computer can do this. The other computer must have this version or later.
- The settings menu of another computer in My computers has "Restart CodeBot…".

### Changed

- When the computer that you control with remote desktop restarts CodeBot (for example to update), the remote desktop
  shows "CodeBot on <name> is restarting to update…" and connects again by itself when that computer is back. After a
  lost connection it also tries again for 2 minutes. Before, the remote desktop closed with an error.
- After an update or a restart, CodeBot starts again only after the old copy has fully stopped, and it stays awake
  while it starts. A computer with a locked screen or a sleeping display comes back and serves its team again without
  a click.
