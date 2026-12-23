### Fixed

- A CodeBot window no longer stays white when its page stops. The main window, chat windows and remote windows load their page again. When a page stops again and again, the window shows a screen with Reload
- A page that does not answer for two minutes starts again
- After the page of the host connection stops, your computer connects again by itself
- A computer that does not answer now shows as offline within 30 seconds. Before, it could stay online while no request worked
- A computer whose app stops to respond now closes its connections after two minutes, so your other devices show it as offline
- On Mac, CodeBot can now open many more files at the same time. macOS gave it room for 256, which many agents can use up
- A check before a tool call that gets no answer now ends with a clear message after one minute or less, not after ten minutes
- CodeBot now does more work at the same time inside, so one slow step does not stop all the others
- When CodeBot stops to answer, it now writes a report for the cause into its log folder

### Added

- CodeBot keeps a small health record in its log folder: open files, threads, memory and answer times, with no private data
