# Repository structure

## Workspace map

```text
apps/
  auth-api/          Public web and /app browser entry, accounts, memberships, connection tickets, and billing
  browser-extension/ Chrome side panel (Manifest V3) that chats with the agents of a joined server, as the phone app does, and sends X posts to the X agent
  discord-app/       Developer Portal settings of the CodeBot Discord app (no code)
  mobile/            Expo React Native client for remote team hosts
  mobile-updates/    Cloudflare Worker that gives the mobile app its over-the-air updates from private R2 storage
  site-router/       Cloudflare Worker that serves published sites from private R2 storage
  slack-app/         Slack CLI projects with the CodeBot Slack app manifests (production, development)
  status/            Public status page on GitHub Pages, and the check and webhook scripts of its workflow
  telegram-app/      BotFather settings of the CodeBot Telegram bot (no code)
packages/
  ui/                Shared SolidJS controls and primitive styles for desktop, web, and Storybook
  brand/             Shared logos, avatars, and design tokens
  contracts/         Process and network boundary types, limits, and pure validation
  i18n/              Message catalogs, translate and format functions for desktop, shared UI and mobile
  logging/           ts-log Logger interface plus the redacting console/file implementation
  telemetry/         Safe error reports, bounded retry queue, and local storage/HTTP adapters
  team-client/       Shared team connection, recovery, WebRTC framing, Dynamic Island state, and routine schedules
  user-errors/       Shared user-facing error messages for desktop and mobile
  whatsapp/          WhatsApp client: vendored Baileys without its copyleft parts, clean-room Signal code, device store
remote/
  api/               Bun Signal service for SDP, ICE, ticket checks, TURN credentials, and the Slack, Discord, Telegram and webhook relays
  scripts/           Bun checks and update commands for Signal and coturn
src/
  backend/           Agent runtime, provider adapters, event storage, queues, and browser host
  main/              Electron lifecycle, trusted IPC, host server, and operating-system adapters
  preload/           Narrow typed bridge from Electron main to the renderer
  renderer/          SolidJS user interface
scripts/             Development, smoke, release, and package verification entry points
tools/               Biome GritQL rules, the UI foundation check, the vitest sequencer and setup, and the type baseline
.agents/skills/      Task instructions for coding agents, such as release and smoke checks
```

The desktop application stays at the repository root. Its package metadata is also the release
metadata used by Electron Builder and GitHub releases. Moving it into `apps/desktop` would create a
second version source and add package-signing risk without adding a useful runtime boundary.

## Dependency direction

Dependencies point toward stable boundaries:

```text
renderer ──► @codebot/contracts ◄── preload ◄── main ──► backend
                        ▲                             │
                        └──────── auth-api ──────────┘
```

- `packages/contracts` has no Electron, Node.js, SolidJS, provider, or Cloudflare dependency.
- The renderer cannot import `src/main` or `src/backend`.
- The preload bridge contains no business rules. It maps typed calls to IPC channels.
- Electron main validates untrusted IPC input before it calls a service.
- Provider code cannot write UI state. It sends events to `AgentService`, which writes SQLite
  projections before the main process sends changes to the renderer.
- The auth API server cannot import desktop implementation files. Browser-only route composition
  can import renderer UI through the explicit preview and web aliases. These entry points do not
  load Electron, preload, setup, or updater providers.

`noRestrictedImports` overrides in `biome.json` enforce the import rules above: renderer and shared
UI to main, backend, and preload; main, backend, and preload to renderer; contracts to Electron,
SolidJS, provider, Cloudflare, and application code; and the account server to desktop code.
`noNodejsModules` keeps Node.js out of contracts and the team client.

## What a window may run

The windows of the desktop app load `crates/tauri-shell/web/index.html`, or `stopped.html` after a page that stopped
several times. The `Content-Security-Policy` in these files is the page rule: a window runs only the app's own files.
A text of an agent, a web page or a file never becomes code there, also when a part of the page shows it in a wrong way.

- Do not add `'unsafe-inline'`, `'unsafe-eval'`, `data:`, `blob:` or a web address to `script-src` or `worker-src`.
  The web addresses in the other parts are for pictures, sounds, copies of pictures and the viewer of a remote desktop.
