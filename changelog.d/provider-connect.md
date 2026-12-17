### Fixed

- A provider that you download in CodeBot now works at once. Before, the app downloaded Claude, Codex or another
  provider, but the agents did not get the downloaded program. If the program was not also installed on the computer,
  the page showed "Claude is not downloaded" next to its version, and Connect did nothing.
- On Windows, CodeBot now finds provider programs that you installed yourself, for example with the Claude installer,
  npm or WinGet. Before, it looked for them only as on a Mac.
- On Windows, Connect opens the Claude sign-in page, and "Log in with code" shows the sign-in link.
- When a downloaded provider program is gone, for example because a security program removed it, Connect downloads it
  again first and shows the progress.
- Gemini starts with the program that CodeBot downloaded.
- On Windows, the sign-in state of a Claude that you installed with npm is read again, and agents that install with npm
  install again.
