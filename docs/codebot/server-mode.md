# Server mode (Phase 2, W17)

PRD items 1.6, 4.3 and 18.1 to 18.5. In Phase 2 the agent engine runs on your home server and each
computer keeps only the screen. Phase 2 is not required for the first release. This file says what
works now, how to set up the engine on a home server, and what is not proven.

## How it works

CodeBot has two parts: the engine (agents, chats, files, folder lock) and the screen. The screen talks
to the engine only through the typed API. The upstream product already lets one screen use more than
one engine: the local engine of the computer ("local") and each joined server (a remote engine behind
the Team API). Server mode uses this path and adds no second one.

- The screen calls an endpoint with a server id: `local` or the id of a joined server. The main process
  of the desktop runs the call on the local engine, or sends it to the Team API of the joined server
  (`routeToServer`, `scopedHandler`).
- The home server is a normal CodeBot engine that starts in server mode on Linux. A desktop joins it
  as a server, with an invite or the sign-in of the account service (see `account-service.md`).
- The server menu at the bottom of the icon rail (18.4, D21) selects `local` or the joined server (the home server). It sets the
  active server of the screen; the rest of the screen does not change.

## What the screen can do on a joined server

| Feature | Team API capability | Host route file | Client branch |
| --- | --- | --- | --- |
| Projects, project agents, chats, activity events | `projects-v1` | `src/main/team-api/route-projects.ts` | `src/main/ipc/project-handlers.ts` (W07) |
| File explorer: roots, list, stat, read, save, create, rename, trash, Git status, log, diff | `explorer-v1` | `route-explorer.ts` | `explorer-handlers.ts` |
| Slash commands, saved chats, resume | `slash-commands-v1` | `route-slash-commands.ts` | `slash-command-handlers.ts` |
| Reply rule and step details of a reply | `reply-rule-v1`, `turn-step-details-v1` | `route-replies.ts` | `reply-handlers.ts` |
| Live Pages of the host's Cloud Sync account (read-only: list, folders, pictures, page) | `live-pages-v1` | `crates/host/src/api_routes/live_pages.rs` | none (the phone app) |
| Velm boards of the host (read-only: state, board list, a picture of one board) | `velm-v1` | `crates/host/src/api_routes/velm.rs` | none (the phone app) |
| Voice server of the host for dictation and spoken replies of another computer | `voice-server-v1` | `crates/host/src/api_routes/voice_server.rs` | `crates/voice/src/joined.rs` |
| Terminals of the server | `remote-terminals-v1` | `crates/host/src/api_routes/remote_tools.rs` | `crates/core/src/channels/remote_tools.rs` |
| Dev servers of the server, and their pages in the browser panel | `remote-dev-servers-v1` | `crates/host/src/api_routes/remote_tools.rs` | `crates/core/src/channels/remote_tools.rs` |
| Working style | `working-style-v1` | `route-working-style.ts` | `reply-handlers.ts` |
| Agents may open threads | `agent-thread-opening-v1` | `crates/host/src/api_routes/agent_settings.rs` | `crates/core/src/prefs/remote.rs` |
| Folder lock level | `projects-v1` (access level of the project) | enforced by the engine on the server | none needed |
| Status of the engine and usage | existing `/v1/agents/status` and usage routes | existing | existing |

The new routes need an administrator of the server. A member gets 403 and a client without the
capability gets 400 with a catalog message. The contracts are in `packages/contracts/src/team-protocol/`
(`explorer-v1.ts`, `slash-commands-v1.ts`, `replies-v1.ts`).

In Settings → Voice → Voice server, a person can choose a computer in place of an address. Their recordings and the text
of the replies then go to that computer over the encrypted connection, and it calls the voice server in its own settings.
The request never has an address, a key or a model, so it cannot make the host open another device of the network. A
computer does not pass on a voice server that it uses through a third computer. The choice shows only for an online
computer that the person owns or administers and that has the capability.

Limits on a joined server:

- The side panel of an agent chat shows Explorer and Changes & Git to an owner or an admin when the server has
  `explorer-v1`. Checkpoints and the commit, push and pull request buttons stay on the computer of the engine.
