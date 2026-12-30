### Fixed

- Account service: a new password that the administrator sets signs the account out on each device, and a deleted
  account disconnects the members of its servers at once.
- Account service: wrong passwords from another place no longer make you wait where you signed in before.
- Account service: a new `ACCOUNT_SECRET_KEY` keeps accounts with a password open, and a refused sign-up leaves no
  account behind.
- Account service: expired sessions and invitations are removed each hour, and a backup command is available for the
  administrator.
