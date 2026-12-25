### Fixed

- An open chat keeps its old messages also when its messages are very long, when an old message to another
  agent still waits for its answer, and when the connection to a joined computer comes back. Before, some of
  them left the window until you opened the chat again.
- When a file is moved or deleted before CodeBot can attach it, the chat says that the file is no longer
  available. Before, it showed a technical text.
- Gemini: when Gemini answers a message without CodeBot's tools, the chat says so, and your next message opens
  the chat again with the tools. Before, the agent could not use the browser or reach its teammates, and
  nothing said why.
- Gemini: when a chat opens without its models, CodeBot starts Gemini one more time before it shows an error.
- Gemini: the files of the sessions that CodeBot opens for itself, such as for the list of models, no longer
  stay on your disk.