- "Show in folder" is refused. The file manager of the desktop cannot show a folder of the server.
- The file tree does not update by itself (no remote watch). The screen shows the state of the last read.
- The explorer gives no preview address for images, PDF, audio and video of the server: the address
  of the preview protocol exists only on the computer that runs the engine. Text files work.
- A file read over WebRTC is limited by the frame budget of the Team API. Large text files need HTTPS.
- Slash command changes (`slash-commands:changed`) come only from the local engine. On a server the
  list loads again when the chat changes.
- The local model servers in the status bar are entries of the computer of the screen, not of the
  home server. This is on purpose: a model server (Ollama, a DGX) is reached from the screen computer.
- The folder picker of "New project" opens the folder dialog of the desktop. On a joined server the
  main folder is a path on the server: type it, or use the explorer of the server.

## Home server engine setup (18.1)

The engine on the server is the Linux build of CodeBot (AppImage) in server mode. There are two ways.
The current Linux app has no server mode: the last release that has it is 0.80.327 (Electron, x86_64).

### A. Linux install (systemd)

1. Build or download the Linux release and put it in your update folder (see `updates.md`): the files
   `latest-linux.yml` or `latest-linux-arm64.yml` and `CodeBot-<version>-x86_64.AppImage` or
   `-arm64.AppImage`. An AppImage can only be built on Linux (electron-builder).
2. On the server (Ubuntu 24.04 or newer, systemd, apt):
   `sudo bash install-server.sh --update-url https://updates.example.com/codebot`
   Options: `--user <name>`, `--auth-api-url <origin>` (your account service, `account-service.md`),
   `--display-size <W>x<H>`, `--name <name>`. The script reads the manifest, checks the SHA-512,
   unpacks the release and runs `resources/hosting/codebot-server-setup`. The service is
   `codebot.service`; the engine starts with `CODEBOT_SERVER=1`.
3. Sign in the server to your account service: `sudo codebot login`, or `CODEBOT_CLAIM` with the
   command that the desktop shows. Then add the server in the desktop (Add server). Updates: the server
   reads the same update folder (`codebot-update.timer`).

### B. Docker

1. Put the AppImage of the release in an empty folder as `CodeBot.AppImage`, and copy `docker/` there.
2. `docker build -f docker/Dockerfile -t codebot:latest .`
3. `docker compose -f docker/compose.yaml up -d` (the seccomp profile `docker/seccomp.json` is
   required for the Electron sandbox). Data is in the volume `codebot-data` at `/data`.
4. Sign in with `docker exec -it <container> codebot login`.

`docs/docker.md` and `docs/self-hosted-server.md` describe more options (instances, backups, firewall).
Some of their text still comes from the upstream product (hosted servers, upstream account); the
rename and removal pass is separate work.

## Project folders on the server (18.2)

A project folder is a path on the computer that runs the engine. To keep the folders in Nextcloud
storage, make the Nextcloud folder a path on the server. Two ways (not tested here):

- The server is the Nextcloud server, or can read its data folder: use a folder of the data directory.
  Files that the engine changes must be scanned again by Nextcloud (`occ files:scan`) or be on an
  external storage that Nextcloud scans.
- A mount of the Nextcloud WebDAV folder (for example `rclone mount` or `davfs2`) at a path such as
  `/srv/codebot/projects`. Use a mount with a local cache: Git and builds are slow on a plain WebDAV mount.

Then create the project from the screen with the server path as the main folder. The folder lock
works on the path that the engine sees, so mount the Nextcloud folders before the engine starts.

## Folder lock on the server (10.9)

The lock level of a project is a field of the project and the engine enforces it, so a client cannot
bypass it. Open, Normal and Strict apply to the agents on the server as on a computer (see
`folder-lock.md`). With Strict the engine uses a container for the Claude agents of a project on Linux when Docker or
Podman is installed (`CODEBOT_LOCK_CONTAINER=auto`, the default, uses a container on Linux; set
`CODEBOT_LOCK_CONTAINER=always` to require it, or `never`). The container image comes from
`CODEBOT_LOCK_CONTAINER_IMAGE`. If the engine itself runs in the Docker install above, the container
driver needs access to a Docker or Podman socket of the host. This was not tested.

