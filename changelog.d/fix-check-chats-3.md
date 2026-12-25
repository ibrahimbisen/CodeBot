### Fixed

- When a file is moved or deleted before CodeBot can attach it, the chat says that the file is no longer
  available. Before, it showed a technical text.
- Gemini: when Gemini answers a message without CodeBot's tools, the chat says so, and your next message opens
  the chat again with the tools. Before, the agent could not use the browser or reach its teammates, and
  nothing said why.
- Gemini: when a chat opens without its models, CodeBot starts Gemini one more time before it shows an error.
- Gemini: the files of the sessions that CodeBot opens for itself, such as for the list of models, no longer
  stay on your disk.
- A chat that opens at its line NEW follows the newest message again. Before, a short chat stayed at the line
  when more messages came: in a group chat where no agent worked, and in each chat while CodeBot was in the
  background.