- A new address scheme of the app, or a new kind of frame, needs its entry in the rule. The tests in `page_rule.rs`
  compare the rule with the schemes of `features/protocols.rs`.
- Pages of agents (`codebot-visual:`), live pages, Velm and the hidden Team WebRTC page have rules of their own. An agent
  page runs its scripts in a frame that cannot reach the window.
- What the rule stops is one line in the log: `The page rule stopped a part of the page`, with the part of the rule and
  the kind of address (`web/src/page-rule.ts`).
- Page scripts of the end-to-end tests ask the shell to run their steps (`shell_test_eval`, only in the test mode). A
  script from before the page rule gets a helper that does this for it (`old_test_script.js`).
- A release has no test mode (`crates/os/src/test_mode.rs`). Only a debug build, or a build with the feature `test-mode`,
  has the switches and the commands of the tests. A release that is started with `CODEBOT_SHELL_TEST=1` ends at once with
  a message, so a test never goes on with real windows and real keys. A new part of the test mode asks
  `shell::test_mode()` or `shell::TEST_BUILD`; a new test command needs the condition in `main.rs`.
  `scripts/release/check-no-test-mode.sh` looks for these parts in the program of each release and stops the release when
  it finds one.
- A release also drops the variables that open the web view to another program, such as a port for a debugger
  (`session_environment.rs`).

`scripts/page-rule-e2e.ts` opens the first start, the sign-in and each kind of content in a hidden app, and then tries to
run code in every way that a page knows. The tests that open the other pages (`joined-pages-e2e.ts`, `agent-dock-e2e.ts`,
`joined-browser-e2e.ts`, `remote-desktop-window-e2e.ts`, `page-recovery-e2e.ts`) end with a check that the rule stopped
nothing (`stoppedByPageRule` in `chat-e2e-support.ts`).

The web client (`/app` of the site) has the same rule as headers (`apps/auth-api/src/lib/web-client-csp.ts`): it runs
only the files of the site, and the scripts of its first page carry a number that is new in each answer
(`csp-nonce.ts`).

- The web client may connect only to the site and to the Signal addresses of the server settings. A new address needs
  its entry in `connect-src`.
- A page of an agent does not go straight into a frame as a text, because such a frame gets the rule of the window and
  its scripts stop. The frame opens `/app-frame`, which has no part in the site, and gets the text from its window
  (`features/conversation/page-frame.ts`). The desktop app and Storybook do not need this.
- Links from other pages of the site to `/app` must load a new page (`reloadDocument`), or the page keeps its old rule.
- Test: `scripts/web-client-rule-e2e.ts`; the workflow `web-client-rule.yml` runs it in three browsers.

## State ownership

- `codebot.db` is the source of truth for CodeBot agents, conversations, queues, reactions,
  attachments, and provider-session bindings.
- `RoutineStore` saves a routine and its webhook trigger in one transaction. `WebhookRouteStore`
  owns route IDs, encrypted secrets, receipts, and route revocations. `RoutineRecords` gives main one
  owner-neutral view of these. Webhook runs use the existing agent and channel queues. Main owns
  signature checks, the secret cipher, and Signal ingress (`HostEventsService`, `WebhookRelay`). D1
  stores route metadata only.
  See [Webhook routines](events.md).
- `MailboxStore` owns attachment records, staged generated attachments, mailbox commits, and the
  file-deletion outbox. `AttachmentFiles` owns draft and transfer files: copying, size limits,
  hashes, manifests, managed-path checks, and cleanup. It does not read or write the database.
  Generated response attachments become visible only after the conversation and mailbox commit
  succeeds. Agent deletion and queue edits record file removals in the mailbox transaction; the
  deletion outbox retries failed removals.
- `src/backend/provider-history.ts` defines the internal fragment reader. Provider adapters own
  pagination and decoding. `provider-history-import.ts` commits normalized message pages without
  deleting messages absent from a page. SQLite stores incomplete turns and import progress.
  ACP replay records without stable CodeBot message IDs remain provider records for handoff and
  recovery. They do not create a second copy of messages already saved by the live turn.
- `ConversationRuntime` keeps active work and a bounded recent cache. Released full-history APIs
  build their responses from SQLite for each request. They do not set the working cache.