## Shared projects

An owner or admin shares a project with a member in Project settings, tab **People**: pick the member, the level
(view, chat or manage) and the chats. The member sees the project, the agents and the picked chats on the desktop
app, and the shared agents on the phone and web client. The host checks each request and each event; when a share
ends, it stops the turns that the member started. Details: `docs/architecture/servers.md`, section "Project
sharing". The Rust host and the TypeScript host read the same rule file.

## Who sees which data (11.6)

The Team API checks the role of the member for each route: the new routes need an administrator, and
the hidden agent and agent level rules of the existing routes still apply. A per-user separation of
projects for members is not part of W17.

## Proof

- `bun run test:server-mode` (`scripts/server-mode-e2e.ts`): a real engine (agent service with a fake
  Codex, project service, explorer, Team API server) and a client that uses the real IPC handlers of
  the desktop with a client that sends HTTP requests to the Team API. 22 checks: projects, chats,
  list, search, pin, explorer (read, save, conflict, create, rename, trash, outside folder, Git),
  slash commands, reply rule, the reply rule in the instructions of the next chat, step details, the
  Normal lock as a write sandbox, Strict does not run an agent that cannot be locked, Open as full access,
  status, 403, 400 and 404 answers. The client engine is a trap: any use of a local service throws.
  Report: `.codebot-build/server-mode-e2e/report.json`.
- `bun run test:server-mode-ui` (`scripts/server-mode-ui-e2e.ts`): the dev app, a second engine
  process on the same computer as the joined "home server" (the local server feature), the switch,
  a project created on the server, the left bar and the chat panel from the server, the project not
  on this computer. Screenshots: `.codebot-build/w17/screens/`.
- `bun run test:server-install` (`scripts/server-install-check.ts`): the Docker and Linux install
  files without Docker: every path in the Dockerfile exists, the AppImage target and names match the
  install script, Compose and seccomp parse, `bash -n` of 14 scripts, no upstream address.

## Not run

- `docker build` and `docker run`: this computer has no Docker.
- The Linux AppImage build, and the start of the engine in server mode on Linux and macOS.
- The install script as root (apt, systemd), `codebot login` and the update timer on a real server.
- A second computer as the home server and a joined connection over the Internet (Signal and TURN).
  The proof joins a second engine on the same computer through the local server feature (HTTP on
  localhost).
- Nextcloud storage as the project folder, and the container lock inside the Docker install.
- The desktop apps on macOS and Linux, and the mobile app.

## The Mac app (Rust/Tauri)

Since 2026-12-11 the Mac app is the Rust/Tauri app. The Linux engine of the home server and the Windows
app are still the Electron app. The server parts of the Mac app are in `crates/host` (the host and its Team
API), `crates/team-webrtc` (the WebRTC peer of the host), `crates/servers` (joined servers) and
`crates/account` (the account service client).

### The Mac as a server

The Mac answers phones and other computers over WebRTC (Signal and TURN of the home stack). The Team API
of the Mac listens only on `127.0.0.1`; there is no LAN port. It serves:

- The base protocol: compatibility, identity, members, invitations, sessions, presence, sign-in with
  an account ticket, the `/v1/events` socket, and direct messages.
- Agents and chats: the agent list, status, usage and models, the sidebar layout, conversations and
  pages, reads, messages, reactions, stop, the queue (read), prompt, approval and takeover answers,
  pending approvals and prompts, attachments, and message search.
- Agent administration: create, duplicate, delete, update, the agent picture, memories
  (`agent-memories-v1`) and routines.
- Channels (`channel-chats-v1`, `channel-delete-v1`, `channel-picture-v1`, `channel-task-cancel-v1`) with
  the channel memories and routines. A channel page fits in one WebRTC frame, and long peer instructions
  are cut (`channel-page-tasks-v1`, `channel-task-waits-v1`).
