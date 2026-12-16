### Added

- Remote desktop: when the other Mac shows its lock screen, the viewer says "The screen on <name> is
  locked" and shows the screen again by itself when someone unlocks it. CodeBot does not unlock it.

### Changed

- Remote desktop: mouse and keyboard input now use their own connection lane, so a large video frame
  does not delay it. Against a computer with an older app, input uses the old lane.
