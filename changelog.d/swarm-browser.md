### Fixed

- In the built-in browser, agents see "•••" for passwords, card numbers, security codes and one-time codes in all
  fields of a page: in page texts, page errors, script results and pictures. All other fields stay readable. An agent
  can record a tab only while no such value is in a field of the page. When a value shows during a recording, CodeBot
  deletes the recording.
- After CodeBot fills a card or a password, the next page starts a new history, so the tab does not go back to the
  filled form.
- A sign-in that takes long no longer stops the other chats. A sign-in ends when it reaches its time limit of 60
  seconds. The time to wait for other work in the tab does not count.
- CodeBot fills a login from 1Password only on the exact host that is saved in the login. An address with "www."
  and the same address without it count as one host. When a site also uses another host, add that host to the login in
  1Password.
- Agents can empty a text field.
- A private sign-in stays open when its popup closes.
- The download of the agents' browser stops with an error when no data comes for 60 seconds. Before, it could wait
  with no end.
- When you sign out of an MCP server, the sign-out stays, also when CodeBot was renewing the sign-in at that moment.
- CodeBot ends a local MCP server that no longer reads its input.
