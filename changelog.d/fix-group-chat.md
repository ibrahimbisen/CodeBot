### Added

- Search in a group chat now finds each message of the chat, also the ones that are not loaded yet. An invited person
  finds only the messages that they can read: with "They can read earlier messages" off, nothing from before they joined.
- An invited person can stop an agent that works on their own question. The Stop button shows only for that question,
  and the computer of the chat refuses a stop of the question of another person.
- An invited person can delete their own messages in a group chat. The computer of the chat refuses the messages of
  other people and the messages from before the person joined.

### Fixed

- The top line of an invited chat named the host two times ("Hosted by Ada · Ada"), or named the host "Team member".
  The app did not ask for the list of people again after one failed request, so it did not know which person is the
  host.
- Error texts in group chats say what happened and what to do. Examples: a message that is too long, a chat that is
  not connected, and the marks "Has not confirmed this email yet." and "Not allowed on your CodeBot yet." in Add people.
- The top line of an invited chat still named the host two times. The app took the list of people from the account,
  and the account uses other ids than the chat. An invited chat now takes the list from the computer of the chat.
- A group chat message that was not sent is not lost. It shows as "Not sent" with a Retry button, a retry makes no
  second message, and after you close and open the app the text is in the message box of that chat.
- A message that another person deletes now leaves your screen also when it is older than the newest messages.
