### Added

- Remote desktop: the viewer draws the mouse pointer itself, so the pointer moves with no delay. It
  has the shape that the other computer shows (arrow, hand, text, resize, a program's own picture).
  When a program or another person moves the pointer on the other computer, the viewer shows that
  pointer too. Before, the pointer was part of the video and moved late.
- Remote desktop: a relative mouse mode for programs that lock the pointer. Choose "Relative mouse"
  in the stream menu and click the screen. Press Esc to release the pointer.
- Remote desktop: a pinch on the trackpad zooms on the other computer.
- Remote desktop from a Mac to a Windows PC: Command works as Control and Option works as Alt. The
  switch "Use Mac shortcuts" in the stream menu turns this off. "Send key" in the same menu sends
  the Windows key, Delete, Insert, Print Screen and F1 to F12.
- Remote desktop: "Actual size (1:1)" in the stream menu shows each pixel of the other screen on one
  pixel of your screen, so thin lines stay sharp.
- Remote desktop to a Mac: the back and forward buttons of the mouse work.

### Changed

- Remote desktop: a mouse move goes to the other computer at once. Before, it waited for the next
  frame of the viewer, up to 17 ms.
- Remote desktop to a Mac: a picture that stands still becomes sharp after a quarter of a second.
  Before, it kept the quality of the last frame of a movement.

### Fixed

- Remote desktop: a second mouse button that you press during a drag now reaches the other computer,
  for example the left and the right button together.
- Remote desktop: a mouse button no longer stays down on the other computer when the viewer loses
  the focus or the press is cancelled.
- Remote desktop to a Mac: a double click is a double click on the other computer, and a slow
  trackpad scroll no longer loses its small steps.
- Remote desktop from a Mac: Option with E, U, I or N now reaches a Windows PC as Alt with that key.
  **Update the computer that shares its screen and the computer that views it to get these changes.**
