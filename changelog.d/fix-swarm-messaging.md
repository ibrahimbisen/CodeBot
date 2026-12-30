### Changed

- The File output of a workflow keeps each result when two runs write to one folder in the same
  second. The second file gets " (2)" in its name. A full file name still replaces the old file.
- WhatsApp files download only from the servers of WhatsApp.

### Fixed

- Keep a message from Slack, Discord, Telegram or WhatsApp until its agent has it. Before, a message
  could be lost when CodeBot started, stopped or updated, or when its data was busy.
- Say in the chat when an agent could not take a message, so that you can send it again.
- Keep the saved WhatsApp messages for 90 days. Before, CodeBot deleted them after 30 days.
- Keep the messaging connections and their logins when CodeBot cannot read its data for a moment.
- Send a WhatsApp answer again when WhatsApp does not confirm it, and tell the agent when it stays
  not confirmed. Before, CodeBot counted it as sent.
- Do not reconnect WhatsApp because a confirmation waits behind other work.
- Read new WhatsApp messages while an automatic reply waits to be sent.
- Send the files of an answer also when its text could not be sent at once.
- Show an approval as answered in the chat when you answer it in CodeBot at the same moment.
- Treat "yes" or "no" on WhatsApp as a normal message when it replies to a message that asks for no
  approval. Before, it answered the newest approval request.
- Take Slack replies that also go to the channel.
- Read the newest messages of a long Slack thread. Before, an agent got the oldest ones.
- Run a failed workflow step once when you click Retry two times.
- Wait and read the answer of an agent again when a workflow cannot read it. Before, the step
  counted as done with an empty answer.
- Start the other routines when one routine has a problem.
- Accept a routine for February 29.
