### Fixed

- Remote desktop to a Mac: the picture no longer becomes slow and unsharp on a connection with a
  long delay (about 85 ms round trip or more). Before, the Mac sent only about 25 frames a second
  at a low data rate on such a connection. Now it sends 60 frames a second at the full data rate.
- Remote desktop to a Mac: the picture stays smooth on a slow connection. Before, at a low data
  rate the Mac sent almost only full pictures, and the stream fell to about 15 frames a second.
  **Update the Mac that shares its screen to get these two fixes.**
