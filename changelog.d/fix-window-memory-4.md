### Fixed

- A hidden or minimized CodeBot window now really loads again when it uses much memory. Before, this protection did
  nothing on the Mac: the window could not measure its memory, and the app did not have the last step connected.
- When agents work for many hours, a hidden window that uses 3 GB or more also loads again. The agents do not stop. The
  chat, its position and the text that you did not send yet stay.
