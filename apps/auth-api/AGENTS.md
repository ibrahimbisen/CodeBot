# `apps/auth-api`

## CodeBot account service (`src/bun`)

The Bun entry (`src/bun/server.ts`) is the service that CodeBot runs; see `docs/codebot/account-service.md`.
- `src/bun` must not import `cloudflare:workers` or `server/request-auth.ts`. The kept TanStack route files
  (list in `src/bun/routes/remote-access.ts`) run unchanged: `src/bun/compat` replaces `request-auth`,
  `source-ip` and `@tanstack/solid-router` for them with `Bun.plugin` `build.module`. Add a route by naming its file
  there, and add each helper that it imports to `compat/request-auth.ts`.
- Login and the disabled-user check are in `src/bun/login`. With no identity provider set, the service keeps its own
  accounts (email and password, `LoginService.ownSubmit`, page `/login`, test `test:account-own-login`). Every authenticated request passes
  `AccountGuard`. Tests: `test:account-login`, `test:account-user-disabled`, `test:account-remote-access`,
  `test:account-signal`. They use `scripts/oidc-mock-server.ts`; do not call a real provider.
- People and chat invitations: `src/bun/people`, `src/bun/invitations`, page `/join`. Chat SQL in
  `server/remote-control-plane.ts` runs only with the option `chatInvitations`, because the upstream Worker has no such
  tables. An answer must never show if an email has an account. Tests: `test:account-chat-invitations`,
  `test:account-people-access`, `test:account-join-page`, `test:account-push`.
- Everything that ends the access of an account (a block, a new password, a new secret key, a deleted account) uses
  `endAccessStatements` in `src/bun/login/end-access.ts`. Add a new kind of session, ticket or link there.
- The administrator's commands are in `src/bun/admin.ts` (work in `account-admin.ts`), the backup command in
  `src/bun/backup.ts` (guide: `remote/BACKUP.md` in CodeBot-Servers). Test: `bun run --cwd apps/auth-api test:safety`.
- CodeBot tables go in `migrations-codebot/`, never in `migrations/`.
- Marketplace: read routes, downloads, install receipts and skill publishing (`MARKETPLACE_ROUTE_FILES`; auto-approved,
  Community, owner only; no agent publishing, no admin routes), bundles in
  `<data>/blobs/skills`, catalog seed `src/bun/marketplace-seed.ts`, test `test:account-marketplace`.
- The member limit is fixed at 1,000: the account service has no plans.

## Upstream Worker notes

The Cloudflare Worker behind accounts, avatars, host configuration, memberships, invitations and
logical sessions. It never holds chats, files or commands.

## Mobile development over LAN

`dev-network-access.ts` restricts which routes a phone can reach through the Vite dev server.
When wiring mobile account features, check this allowlist as well as the API handler. Profile,
avatar reads/writes and account-session list/revocation must be reachable; their handlers still
enforce authentication. Keep desktop-only sign-in/ticket routes blocked and extend
`test/dev-network-access.test.ts` with both allowed paths and nearby paths that must stay denied.

## D1 migrations run before the Worker that needs them

`migrations/` is a second, unrelated database to the user's SQLite in `src/backend`. CI applies
these migrations **before** deploying the new Worker, so for the length of that gap the old Worker
is running against the new schema. Every migration must be backward compatible with it: adding a
`NOT NULL` column without a default, renaming one, or dropping one the deployed Worker still reads
takes production down between the two steps.

One that cannot be backward compatible needs a test proving the old Worker tolerates the new schema,
or a two-step release — expand the schema, deploy the Worker that uses it, then contract in a later
change.

This is a different rule from the one in `src/backend/AGENTS.md`. There, migrations are irreversible
because they run on the user's own machine with no backup; here they are reversible but *raced*.

## Worker runtime callbacks

Wrap global `fetch` when storing it in a service or dependency object:
`(input, init) => fetch(input, init)`. Passing the bare function and later calling
`dependencies.fetch(...)` changes its receiver and throws `Illegal invocation` in workerd,
even when Node tests pass. The remote account-event outbox covers this receiver constraint;
keep profile and session notifications on the signed Signal path without polling.

Profile writes await only the durable outbox insert. Schedule Signal delivery with Worker
`waitUntil`, and bound each webhook request with a timeout so a slow Signal cannot turn a
successful profile save into a client timeout. Failed delivery stays in the existing retry outbox.
