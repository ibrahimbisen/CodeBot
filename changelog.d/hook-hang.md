### Changed

- While the computer is almost out of memory (less than 8% free), a new command or subagent of a Claude agent waits up to
  30 seconds and is then refused with the reason. Commands that run are not stopped. After 10 minutes of low memory,
  commands start again.

### Fixed

- A slow check of a tool of another server no longer holds back the other commands of a Claude chat and of its subagents.
- The log now says why a Claude process ends and how much background work ends with it.
- The log says when the whole app did not run for a time. A notification that hangs does not stop the watch of the app.
- With many subagents, the app does much less work: their new steps reach the chat at most once each second.
- The app no longer reads a whole subagent transcript again and again when its model has no effort setting.
- A project on another disk no longer makes the app write the whole Git index again for each checkpoint.
- A check of the Claude or ChatGPT account that fails or is unclear no longer stops the chats and their subagents. A
  sign-out stops them only when a second check, 3 seconds later, also finds it.
