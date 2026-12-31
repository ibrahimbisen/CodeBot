# CodeBot decisions

This file records each choice that the build team made for the owner. The PRD is the source of truth;
a decision here fills a gap in the PRD or selects one of several possible designs.

## Repository

- **D1. Base.** CodeBot starts from OpenBot `main` at commit `100c60e89` (2026-11-26, version 0.79.0).
  The download in the owner's Downloads folder was the same tree. The upstream history is in this
  repository. The tag `openbot-baseline` marks the upstream commit.
- **D2. Remote.** The remote `origin` is the upstream OpenBot repository. Its push URL is disabled.
  CodeBot has no remote of its own. Nothing is pushed.
- **D3. Rename.** The rename from OpenBot to CodeBot is mechanical and complete: product text, package
  names, identifiers, environment variables, folders, file names, protocol scheme and bundle IDs.
  `scripts/codebot/rename-upstream.ts` makes the rename. Both names have 7 letters, so byte budgets
  and fixed-width data do not change. The script keeps LICENSE and NOTICE, the upstream domains, the
  upstream GitHub paths and the accounts that the upstream project owns. Later work removes each
  remaining upstream server reference. `bun run check:branding` fails when one is left.
- **D4. Upstream sync.** The branch `upstream-renamed` holds the script result for an upstream commit.
  `main` merges that branch. See [upstream-sync.md](upstream-sync.md).
- **D5. Release tags.** CodeBot release tags are `codebot-v<version>`, so they cannot collide with an
  upstream tag. `codebot-v0.79.0` marks the mechanical rename. `check:migrations` compares with the
  newest `codebot-v*` tag.
- **D6. Hooks.** The mechanical rename commit did not run the pre-commit hook, because it is a script
  result. All other commits run the hook.

## Product

- **D7. Removed with the upstream cloud.** These parts need servers that only the upstream company
  runs, so CodeBot removes them: billing, plans, license purchase, credits and paid media generation,
  hosted servers, hosted sites, referral, analytics, telemetry and error reports, the NEAR wallet
  relay, feedback to the upstream issue tracker, the public website, the browser client at `/app`,
  the browser extension, the status page, and mobile over-the-air updates.
- **D8. Account service.** `apps/auth-api` stays as the account service code, but it runs as a Bun
  process with SQLite on the home server. Nextcloud is the identity provider through OpenID Connect.
  The Cloudflare Worker build, the email-code login and the public site are removed.
- **D9. Login is optional.** With no account service set, CodeBot makes no account request and works
  with a local profile.
- **D10. Projects.** A project is a new record: name, color, main folder, more folders, access level,
  default model, reply rule and instructions. Each agent of a project is an existing agent record
  with a `projectId`. Each chat is an existing agent thread ("task"). A chat can set its own model.
  The working directory of a project agent is the project main folder.
- **D11. Project storage.** Project tables are in the main SQLite database, in a second migration
  chain with its own version table. The upstream migration chain stays unchanged, so an upstream
  migration never takes a CodeBot version number.
- **D12. Layout.** The main area is a dock layout. Each panel holds a chat, a file, a diff or the
  browser. The fixed right panel is removed for project chats.
- **D13. Folder lock.** Open is the upstream "Full access". Normal adds the prompt rule, the provider
  write sandbox and a block of file-tool reads outside the allowed folders. Strict adds the provider
  OS sandbox with read isolation, or a container. A provider that cannot lock on the current OS is
  refused in Normal and Strict; it is not run without the lock.
- **D14. Hidden features.** Each hidden feature has a switch in Settings > Advanced features. When a
  feature is off, its buttons, its settings rows and its agent tools are not offered.
- **D15. Updates.** electron-updater uses the generic provider. The feed URL comes from the build
  configuration and can be changed in settings.
- **D16. Tests.** New tests are E2E scripts under `scripts/`, as the upstream rules require. They run
  on Windows, macOS and Linux. Vitest files are only for migrations and the trust boundary.

- **D17. Analytics call sites.** The analytics and telemetry engine is removed: no collection, no
  storage, no upload, no consent screens. The call sites in feature code stay and call functions that
  do nothing. Thus an upstream change that adds or moves a tracking call still merges, and nothing is
  sent. A test proves that the functions make no network request and no file write.

