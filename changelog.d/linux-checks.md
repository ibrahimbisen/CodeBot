### Fixed

- On a Linux computer without a graphics card, CodeBot uses much less of the processor. Working dots, spinners and
  background blur now stop when nobody uses the window. Before, they could keep all processor cores busy.
- On such a computer, the agent dock and the Dynamic Island also stay still and use less of the processor.
- CodeBot on a Linux server that starts without a sign-in starts again after an update or a restart. Before, it
  stayed off until the next restart of the computer.
- A frozen CodeBot window on Linux starts again by itself. Before, it stayed frozen.
- A web server that an agent started on Linux keeps running when the agent is idle, also when the program `lsof` is
  not installed.
- The file list on Linux keeps up with changes when many folders are open. Before, CodeBot could use up the file
  watchers of the computer, and dev servers then failed to start.
- CodeBot from the `.deb` package on Linux can install updates. Before, the download was the wrong file type and the
  installation failed.
- CodeBot on Linux gives memory that it no longer uses back to the computer when no agent works.
- When Routines are off, agents no longer look for routine tools that they do not have. They tell you where to turn
  Routines on.
