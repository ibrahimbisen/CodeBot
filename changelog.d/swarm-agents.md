### Fixed

- When you save or remove one provider key, all other saved keys stay. When CodeBot cannot read the key file, it does
  not change the file and tells you which file it is.
- A provider answers again after a message that was stopped during its start. Before, the chats of that provider could
  stay without an answer until a restart of CodeBot.
- A problem in one Claude chat no longer stops the other Claude chats.
- "Go back to here" and Undo keep the messages in the queue, and each one goes to the agent once.
- After a crash, each chat whose work stopped says so. CodeBot does not start work again that you stopped.
- A group chat goes on when an agent gives no answer to a correction.
- The result of work in a group chat, a routine and a message from another computer no longer get lost when one save
  fails. CodeBot tries again and sends each one once.
- The end of an agent program shows the real cause and its last output.
- A chat no longer stays busy when its agent program ends while a turn starts.
- A Claude chat goes on after its new settings could not start once, and a cut connection shows as an error.
- A provider account shows its correct state after you sign out, connect it again or stop a sign-in.
- When CodeBot cannot remove a custom provider, the agents that use it keep their model.
- Web search and live voice follow the sharing rules of the computer. An agent of a member uses the member's own
  ChatGPT account, also when the agent itself runs on Claude.
- When CodeBot cannot read the file with the owners of the provider accounts, it does not use the added accounts and
  tells you what to do.
- In a Strict project that uses containers, a new chat no longer stops the work of another agent of the project.
- Pi can use its own sign-in in a Strict project, and it can renew this sign-in in a Normal project too.
- Older turns of a Claude chat show again when a later message has a cut emoji.
- A question of a Muse agent stays open for a late answer.
- When a phone sends `/clear` or `/compact` again because it got no answer, the command runs only once.
- The late end of the program of a closed chat no longer stops the other chats of that provider. When a chat cannot open
  because an agent program ended, the error says how it ended and shows its last output.
- A message right after an agent program crashed starts the program again, and does not show an error.
- "Go back to here" uses the present state of a message, also right after its turn started.
- "Go back to here" always stops the running work first, also right after the message was sent.
