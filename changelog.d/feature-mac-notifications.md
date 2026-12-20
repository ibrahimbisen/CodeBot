### Added

- The Mac app shows a notification when a person writes in a group chat or sends you a direct message. Before, only
  agents made a notification on the Mac, and a message of a person came only to the phone. It works for your own
  chats, for a joined server and for a chat that you are invited to. A click opens the chat. A muted chat, a muted
  server, "Desktop notifications" off, your own message and a message that you read in the open chat stay silent.
  With "Show message preview" off, the text is hidden. Many fast messages of one chat make one more notification.
- Settings > Notifications says when macOS blocks the notifications of CodeBot, with a button to the system
  settings. "Send test" then says that macOS blocks it.

### Fixed

- On a Mac, the test notification and the first-use notification use the same macOS permission as all other
  notifications. Before, the test could appear while macOS blocked the real ones. The first notification is no
  longer lost while macOS asks for the permission.
