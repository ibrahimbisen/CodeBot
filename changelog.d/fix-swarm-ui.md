### Changed

- When a message is not sent, the messages after it in that chat still wait, so that the agent gets them in order. Now
  each of them says so: "Not sent yet. It waits until you retry, edit or dismiss the message above." You can also edit
  or dismiss a message that waits.
- The project settings, the project scripts and the Claude Code settings now ask before they discard text that is not
  saved. Your text also stays when you change the tab in the project settings, or leave the Claude Code page and
  come back.
- After you make an invite, the role of the next invite is "Member" again when you open the server settings or change
  the server.

### Fixed

- Text that you typed in a file in the project view stays when you open another project or page and come back. When you
  close a file with changes that are not saved, CodeBot asks first. Before, the text was gone.
- Cmd+S or Ctrl+S saves the file that you type in. Before, with two files open, it saved the file that you opened last.
- Text that you type while a changed file loads again is no longer replaced.
- A file that you attach goes to its own chat or thread also when you open another chat, page or server before the
  upload ends. Before, the file was lost, or the chat stayed blocked.
- A channel message that was delivered no longer shows as "Not sent" after you change the server.
- An old sent message no longer shows again below the newer messages.
- A task that you write on the Tasks page, and text in the side dock, stay when you leave the page or change the
  server. A dictation that ends after you leave goes into the same text field.
- An open thread shows the complete reply after the connection to another computer comes back, and "Go to latest" no
  longer stays stuck.
- A deleted thread no longer shows an error after you change the server.
- When a `/goal` or `/scripts` command fails, its text goes back to its own chat and does not replace other text.
- "Send now" stops the running reply also when you change the server at once.
- The file list keeps its open folders when one refresh fails, shows new files that come during a refresh, and no longer
  shows files twice after a double click on "Show more". "Retry" on a folder now reads it again.
- When a Claude Code hook cannot move to another settings file, the hook stays where it was. A save also keeps a linked
  settings file and its permissions.
- A project script with only a name or only a command shows an error. Before, the script was removed.
- The roles and the guests of a server are up to date after you remove a member. The role settings keep the access
  levels of all agents when the list of agents is not ready. A server must be on the new version for this.
- Enter in the rename field of the file list no longer ends a word that an input method still writes.
