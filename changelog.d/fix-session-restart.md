### Fixed

- A Claude chat keeps its background subagents and commands when only its instructions, tools or
  program version change. The new settings apply when the background work ends. Before, a new
  message could stop that work with no notice.
- When CodeBot must still restart a Claude chat, for example after a change of account, the chat
  shows one line that names the background work that stopped. The agent gets the same names at its
  next turn and can continue the stopped subagents by their ID.
