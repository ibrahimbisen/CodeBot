### Fixed

- A person that an Admin removes from another computer loses the shared projects for good. Before, the old project
  access came back when the person joined again. The computer of the owner now cleans up at its next sync, after it
  was offline, and at its start. The routines, the MCP servers and the running work of that person stop too.
- Server settings > Members > Remove now also ends the chat guest access of the same person. The confirmation says
  what ends. On the computer of the owner, you can keep the person as a guest in the chat.
- A Member cannot add an MCP server with an address on the computer of the owner or on a private network. Before, a
  Member could save an address such as `http://localhost:3000`.
- A Member no longer sees the email addresses of other people, the storage totals of the server, and the usage
  limits of the owner. Admins still see them.
- A removed person reads "You do not have access to this on the server" and what to do. Before, the text was "The
  account cannot perform this remote operation."
- Server settings > Members shows the correct lifetime of invitations (30 days for a person, 7 days for a
  single-use link). The "0 pending" count, the wrong member limit before the first sync, and the "Company sign-in"
  error on an account service without that function are gone. A removed person is no longer in "Invitations in the
  app" as accepted.

### Added

- A member sees a notice in the chat when a message waits: the reason (for example, the owner is using the
  computer), when the agent starts, and where the owner can change the rule.
- A member without an AI account on the server sees this in the chat before the first message, with a button to
  sign in.
- After you accept an invitation, the first screen says whose server it is, your role, and what you can do. When
  two servers have the same name, the server list shows the owner next to the name.