- `~/.codex`, `~/.claude`, `~/.grok`, `~/.gemini`, `~/.cursor`, `~/.cline`, `~/.kimi`, `~/.pi`, `~/.devin`, `~/.copilot`, `~/.vibe`, and the OpenCode,
  Muse and Devin XDG folders are provider-owned login and resume state. They are not CodeBot
  conversation storage.
- D1 is the source of truth for central accounts, remote membership, invitations, and logical sessions.
- Stripe is the source of truth for paid plans. D1 `billing_subscriptions` is a copy that the Stripe
  webhook keeps current; see [Billing](servers.md#billing).
- A local team host owns conversations, files, agents, and the local member projection used by Team API.
- `codebot-approval-automation-v3.json` holds which agents have Full access: the `autoApprove` half of
  each agent's Permissions level (Workspace only, Ask first, Full access). CodeBot reads an older
  `-v2` or `-v1` file when no v3 file exists and leaves it in place for a downgrade; Turbo mode on in
  such a file gives every agent Full access. It belongs to the computer that runs the agent and never crosses the Team API, whose released
  adapters freeze an approval response to `accept` or `decline`: a remote host that has automation
  on answers its own approvals, so they never reach a client, and a client cannot grant one on a
  remote host's behalf. `AttentionRegistry` reads it at each approval, including hosted-site
  publishing, replacement and deletion. Site validation, ownership checks and activity markers
  still apply. A grant change (`AgentService.notifyAgentsChanged`) or an access change also answers
  the approvals that already wait for an agent that now has Full access
  (`AttentionRegistry.answerGrantedRequests`). The registry also accepts, once, Codex's consent to run
  an MCP tool (`_meta.codex_approval_kind` `mcp_tool_call`, a tool set to ask every time included), and
  saves nothing: "Always allow" stays the user's choice, which Codex keeps per server and tool. A
  Workspace only agent keeps its card; a Computer Use tool does not. CodeBot keeps Codex's `approvalPolicy`
  at `on-request`, because `never` denies MCP tool calls and rejects elicitations. At Ask first
  (`codexApprovalPolicy`) it sends `untrusted`: with no sandbox, `on-request` asks before almost no
  command, and `untrusted` asks before each command and file change. Other questions, MCP
  forms and sign-in requests, and browser takeovers remain interactive.
- A Workspace only agent can change files in its workspace, the shared folder, and the folders that the
  user added (`AgentSummary.additionalFolders`, in `agent_json`, real paths, at most 32). One function,
  `workspaceWritableRoots`, gives these roots to every provider sandbox, and the agent's developer
  instructions name them. Only the local `agentFolders` IPC endpoints change the list; an agent cannot
  add a folder to itself. Main refuses a disk root, the home folder, and a folder that holds CodeBot data.
  A folder that is not on the disk stays in the list but is not a root. The list is local, like
  `access`: the Team API does not carry it.
- `browser-tabs.json` is the embedded browser's own durable state, outside `codebot.db` and outside the
  migration runner. It is versioned in the file (`v1` predates the per-tab `BrowserEnvironment`, `v2`
  carries it) and always rewritten as the current version. A downgrade that finds a newer version keeps
  that file unchanged and saves its tabs in `<file>.v2` (`codebot-browser-state-v1.json.v2`)
  (`src/backend/versioned-json-store.ts`). The sidebar layout, the library folders, the browsing steps
  and the memory review cursors use the same rule. A file that no released version can read goes to
  `.corrupt-<time>`.
  Nothing copies it first, so `src/backend/browser-state.ts` re-validates every bound it reads rather
  than trusting it: a tab whose environment fails validation is still returned, without that
  environment, because losing the user's open tab is worse than losing an emulated viewport.
- `codebot-remote-servers-v1.json` is the list of joined servers (`crates/servers/src/store.rs`). Each write goes to
  the good copy `<file>.last-good` too. When the list is damaged or gone at the start, the damaged file is kept as
  `<file>.corrupt-<time>`, the good copy takes its place, and the main window tells the user (`servers:list-problem`,
  `server-list-banner.ts`). Without a good copy the list starts empty, and the servers of the account come back from
  the directory. A list of a newer version stays unchanged: it does not show, and no write replaces it.
- `~/CodeBot/Shared/Data/agent-data.db` is one SQLite file that holds every table the agents create
  for themselves, outside `codebot.db` and outside the migration runner. One file gives the agents
  one namespace and lets them join across each other's tables. Every agent can read and write every
  table; the `codebot_metadata` table records the agent that created each one, and that owner is the
  only agent allowed to drop or alter it. SQLite's own authorizer refuses the other cases, so the
  rule does not depend on reading the model's SQL. The agents own these schemas, so nothing copies
  or migrates them before a release, and a table stays when the agent that made it is deleted. The
  user deletes one from agent settings, which is the only way to remove a table whose owner is gone.
  CodeBot's own schema of the file (the `codebot_metadata` table) has a version in `PRAGMA
  user_version`. A file without one is version 1. The host refuses a file with a newer version, and
  changes nothing in it.
  The guidance the agents read ships as the managed skill `resources/managed-skills/codebot-data`,
  beside site hosting and the skill creator, so the always-on prompt only names the tools.
- Renderer signals and stores are projections for the current screen only. They are not durable
  state, and one concern is one record - a row of parallel signals over its fields lets a screen
  hold states the product does not have.
- The desktop conversation context owns one record per agent inside the keyed server scope.
  Page, read, runtime-message, and removal commands keep its fields together. Other domains cannot
  write its store. Automatic-read retry markers stay above that scope; composer drafts and
  in-flight attachments keep their existing controller lifetime. The conversation view scope
  composes behavior stores. Search requests, highlights, timers, and cleanup belong to the search store.

## Shared UI package

`@codebot/ui` owns the existing SolidJS primitives and their primitive stylesheet. Desktop,
web, and Storybook import this workspace directly. It has no dependency on the renderer,
Electron, account sessions, or host connections. Import `@codebot/ui/styles.css` after brand
tokens and include the package source in Tailwind scanning. App-specific styles remain in
the application. The desktop TypeScript project includes the package source for CI checks.

The package also owns prop-driven feature UI: the complete sidebar and its scoped interaction
stores, account login, server rail and invitation dialog, message rendering, composer
editor, attachment cards, preview renderers, agent setup, and reusable settings panels. Feature
exports use explicit subpaths such as `@codebot/ui/features/sidebar/Sidebar`. Shared display
models live at `@codebot/ui/data`. Source files are moved, not copied or re-exported from the
renderer. Tests remain in the renderer test harness and import the package directly.

The browser panel and live canvas also live in this package. Their typed `BrowserViewRuntime`
is required; the renderer supplies the desktop preload adapter or the web host adapter.
Shared sidebar activity and avatar mood functions use caller-supplied state. The conversation
stylesheet is exported as `@codebot/ui/features/conversation/conversation.css`; applications
import it in the same cascade position as the former renderer stylesheet. This file is an ordered
manifest of component styles in `features/conversation/styles/`. Preserve import order: later
surface and responsive rules override earlier component rules.

`@codebot/ui/features/marketplace/*` renders the Marketplace window: the Agents, Apps and Skills
tabs, and a page for each listing. It reads a typed `MarketplaceModel` and holds no data of its
own. The renderer's `marketplace-controller.ts` builds the model on the injected `MarketplaceCalls`,
and `MarketplaceModal` adds the connect and uninstall dialogs. `ConnectorsProvider` creates the
connector controllers once; a connector's app page shows `ConnectorDetailPanel` from them. Server
settings has no connector section.

`AgentSettingsPanel` owns the form draft, ordered save queue, avatar editor, and model controls.
Its renderer adapter owns persisted width and native memories, routines, skills, and tables,
which it supplies as content slots. `ConversationHeader` owns the header controls; its renderer
adapter owns context reads, capabilities, translations, and action error handling. Both shared
components receive typed props and callbacks. The shared-package Biome override rejects
application imports and direct desktop preload access. Boundary fixtures run with the focused
`scripts/ui-foundation-check.test.ts` test.

Desktop sidebar persistence stays in `sidebar-pins-storage.ts` and `sidebar-sections-storage.ts`.
The main conversation controller, application contexts, and platform adapters stay in the
renderer. Further extraction requires explicit runtime inputs for those dependencies. React
Native uses brand tokens and contracts, not these DOM components.