- **D18. Visible name.** The visible product name is "CodeBot" (app name, window title, menus,
  about screen, installer names, i18n text). The owner decided this on 2026-11-26; for a time the
  visible name was "OpenBot Code". On 2026-12-15 the user decided again that the visible name is
  "CodeBot" everywhere, also the macOS bundle (`CodeBot.app`) and the release file names
  (`CodeBot-<version>-...`). An installed `OpenBot Code.app` renames itself at its first start after
  the update (`crates/tauri-shell/src/bundle_name.rs`). The Keychain item "OpenBot Code Safe Storage",
  the Windows install folder and other internal names stay. Internal
  identifiers stay `codebot`: package names, app ID `app.codebot.desktop`, scheme, code names and
  data folders. The display rename is one pass after the work packages merge, so build agents keep
  writing "CodeBot" until then. `check:branding` must then allow the exact visible name and still
  fail on upstream server references.
- **D19. Keep the OpenBot look.** The owner decided on 2026-11-26 that the app keeps the OpenBot
  look: the same layout, spacing, fonts, components and current dark theme as the default. New
  features use the existing `@codebot/ui` primitives and `--codebot-*` tokens and look like they
  belong to OpenBot. The new themes (16.2, 16.3) are extra choices, not a redesign. Do not restyle
  existing screens.

## Short replies (W10)

The lead agreed to these choices on 2026-11-26. The numbers are local to W10 until the lead gives them
a place in the list above.

- **D-W10.1. Reply rule.** The rule is the first line of the instructions that each provider gets, with
  the label "Reply rule, above all style guidance:". The order is: project rule, global rule, default
  rule. An empty rule gives no line. The global rule is in the preference file
  `codebot-reply-rule-v1.json` of the engine. `ThreadLifecycle` compares the rule of each session with
  the rule at the start of a turn and resumes the provider session with new instructions when the
  rule changed. It does not start a new provider session.
- **D-W10.2. Plain style is the default.** The default response style of the engine is `classic`. The
  `natural` style asks for a status line before each tool call and for more text at the end, which is
  against the reply rule. `natural` stays as a choice in Server settings.
- **D-W10.3. Step class and targets in the stored trace.** A stored tool step
  (`ConversationTraceStep` in `message.trace`) has two new optional fields: `activity` (`editing`,
  `running`, `reading`, `searching`, `browsing`, `delegating` or `working`; an open text field, an
  unknown value reads as `working`) and `targets` (at most 16 texts of at most 500 characters: file
  paths for `editing` and `reading`, the query for `searching`, the host for `browsing`). The summary
  line counts edited and read files by these paths. A multi-file change has more than one path, thus
  the field is a list and not one `target`. Old rows have no fields; the screen then gets the class
  from the label of the step. Team API clients get the fields inside `trace`; a client that does not
  know them ignores them.
- **D-W10.4. Step inputs, outputs and diffs.** The engine keeps a capped copy of the input, the
  output and the diff of each tool step at the time of the turn, for every provider. The provider
  transcripts were checked first: only Codex and Claude Code keep a transcript that can be read for
  one turn, Claude Code removes old transcripts (after 30 days by default, from its documentation; not
  checked here), each one needs its own parser, and the
  ACP providers and local models need a session replay in a provider process. Thus they do not give
  the same result "for every provider". The caps are: input 2,000 characters, output 8,000
  characters (the end of a command output, the start of other outputs), diff 16,000 characters for
  each file and 8 files for each step, 512,000 characters for each turn. A cut text has a
  `truncated` mark. Secrets are redacted before the write.
- **D-W10.5. Place of the step details.** The step details are in a separate SQLite file,
  `turn-step-details.db` in the user data folder, not in `codebot.db`: the main database then has no
  new table and no new migration, and message rows do not grow. The file keeps at most 256 MB; the
  oldest turns go first. The engine deletes the details of a thread or an agent when that thread
  history or agent is deleted. The screen loads the details of one turn through the typed endpoint
  `replies.readTurnSteps` only when the user opens "Details", and drops them when "Details" closes.

## Work packages

| Package | Scope |
| --- | --- |
| W00 | Fork, rename, repository tools |
| W01 | RAM and CPU measurement on Windows, baseline |
| W02 | Remove analytics, billing and other upstream cloud features from the desktop |
| W03 | Self-hosted account service with Nextcloud login, Signal and TURN |
| W04 | Desktop account flow: optional login, local profile, service URLs |
| W05 | Advanced features switches |
| W06 | Application updates from the home server |
| W07 | Engine: projects, agents of a project, chats, per-chat model |
| W08 | Slash commands |
| W09 | Folder lock |
| W10 | Short replies |
| W11 | File tree, git, previews, editor, diff |
| W12 | Main layout: left bar, chat list, dock panels |
| W13 | Status bar, usage, local model servers |
| W14 | Agent content in split panels, auto-close, pin, browser panel |
| W15 | Keyboard shortcuts |
| W16 | Themes |
| W17 | Server mode (Phase 2) |
| W18 | Mobile app |
| W19 | Documents |
| W20 | Test harness on Windows |
| W21 | Checks, screenshots, corrections |

