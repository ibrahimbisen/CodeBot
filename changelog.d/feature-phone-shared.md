### Fixed

- When two thread messages or new threads fail to send, a second try of each one does not send it twice. Before, CodeBot
  remembered only the last one that failed.