- Queue edits (`queue-edit-v1`, `queue-window-v1`): edit, cancel, steer, update and reorder.
- Threads and tasks: start, reads, mark read, branch, and the task conversation. The conversations and pages
  hide the marker messages that the peer does not show, and only a steer that the provider cannot do is 409.
- Per-member settings: notification levels (`agent-notification-levels-v1`), sidebar pins
  (`sidebar-pins-v1`), the place of each project and folder in the sidebar (`sidebar-placements-v1`, one list for each
  member), the archived agents and channels (`sidebar-archive-v1`, one list for each member) and sidebar folders
  (`sidebar-folders-v1`).
- Projects (`projects-v1`) and the file explorer (`explorer-v1`). A member sees only the projects and the
  agents that the member owns, and new folders go in `Member projects/<member id>`. The live project events
  go to the admins and to each member for the member's own projects.
- Skills and MCP servers. Skills are for admins only. With `mcp-member-access-v1` a member sees the MCP
  servers that the MCP access gives them, and changes only the servers they added
  (`codebot-mcp-server-owners-v1.json`, the file of the Electron app) or manage. Admins edit the MCP
  access (`mcp-access-v1`) and the MCP sign-in apps (`mcp-sign-in-app-v1`). A member starts, follows,
  cancels and ends the MCP sign-ins of the servers they manage (`mcp-sign-in-v1`). The sign-in page opens in a
  private tab of the Mac (the answer has its `tabId`) and the tab closes when the sign-in ends. The Mac's MCP
  gateway signs in with OAuth: it finds the authorization server, uses the saved sign-in app, a built-in app or the
  client metadata document when one applies, else registers the app (dynamic client registration), and sends PKCE
  (S256) and a random `state`. The page sends the code to `http://127.0.0.1:28417/mcp-auth` (another free port when
  28417 is in use), or to `codebot://mcp-auth` when the Mac cannot listen. The tokens are kept in
  `codebot-mcp-oauth-v1.json` (the file of the Electron app, each record encrypted with the app's secret key), are
  refreshed 60 seconds before they expire, and are revoked at sign-out. An agent never gets the token: it reaches a
  signed-in server through the local sign-in proxy (its own address and bearer, `codebot-mcp-oauth-proxy-v1.json`),
  which adds the token and refreshes it when the server refuses it. A page that sent nothing back is tried again with
  the other name of the address (`localhost`, then `codebot://mcp-auth`), and a refused registration is tried with
  the other names and the `/callback` path. When the app stops, the gateway closes the sign-in proxy and the
  listener of the sign-in pages, and it cancels the sign-ins that still wait.
- Push notifications to phones (`push-notifications-v1`, `push-notifications-android-v1`,
  `push-notification-threads-v1`, `push-notification-workflows-v1`, `computer-activity-v1`). The host seals each
  notification with the phone's key and sends it through the account service
  (`/v2/remote/hosts/<host id>/notification` and `/android-notification`), with the host's machine token. The Mac
  needs no APNs or FCM keys; the account service has them. The phones are kept in
  `codebot-push-notifications-v1.json`. Besides the agent events, a phone gets the workflow approvals and results, an
  agent's wait for a provider sign-in, and the leftover reminder of its member. No notification goes while the member
  used another client of the Team API, or another computer (`computer-activity-v1`), in the last 30 seconds, or while
  the owner uses this Mac and the app has the focus or shows the event as a desktop notification.
- Live Activities (`live-activity-push-v1`): an iPhone registers the push token of its Live Activity. While the phone
  app is away, the host sends the activity's state (the island of the member: a question, an approval, a browser step,
  a failure, the working agents or the unread replies) and its end through the account service
  (`/v2/remote/hosts/<host id>/live-activity`). A notification that the activity shows is not sent. The phone starts
  the activity itself; the host has no push-to-start token. The registrations are in
  `codebot-live-activities-v1.json`, so that the updates go on after a restart.
- Storage (`storage-v1`, `storage-disk-v1`, `storage-user-files-v1`, `storage-channel-v1`). A member sees
  the storage of visible agents, the files of visible channels, and the workflow tags of the workflows they
  see.
