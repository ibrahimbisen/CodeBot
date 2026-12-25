### Fixed

- On Linux with the AppImage, Python, `curl` and Git over HTTPS work for agents, in the terminal and in the other
  programs that CodeBot starts. Before, these programs got the libraries and the Python folder of the AppImage.
- On Linux with the AppImage, sounds (MP3, WAV, FLAC, Opus) and WebM videos play in a chat. MP4 videos play only with
  the `.deb`, when the system has a decoder for them (on Ubuntu, the package `gstreamer1.0-libav`).
