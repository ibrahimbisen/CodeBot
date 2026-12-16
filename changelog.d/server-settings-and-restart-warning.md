### Fixed

- The server setting "Response style" now changes how agents write. Before, the saved value had no effect.
- "Compact before the cache expires" now works. An idle conversation compacts its context before the prompt cache ends.
- CodeBot now warns before an update restart when a remote desktop, a browser view or a file transfer is running. Before,
  only agent work was counted.
- Restarting CodeBot on another computer from My computers now refuses the first request when work runs there, and names
  the work. Restart again within 2 minutes to restart anyway.
- The logo of your server shows again, and members of your team get the agent access that you gave them.
- My computers no longer shows old CPU and memory numbers for a computer that does not answer. After 3 failed readings in
  a row (about 15 seconds) the row says that the reading failed.