- Providers administration (`providers-v1` to `providers-v8`, `custom-provider-harness-v1`,
  `custom-provider-edit-v1`, `custom-provider-harness-choice-v1`): sign-in codes, API keys, provider
  runtimes and custom providers, for admins. Also sign-out, usage resets, provider on/off, the host
  provider environment and instances, the detection settings and scans, and the default provider and model
  (`provider-sign-out-v1`, `provider-usage-reset-v1`, `provider-use-v1`, `provider-environment-v1`,
  `provider-instances-v1`, `provider-detection-v1`, `provider-default-v1`).
- Provider sign-in on the host (`provider-host-sign-in-v1`, admins only): start, status and cancel of the sign-in of
  a provider on the Mac. The sign-in page opens in a private tab of the Mac, the status has its `tabId`, and the
  result stays for 60 seconds after the end. The Mac's agent service signs in Codex (browser, device code and API
  key), Claude Code, Grok and Kimi (their CLI login), and Antigravity and Cursor (ACP authentication). The sign-in
  codes of the providers (`providers-v*`) use the same flows.
- Folders: the agent folders (`agent-folders-v1`) and channel folders (`channel-folders-v1`) for admins,
  and the Library folders (`library-folders-v1`) of the agents and workflows each member sees.
- Workflows, the vault, the host settings (time zone, personality, turn limits, Signal home) and the host
  name.
- The browser (`browser-control`, `browser-navigation`, `browser-view`, `browser-view-frame-point`,
  `browser-view-clipboard`, `browser-view-dialog-v1`, `browser-view-cursor`, `browser-view-context-menu`,
  `browser-view-page-copy-v1`, `browser-view-viewport`, `browser-view-frame-size`, `browser-view-files-v1`,
  `browser-user-control`, `browser-teach-v1`, `browser-page-state`, `browser-permissions`,
  `browser-http-sign-in`, `browser-sign-in`, `browser-sign-in-storage-v1`): the tab list, open, activate, back
  and forward, load, reload, stop, close, preview and the panel's visibility; user control and teach; the
  location requests, HTTP sign-in prompts and the import of a sign-in (cookies and local storage); and the live
  view of a tab (frames, pointer, keys, paste, copy, page dialogs, the cursor, the context menu of a right
  click, the person's copies in the page, a phone-sized page, the frame size, and files for the file button of
  the page or dropped on it) over the WebRTC desktop channel or a direct socket. A live view socket takes a
  paste of 100 000 characters (more than the 256 KB limit of the event socket). The peers get `browser-changed`,
  `browser-control-changed`, `browser-user-control-changed`, `browser-page-state-changed`,
  `browser-permissions-changed` and `browser-http-sign-in-changed`. A member does not see the tabs of agents
  with access "none". The Mac browser has private tabs (an own browser context, not saved) for the sign-in pages
  of the host; only owners and admins see them.
- The remote screen (`remote-desktop`, `remote-desktop-setup`): the server Mac's screen and its control. The Mac
  does not bundle Sunshine and Moonlight, so the host serves its own viewer page on the same routes: JPEG frames
  of a ScreenCaptureKit stream (up to 30 each second, VideoToolbox hardware JPEG, ImageIO when it cannot; one
  `screencapture` frame at a time when the stream does not start) over the WebRTC desktop channel, and the
  pointer, wheel, keys and typed text as macOS input events. A character key types the viewer's character with
  the key of the Mac's own layout, so any keyboard layout works on both sides; a shortcut uses the key of its
  letter. The clipboard goes both ways: a paste sets the Mac's clipboard (in parts under the socket limit) and
  presses Command-V; a copy on the Mac goes to the viewer. The setup check reports Screen Recording,
  Accessibility and the displays; the live test marks the mouse and the keyboard when the viewer's input
  arrives. It needs Screen Recording (frames) and Accessibility (input); a new session asks for them once. The
  remote control policy (who can control, ask on the host) applies. Not served yet: audio, file transfer and
  the locked screen.

