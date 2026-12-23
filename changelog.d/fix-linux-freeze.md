### Fixed

- Linux: CodeBot no longer stays on the start animation when the password store of the system does
  not answer, as in some remote desktop sessions. It asks the password store of your user session
  instead, and if none answers, the sign-in screen says so.
- Linux: CodeBot no longer keeps two processor cores busy while it does nothing.
- Linux: on a computer without graphics acceleration, the start shows a small loading animation in
  place of the pile of agents.
- Linux: the Dynamic Island no longer has a pale or black rectangle around it. Without a
  compositing window manager, the Dynamic Island is off.
