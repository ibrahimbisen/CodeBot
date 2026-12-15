### Added

- My computers: each computer card shows CPU, GPU (when the system gives it), memory and disk use,
  with the used and free sizes. Other computers show the same numbers as this computer.
- My computers: each card has a settings menu. You can rename the computer, allow or stop remote
  desktop on it, turn "Take over chats at usage limit" on or off, set the remote desktop stream,
  open all its settings, and remove another computer from your account (you confirm first).
- Remote desktop stream settings: quality (Auto, Low, Medium, High, Max), resolution (Auto,
  Native, 1080p, 720p) and frame rate (Auto, 30, 60 fps). Open them from the computer card or
  from the new stream button in the remote desktop bar. CodeBot keeps the choice for each
  computer, and the stream starts again with the new settings.

### Fixed

- My computers: the CPU and memory of another computer did not show after that computer or this
  app restarted. When the first protocol check of a connection failed (for example while the other
  computer was still starting), every later request of that connection asked only for the oldest
  features, so the other computer refused the reading. The app now checks again after 20 seconds.
  A reading now also stops after 15 seconds, so a lost reply does not hide the numbers for 10
  minutes, and the card says when the reading failed.