Each request runs as its team member: a message, a reaction, a prompt answer and a channel command have
the member as sender, reads are per member, and the agent access levels (Server Settings > Agent access)
are checked. A member does not see an agent with access "none", or a channel with only such agents, in
answers or live events. In a channel, a message, a save and task control need `chat` on at least one of its agents.
The agents that the member may not chat with take no work from this member. A change of the instructions, the memories
or the routines needs `manage` on every agent of the channel, because all of them read these. Only its maker, an owner
or an admin changes a channel without agents. Only an owner or admin adds an agent to a channel with folders. When an
owner or admin adds a folder to a channel, all of its agents get that folder, also the agents of members.

- Provider accounts (`provider-accounts-v1`, `provider-account-pool-v1`, `provider-account-code-v1`,
  `provider-many-accounts-v1`, admins only): the list, the usage, the sign-in on the host (its page in a private tab),
  the code sign-in, rename, remove, the account of an agent and the pool. Each added account has its own CLI home
  (`<userData>/provider-accounts/<account id>`, in `CODEX_HOME`, `CLAUDE_CONFIG_DIR`, `GROK_HOME` or `GEMINI_HOME`),
  and the accounts are kept in `codebot-provider-accounts-v1.json` (the file of the Electron app). Codex, Claude Code,
  Grok and Antigravity (CLI 1.5.3 or later) have accounts. A Cursor account (CLI 2026.10.01 or later) is an API key:
  the key is checked at Cursor and kept in the saved credentials. A saved Claude API key has its own account. An agent
  on an added account runs its own CLI process. In a pool, an agent at a usage limit moves to the account with room
  (the one whose longest window resets first). Each added account keeps the models that it listed at its last check.
  When an account lists its models again, an agent on that account whose model is no longer in the list moves to the
  nearest model: the same model with the effort in its name, the newest model of its family, a ready backup model,
  then the first model of the provider (not for Grok, OpenCode, Mistral and ACP, whose first list is partial).
- Account models (`provider-account-models-v1`), API key accounts (`provider-account-keys-v1`, a Cursor key is
  checked at Cursor) and the live voice account (`live-voice-account-v1`, admins only). The live voice account is
  listed only when live voice runs on the Mac. Live voice, its summaries and the web search of an agent use the
  chosen Codex account (else the agent's own Codex account, else the first plan account when the own sign-in is an
  API key).
- The sharing rule of this computer (`codebot-host-borrow-v1.json`) tells the agent service who owns which added
  account. An agent of a member (not an owner or admin) uses the member's accounts, or the host's accounts when the
  member may fall back; its turns wait while the rule does not allow work (`borrow-wait`). A member's own pool and
  its rule choose among the member's accounts, and the host's rule among the host's accounts. Every 30 seconds an
  agent of a member moves to a connected account of that member. "Stop all" stops the turns of the members' agents.
- The Team API routes of the sharing rule (`host-borrow-v1`): a member reads the rule and its state, sets the pool
  of the member's own accounts, signs in an own account and removes it; an owner or admin reads the overview, changes
  the rule and stops the members' turns. The machine load (`machine-load-v1`) answers an owner or admin, and a member
  while the rule lends this computer to the member (`crates/host/src/api_routes/host_borrow.rs`).
- The use of this computer by agent (`machine-usage-v1`) answers each member. A member gets no program names, and only
  the names of agents that this member can see (`crates/host/src/api_routes/machine_usage.rs`).
- The sign-in relay of the provider accounts (`provider-account-relay-v2`, and `-v1` for Codex and Claude): the
  sign-in runs on the Mac in the account's own CLI home, but its page opens on the device of the person (computer or
  phone). The client catches the answer of the page on its own loopback address and sends it back; the Mac gives it
  to the CLI's loopback listener (`crates/host/src/api_routes/sign_in_relay.rs`,
  `crates/provider-admin/src/relay_replay.rs`). A flow belongs to the member that started it and ends after 10 minutes.
  A member's sign-in (`/v1/host/borrow/accounts/sign-in`) uses this relay, and the new account is the member's.
