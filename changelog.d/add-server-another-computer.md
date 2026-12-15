### Added

- Add a server > "New server on another computer". The app shows one command for a Linux computer or VPS
  (Ubuntu or Debian, x86-64, systemd). Run it there as root: it downloads the newest Linux release from GitHub,
  installs CodeBot as a server, signs it in to your account with a one-time claim (works once, for 15 minutes),
  and the new server shows in your server list with "Open server". A Mac, Windows or ARM computer cannot be
  added this way yet.
- The account server must be on the new version: it now answers `POST /v2/server-claims` and
  `POST /v2/server-claims/redeem`.
