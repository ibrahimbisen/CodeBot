### Fixed

- A file chip with a relative path in an agent reply, such as `Pyrolysis/index.html`, opens again. The app finds the
  file in the folder that the reply names, also when the reply names it without backticks, and it does not write a
  folder name twice. When the file is not there, a "File not found" message shows.
