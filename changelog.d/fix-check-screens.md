### Fixed

- The switches in Settings > Advanced and the browser switch now change what the agents can use. Before, an agent
  kept the tools of a feature that you turned off, for example the browser or Computer Use.
- Agents get the tools of a GitHub account that you connect in Settings > Connectors, and Git in their terminal
  signs in with it. Before, the connection showed as ready but no agent could use it.
- Computer Use gives its tools to the agents again, and an agent can name the macOS permission that is missing.
- The agents can use the Python and Node.js that you install in the settings of the server.
- The turn limit and the time zone of the server settings now apply to the agents.
- A model that you hide or rename in the settings is now hidden or renamed in the model picker and in the choices of
  the agents too, and the models of your own endpoints are in the picker.
- An agent in Claude gets the MCP servers of your Claude Code setup again.
- An MCP server that does not start, or that needs a new sign-in, now shows as failed with its name. Before, only the
  chat got a raw error text.
- The browser profile of an agent ("own" or a named one) works: its sign-ins and cookies are separate from the shared
  browser, and its proxy carries its pages. Before, each agent used the shared browser without the proxy.
- "Clear browser data" and the deletion of a browser profile now remove the cookies and the sign-ins.
- A proxy that does not answer or refuses the sign-in is shown in the browser profiles and in the error of the page.
- When you turn the browser off, its open tabs close at once.
- HTML pages show again: the visual replies of agents, HTML and PDF file previews, and your own HTML backdrops.
  Before, the frame stayed empty.
- A message to the bot in Telegram, Slack, Discord or WhatsApp reaches the agent again, and the answer goes back to
  the chat. Before, you could connect the app, but each message got no answer.
- Workflows can start from a message in a chat app and can send their result to a chat app again.
- "Local scripts" in the agent settings works again: a script on this computer can send a message to an agent that
  allows it.
- MCP servers that you installed from the catalog get the new version of their setup when the app starts.
- In the server settings, a click on the open section goes back to the first page of the section.
