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
- One chat message with damaged data no longer stops all agents at the start of CodeBot. The chat shows a
  short line in the place of the message, the data stays as it is, and everything else works. The same is true
  for the data of an agent, a group chat, a direct message, a routine, a workflow schedule or the queue.
- A message whose text an older version cut in the middle of an emoji shows again.
- The first message of a new agent no longer stays marked as running after its answer.
