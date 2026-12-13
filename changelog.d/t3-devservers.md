### Added

- Dev servers. Agents can start a dev server, such as `npm run dev`, `bun dev` or `vite`, that keeps running in the background after their turn. A bar under the chat shows each dev server of the folder with its status and one Open button for each port it listens on. Click a server to see its live output, and restart, stop or remove it. Dev servers stop when their project is removed or archived, and when the app quits.
- Project scripts. Save named scripts, such as Setup, Dev, Test and Build, for a project folder (in `.codebot/actions.json`) and run them with one click in a terminal tab or as a dev server. A Setup script can run when a new project chat starts (off by default). Agents can read and run the scripts too.
