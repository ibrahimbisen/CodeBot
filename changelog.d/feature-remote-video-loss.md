### Changed

- Remote control: a lost network packet no longer stops the picture. The video now goes on its own lane of the
  same encrypted connection. The viewer asks for a lost part again, or repairs it, in some milliseconds. On a slow
  or bad connection the host now waits with the next picture instead of a jump and a new full picture. The two
  computers must be on this version. With an older computer, and in the browser, the video goes the old way.