## Preview and browser panels (W14)

- Agent content opens as dock split panels of kind `preview` and `browser`, right of the source chat, at 50% of the main area. The width fraction is saved in the renderer (`codebot:project-preview-width:v1`).
- Auto-close for unpinned panels: chat switch, project switch, a click in the chat input. Panels that an agent opened also close when the agent turn of the source chat ends. A pinned panel never closes by itself.
- A browser panel that the user adds from the "+" menu is pinned from the start. The agent browser tools (CDP) are unchanged.
- Known gap: no agent tool yet opens a document by itself; previews open from file links and attachments in the chat. A dev-only hook `window.__codebotProjectDock` is used by the E2E test.

- **D20. OpenBot logo shape, blue color.** The owner decided on 2026-11-26 to use the OpenBot logo (the
  two drawn eyes) for now, in a different color. The default logo color stays blue (`#84aadd`); lavender,
  the OpenBot color, stays a choice in Settings. `scripts/codebot/generate-brand-icons.ts` and
  `scripts/generate-logo-color-icons.ts` draw every icon file from `packages/brand/src/app-logo-shape.ts`.

- **D21. Switch servers like OpenBot.** The owner decided on 2026-11-26 that the "This computer / Home
  server" tabs at the top of the Projects column go away. The user switches between this computer and a
  home server the OpenBot way: the server menu at the bottom of the icon rail (Servers list with Local
  and each joined or home server, Add a server, Server settings, Hide server, Server layout). The Projects
  screen then shows the projects of the active server. No credits or buy-credits rows (D7).

- **D22. Releases and updates through GitHub.** The owner decided on 2026-11-27 that the code lives in
  `https://github.com/ibrahimbisen/CodeBot` (public). Each push to `main` makes a new version: a
  GitHub Actions workflow sets the version, builds the macOS, Windows and Linux apps, attaches them to a
  draft GitHub Release, and publishes the release when all three builds pass (the same pattern as the
  owner's ApplyMaxxing release workflow). The desktop apps check the latest GitHub Release of that repo
  for updates (electron-updater `latest*.yml`). A home-server update feed (W06) stays possible as a
  setting. macOS signing and notarization run only when the signing secrets exist in the repo; without
  them the macOS build is unsigned and cannot install an update by itself, so it offers the download.

- **D23. Members see only their own data unless shared.** PRD 11.6 says that each user has their own
  projects and chats. On a server, a member now gets no access to an agent, its chats or its project when
  no rule gives access; OpenBot gave members "manage" on every agent by default. A member manages the
  agents, projects and chats that they created, and can create projects only in their own folder on the
  host. Owners and admins still see everything, and roles or Everyone still share an agent with members.

- **D24. A checked copy before each database change.** Before an update changes `codebot.db`, the app copies it to
  `codebot.db.before-update-<version>`, opens the copy, merges its `-wal` file, runs `quick_check` and only then gives
  it its name. Without a good copy the update does not start. A copy with the same event count and the same schema
  versions is used again. The two newest copies stay, also when updates fail; an older one goes only after the new copy
  passed its check. The `codebot.db.pre-rust-*` copies of earlier versions have no check, so the app does not touch
  them: their removal is the owner's choice. The message for a full disk names all copies with their size. A file that
  did not read is copied to `<name>.corrupt-<time>` before the app writes it again, one time for the same content.
  A `-wal` file at the start means that the last run did not quit, so the app checks the full database. The start looks
  for that file before it opens anything, because a read-only connection leaves an empty one. The copy and the check
  run behind the "Updating your data" window when they take more than one second.

- **D25. Unsaved live page changes stay on the computer.** A live page that closes with changes that did not reach the
  server writes them to `live-page-unsaved/` in the data folder, one file for each closed page, with the account and
  path in the name as a hash and the file id of the server in the file. The next open of the same document merges them:
  a document through its Yjs state, a page app through the three-way merge of its storage. In a conflict the text on
  the server wins. When an edit lost, when the page would be too large, or when another document is at the path, the
  file stays with `.kept` at the end of its name, the app does not merge it again, and the page says so. In all other
  cases the file goes after the server has the changes. A read-only page keeps its file.

- **D26. A web path as the last backup.** The owner asked on 2026-12-30 for a path that works on strict networks,
  such as hotels, without Tailscale. Chat, live updates, control and files up to 25 MiB can go as normal secure web
  traffic through the user's own server, only when a direct path and a relay do not work. The server cannot read or
  change them. It is off by default, needs no public address for each computer, and never carries remote desktop. See
  [Web path](../architecture/web-path.md).
