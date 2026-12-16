### Added

- Remote desktop: a "Show stream stats" switch in the stream settings. It shows the frame rate,
  the picture size, the data rate, the round trip time and whether the connection is direct or
  goes through a relay.

### Changed

- Remote desktop to a Mac is much faster. The Mac now sends hardware H.264 video at up to 60
  frames a second, instead of single JPEG pictures at up to 30 frames a second. The picture is
  sharper (up to 2560 pixels wide with Auto, full size with Native), and the stream changes its
  data rate to the speed of the connection. When a viewer cannot show H.264 video, the Mac sends
  JPEG pictures as before. **Update both Macs to get the faster stream.**
- Remote desktop: mouse and keyboard input no longer waits for each earlier message to be sent,
  so input does not queue up behind the picture.
- Remote desktop: the stats switch does not start the stream again. The other stream settings
  still do.
