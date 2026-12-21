### Fixed

- An idle agent that keeps a server running is no longer unloaded after some minutes. Before, the unload stopped the
  agent's Claude Code process, and servers that the agent started in a shell command (for example `npm run dev &`)
  stopped with it. Now the agent stays loaded while it has a running dev server or a server of its own that listens on
  a port. When the servers end, the agent is unloaded after the normal idle time. The dev server list shows "keeps its
  agent loaded" next to such a server. Updates of the app are not blocked by a running server.
