### Added

- The Mac app keeps its WebRTC sessions with your servers between runs, as the old app did, so it connects again
  faster after a restart. Settings turns this off, and a sign-out removes them.
- The Mac app writes the steps of each WebRTC connect to the diagnostics trace.
- The local server in the Mac app shows its member limit from your account.

### Fixed

- On a server of your account that the Mac app joined over WebRTC, the member list, roles and invitations now come
  from the account service, as in the old app. Before, the Mac app asked the host's own Team API.