- The sign-in relay (`sign-in-relay-v1`): the same relay for the MCP sign-ins (owners, admins, and members that manage
  the server), the provider sign-ins (Codex, Claude Code, Antigravity and Muse, admins only) and the sign-in links that
  an agent printed in its chat in the last hour (admins only), with the flow routes (status, complete, cancel). The
  answer of an MCP page goes to the MCP gateway (code or refusal); the other answers go to the CLI's loopback
  listener. The Mac advertises `sign-in-relay-v1` when it has the host sign-ins, the browser and the app channels
  for the MCP list and the message search.
- The deep link start of the relay (`sign-in-relay-deep-link-v1`, advertised with `sign-in-relay-v1`): the same MCP
  start, but when the `localhost` address of an earlier try got no answer, the sign-in tries again with the
  `codebot://mcp-auth` link, which the member's device receives and sends back with the complete route.
- Not served, as in the Electron app on macOS: the Devin relay (`provider-sign-in-relay-v2`). The Electron app serves
  it only on Linux (`devinSignInPageRelayed`). The "at host" choice of a provider sign-in (an owner session at the
  host) changes only the Antigravity sign-in on Windows, so on the Mac a relayed sign-in and a sign-in at the host
  are the same.
- The provider rules of a project (`project-provider-use-v1`, Project settings > Providers): a project turns a
  provider on or off for its agents and leaves accounts out. A turn of an agent whose project turns its provider or
  its account off is refused; the account pool of the agent picks only the accounts that its project allows; a
  provider that a project turns on starts also while it is off in the app settings, and a project agent does not keep
  a provider in use when the project forces it on. The runtime chosen for a project chat applies to its turns. A
  project change and the app-wide provider on/off switch run one at a time, as in the Electron app. A provider turns
  off while it holds the lock of the custom endpoints, so it does not turn off while a custom endpoint is saved,
  changed or removed (`#endpoints.runExclusive`).
- The custom endpoints (`crates/agent-host/src/custom_endpoints.rs`, `custom-endpoints.ts`): an endpoint change
  holds back the models of the endpoint until its harness lists them again. A change that removes models moves the
  agents on them to another model of the endpoint, else to a model of the harness or of Codex; a removed endpoint
  moves its agents the same way, and a removed custom agent moves its agents to a built-in model. An agent that
  works blocks a move to another provider. An endpoint that moves to the other harness takes its agents with it when
  that harness starts. Agent create, update and removal, the usage-limit and next-turn model moves, the session
  settings, the account removal and the model moves after a provider start wait for the same lock.

The provider sign-in on the host (`provider-host-sign-in-v1`) also works for Pi (Terminal opens with `pi` on the Mac,
for `/login`), Muse (the device code of `muse serve`; also through the relay and the sign-in codes) and the custom
agents (`acp`, a new check of the agents), as in the Electron app.

### The WebRTC peer of the Linux app

WebKitGTK has no WebRTC (`RTCPeerConnection`), in the AppImage and in Debian 13. Thus the Linux app
does not use the hidden page. `crates/team-webrtc-native` runs the same page protocol in Rust, for
the host and the client role. It needs no more system packages and no window. It does not send a
video track, so the remote screen uses the data channel. `scripts/linux-host-link-e2e.ts` is the
proof with the packaged app.

### The Mac as a client

The Mac joins a server with an invitation link over HTTP(S), and the servers of the account and the home
server over WebRTC (`crates/servers/src/webrtc.rs`, the hidden page of `crates/team-webrtc`). For a WebRTC
server, and for a server of this computer that is registered at the account, the members, roles and
invitations are managed at the account service, not at the host's Team API, as in the Electron app. The
WebRTC sessions are kept between runs (`codebot-remote-sessions-v1.bin`, encrypted; Settings turns this off,
and a sign-out removes them). Each connect writes its phases to `logs/trace.ndjson` (`remote-connect:*`, a
failed one with its `reason`) for the diagnostics. The remote screen of a WebRTC server opens through a viewer proxy on `127.0.0.1`
(`crates/servers/src/remote_desktop/viewer_proxy.rs`, as `remote-viewer-proxy.ts`): the viewer page and its requests
go to the host as Team API requests, and the stream socket goes over the `desktop` channel. A session that the app
closes waits at most 5 seconds for the host, so a lost host does not hold the quit.
