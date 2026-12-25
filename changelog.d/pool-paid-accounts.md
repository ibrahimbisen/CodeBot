### Changed

- Agents never change to an API key that you pay for by use, unless you add it to the account pool. This is
  about an own sign-in that is a key, such as Codex with an OpenAI key or Claude Code with a key in its
  settings. When you add it, CodeBot asks first and says that each request costs money. When the other
  accounts are used up, the chat tells you that the key is not in the pool.
- An account pool from an older version keeps such a key only when you put it at its place in the order
  yourself.

### Fixed

- The settings of a joined computer show the order of its account pool, and ask which account comes first
  after you add one. Before, both were missing there.
- Claude: the note that Claude Code bills an API key and not your plan comes for a key in the settings of
  Claude Code. Before, it came for the key that you saved in CodeBot.
- Cursor: a second account no longer turns on an account pool that can use only the first one.
