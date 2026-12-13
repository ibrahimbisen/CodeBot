### Added

- Mac app as a server: phones and other computers can now create, copy and delete agents, change agent
  pictures, memories and routines, and use channels (with their memories, routines and pictures) on the Mac.
- Remote home stack: TURN over TLS on port 5349. Put the certificate of your TURN name in `remote/turn-tls/`,
  or set `TURN_TLS_DISABLED=true`. Signal and coturn must be started again with the new files.

### Fixed

- Mac app as a server: messages, reactions and answers from team members now show the member as the sender, not
  the owner. Reads are per member. Agent access levels are checked, and a member no longer sees agents and
  channels that they have no access to.
