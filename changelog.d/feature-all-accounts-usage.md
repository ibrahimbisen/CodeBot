### Added

- The Usage page can list every provider account on every server: who is signed in, how much of each limit is used,
  when it resets and how old the reading is. Turn it on in Settings > App behavior > "Show all accounts on all
  servers". An account on two servers counts once. Members see only their own accounts.
- Claude usage shows a separate weekly bar for Fable when Claude reports one.

### Fixed

- An added account no longer disappears from the usage lists while CodeBot checks it or when its usage cannot be read.
- Reading the usage of an added account could stop the provider service. CodeBot now always finishes the read.
- When you add an account and the browser signs in to an account that you already have, the message now says why nothing
  was added, and what to do.
