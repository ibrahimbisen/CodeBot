### Changed

- Use much less data for servers that you connect to. CodeBot now sends only the new messages of a chat
  and the agents that changed, not the last 100 messages and the full agent list each time. Update CodeBot
  on the server and on your computer to get this.
- Send the token count of a running agent at most every 5 seconds, so a busy server uses less data.
- Check an open Live Page every 20 seconds while its window is hidden, and at once when you show it again.
- Stop the small background checks of the window while it is hidden.
- Check the ports of a quiet dev server once a minute, not every 5 seconds.

### Fixed

- Show the steps of a subagent also when the computer answers slowly. Before, each new request could
  discard the answer of the one before it.
- Do not mark an agent for growing memory while its background work or its dev server uses the memory.
- Disconnect a client that does not read its events before the memory of the server grows. It connects
  again and gets the current state.
