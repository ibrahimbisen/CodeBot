### Changed

- A person who accepts an invitation to a chat comes in at once, also while an agent works. The agent goes on. Without
  "They can read earlier messages" the person sees only what comes after that moment: the answer to an earlier question
  stays hidden for them, and the chat shows "An agent is answering an earlier question." The next question to that agent
  starts with a fresh memory, so the answer cannot hold earlier messages.

### Fixed

- After a person joined a chat without the earlier messages, the agents of that chat could not answer until CodeBot
  restarted. They answer at once now.
