# CodeBot account service

The account service runs on the home server. It is the code of `apps/auth-api`, started as a Bun process
with a SQLite database. By default it keeps its own accounts: users create an account and sign in with an
email address and a password on the pages of the service (see "Own accounts"). An OpenID Connect provider,
for example Nextcloud, is optional. Signal and TURN (`remote/`) are the other two
services that remote access needs. Nothing here calls a server that the upstream project runs, and no part
of it needs Cloudflare.

For a home server with Docker, `remote/compose.home.yaml` runs the account service, Signal and TURN together
(with Tailscale or a Cloudflare Tunnel in front). The short guide is
[remote-desktop-setup.md](remote-desktop-setup.md); this page explains each part.

Decision D8 sets this design. PRD items: 11.1, 11.2, 11.3, 11.4, 11.5, 11.6 (service part), 3.7 (service
part) and 20.9 (service part).

## Own accounts (default)

With no `OIDC_ISSUER_URL` and no `NEXTCLOUD_URL`, the service keeps its own accounts.

- `/v1/auth/config` answers `{"login":{"kind":"password","providerName":null,"signUp":true}}`.
- `/v1/auth/oidc/start` gives the address of the sign-in page of the service (`/login?state=...`). With
  `"screen":"create-account"` in the request, the page opens on "Create a CodeBot account". The page has a link to
  the other form. The app flow (loopback redirect, `/v1/auth/oidc/exchange`) and the device flow (`/device`) do not
  change.
- A new account needs an email address, a password of at least 8 characters (twice) and an optional name. The
  service does not send email, so it does not check the address. It stores an argon2id hash of the password
  (`account_passwords`, migration `migrations-codebot/0002_account_passwords.sql`). The identity of the account is
  `codebot:own-account` with the user ID; the access check of the identity provider does not apply.
- Limits for each 15 minutes: 30 form posts and 10 new accounts for each network address, 10 sign-in attempts for one
  email address from one network address, and 50 for one email address from all network addresses together that did
  not sign in to the account in the last 90 days. The limit of 50 does not count or stop an address that did, so other
  people cannot keep the person out there. `account_known_addresses` (migration
  `0009_known_sign_in_addresses.sql`) holds a keyed hash of these addresses, never the address. A wrong password and
  an unknown email address get the same answer.
- `ACCOUNT_SIGN_UP=false` stops new accounts. Existing accounts can still sign in.
- There is no "forgot password" (no email). The administrator sets a new password or deletes an account:

  ```sh
  printf '%s\n' "$NEW_PASSWORD" | bun run --cwd apps/auth-api admin set-password --email person@example.com
  bun run --cwd apps/auth-api admin delete-account --email person@example.com
  ```

  A new password ends all sessions of the account, so each device must sign in again. A computer that shares its
  CodeBot stops when its session ends: it is not reachable until somebody signs in on it. Do not set the password of
  your own account from far away when you need such a computer. A deleted account also deletes its servers: the
  members lose the connection.

  `ACCOUNT_DATA_DIR` must be set. In the home stack: `docker exec -i codebot-home-account-1 bun src/bun/admin.ts ...`.
- In-app sign-in (no browser): `POST /v1/auth/password/sign-in` with `{"email","password"}` and
  `POST /v1/auth/password/sign-up` with `{"email","password","name"?}` answer `{"sessionToken","user"}`, the same
  answer as `/v1/auth/oidc/exchange`. A refusal is `{"error":{"code"}}` with `wrong_password` (401),
  `email_taken` (409), `sign_up_closed` (403), `rate_limited` (429), `account_disabled` (403), `password_short`,
  `email_invalid` or `name_invalid` (400). The same limits, password hashes and `ACCOUNT_SIGN_UP` apply. A request
  with `X-Forwarded-Proto: http` gets `https_required`. `/v1/auth/config` names the routes in `login.inApp`
  (`signUp` is null when sign-up is off) and gives `login.passwordMinLength`. The Mac app shows its own sign-in form
  in Settings > Profile when `login.inApp.signIn` is there, and opens the browser only for a server with an
  identity provider or an older server. A later email-code step can answer `202` with a challenge from the same
  routes; clients that do not know it show "The sign-in did not finish". A body that also has
  `"deviceId"` (UUID v4), `"deviceName"` and `"platform"` (`ios`, `android` or `unknown`) gets a mobile session, the
  same kind as `/v1/auth/oidc/exchange` with a device: `/v1/mobile-auth/session` and the computer list accept it, and a
  new sign-in of the same device ends the old session. The browser extension signs in this way.
- `admin directory-owner --email person@example.com` prints the account ID for `ACCOUNT_DIRECTORY_OWNER_ID` (see
  "People and chat invitations"). It changes nothing.
- `bun run test:account-own-login` checks the pages, both flows, the in-app routes and the admin command.

## With an identity provider (optional)

- Users sign in with their Nextcloud user name and password. The service never sees the password: Nextcloud
  shows its own sign-in page (OpenID Connect or the Nextcloud OAuth2 app).
- It keeps accounts, hosts, memberships, invitation links, logical sessions and phone sessions for remote
  access, and signs the short tickets that Signal accepts.
- It asks Nextcloud about each signed-in user on a timer and before each request, and ends the access of a
  user that Nextcloud removed or disabled.
- It sends signed events to Signal when access ends, so Signal closes the sockets of that user.

There is no email-code sign-in, no company sign-in, no SCIM, no invitation by email, no billing and no
hosted server. A request to one of these paths gets 404. Invitations are links that the owner copies from the
app. A link made for an email works only for the account with that email. An invitation to a chat can also show in the
app of the invited person (see "People and chat invitations"); the service still sends no email. There is no plan limit: a host can have up to 1,000 members.

## Parts and ports

| Part | Where it runs | Port | Public |
| --- | --- | --- | --- |
| Account service (`apps/auth-api`) | Bun process | 3100 (set `ACCOUNT_PORT`) | Behind your reverse proxy at `https://account.example.com` |
| Signal (`remote/api`) | Docker | 443 or 8081 behind a proxy | `wss://signal.example.com/v1/signal` |
| TURN (coturn, `remote/coturn`) | Docker, host network | UDP and TCP 3478, TCP 5349, UDP 16384-65535 | `turn.example.com` |
| Nextcloud | Your existing install | 443 | `https://cloud.example.com` |

Use your own names in place of `example.com`. The account service needs HTTPS in front of it (`ACCOUNT_PUBLIC_URL`
must be `https://`; a loopback `http://` address is allowed for tests).

## 1. Nextcloud (optional)

Skip this step for own accounts. Use one of two ways. Both give a refresh token, which the disabled-user check needs.

### OpenID Connect (preferred)

1. Install the Nextcloud app that makes Nextcloud an OpenID Connect provider (the "OpenID Connect Identity
   Provider" app, id `oidc`).
2. In Administration settings > Security > OpenID Connect clients, add a client:
   - Name: CodeBot
   - Redirect URI: `https://account.example.com/v1/auth/oidc/callback`
   - Type: confidential
3. Copy the client ID and the secret.
4. Set `OIDC_ISSUER_URL` to the issuer of the provider. The service reads `<issuer>/.well-known/openid-configuration`.
   If your install keeps the endpoints elsewhere, set `OIDC_AUTHORIZATION_ENDPOINT`, `OIDC_TOKEN_ENDPOINT`,
   `OIDC_USERINFO_ENDPOINT` and `OIDC_JWKS_URI` instead.

### Nextcloud OAuth2 app

1. In Administration settings > Security > OAuth 2.0 clients, add a client with the redirect URI
   `https://account.example.com/v1/auth/oidc/callback`.
2. Set `NEXTCLOUD_URL=https://cloud.example.com` (not `OIDC_ISSUER_URL`). The service uses
   `/apps/oauth2/authorize`, `/apps/oauth2/api/v1/token` and `/ocs/v2.php/cloud/user`.

Set `OIDC_ISSUER_URL` or `NEXTCLOUD_URL`, not both. The login is refused when the provider gives no refresh
token (`refresh_token_missing`).

The tests use a mock provider that follows both ways (`scripts/oidc-mock-server.ts`). They did not run against
a real Nextcloud. Try one sign-in and one disable on your own server after the first start (step 5).

## 2. The account service

You need [Bun](https://bun.sh) on the server and a checkout of the CodeBot release that you run.

1. Make the keys and secrets:

   ```sh
   bun run --cwd apps/auth-api keys
   ```

   The command prints `ACCOUNT_SECRET_KEY`, the ticket key pair (`REMOTE_TICKET_KEY_ID`,
   `REMOTE_TICKET_PRIVATE_JWK`, `REMOTE_TICKET_PUBLIC_JWKS`) and a value for `REMOTE_AUTH_WEBHOOK_SECRET`.
   Keep them secret and back them up. `ACCOUNT_SECRET_KEY` encrypts the stored refresh tokens.

2. Copy `apps/auth-api/.env.example` to `/etc/codebot/account.env` and fill it. The file has no comments; the
   names are:

   | Name | Meaning |
   | --- | --- |
   | `ACCOUNT_PUBLIC_URL` | Public HTTPS address of the service, no path |
   | `ACCOUNT_LISTEN_HOST`, `ACCOUNT_PORT` | Where the Bun process listens (default `127.0.0.1:3100`) |
   | `ACCOUNT_DATA_DIR` | Folder for `account.sqlite`, avatar files and `instance.lock`. Only one process may use it |
   | `ACCOUNT_TRUST_PROXY` | `true` when a reverse proxy sets `X-Forwarded-For` |
   | `ACCOUNT_SECRET_KEY` | At least 32 bytes. Do not change it (see "Secret key") |
   | `OIDC_*`, `NEXTCLOUD_URL` | Nextcloud login (step 1) |
   | `REMOTE_TICKET_*` | Ticket signing key pair |
   | `REMOTE_SIGNAL_URL` | The Signal address that tickets name: `wss://signal.example.com/v1/signal` |
   | `REMOTE_SIGNAL_HOMES` | Optional list of Signal machines for more than one Signal |
   | `REMOTE_AUTH_WEBHOOK_URL`, `REMOTE_AUTH_WEBHOOK_URLS`, `REMOTE_AUTH_WEBHOOK_SECRET` | Where the signed access events go (Signal `/internal/auth-events`) |
   | `ACCOUNT_REVALIDATE_SECONDS` | How often the service asks Nextcloud about each active user (default 300) |
   | `ACCOUNT_TICKET_FRESHNESS_SECONDS` | A request after this age since the last confirmation asks Nextcloud first (default 60) |
   | `ACCOUNT_REVALIDATE_GRACE_SECONDS` | How long a user keeps access while Nextcloud does not answer (default 86400) |
   | `ACCOUNT_LOGIN_FLOW_SECONDS` | Life of a pending sign-in (default 600) |
   | `ACCOUNT_REPLACE_SECRET_KEY` | `true` once, to accept a new secret key (see "Secret key") |
   | `ACCOUNT_MINIMUM_VERSION_*` | Optional minimum app versions |
   | `ACCOUNT_DIRECTORY_OWNER_ID` | Optional account ID that sees all accounts (see "People and chat invitations"). Empty: nobody does |
   | `APNS_PRIVATE_KEY`, `APNS_KEY_ID`, `APNS_TEAM_ID`, `APNS_TOPIC` | Optional Apple push key for iPhones (see "Push to iPhones") |
   | `CODEBOT_LOG_LEVEL` | `debug`, `info`, `warn` or `error` |

3. Start the service. A value in the process environment wins over the file:

   ```sh
   ACCOUNT_ENV_FILE=/etc/codebot/account.env bun run --cwd apps/auth-api serve
   ```

   The service applies the database migrations at start. It writes one line of log for each event, and it
   never logs a token, a secret or a password. Stop it with SIGINT or SIGTERM; it ends the open requests and
   background tasks first.

4. Run it as a service. Example systemd unit:

   ```ini
   [Unit]
   Description=CodeBot account service
   After=network-online.target

   [Service]
   User=codebot
   WorkingDirectory=/opt/codebot
   Environment=ACCOUNT_ENV_FILE=/etc/codebot/account.env
   ExecStart=/usr/local/bin/bun run --cwd apps/auth-api serve
   Restart=on-failure

   [Install]
   WantedBy=multi-user.target
   ```

   Put a reverse proxy in front for TLS. Example for Nginx:

   ```nginx
   server {
     listen 443 ssl;
     server_name account.example.com;
     location / {
       proxy_pass http://127.0.0.1:3100;
       proxy_set_header Host $host;
       proxy_set_header X-Forwarded-For $remote_addr;
       proxy_set_header X-Forwarded-Proto https;
     }
   }
   ```

5. Check the service. Both commands must return 200:

   ```sh
   curl -fsS https://account.example.com/health/ready
   curl -fsS https://account.example.com/.well-known/jwks.json
   ```

   Then sign in once with a Nextcloud user. Disable that user in Nextcloud and check that its access ends
   within `ACCOUNT_REVALIDATE_SECONDS`.

## 3. Signal and TURN

Signal relays the WebRTC set-up and gives each peer short TURN credentials. coturn relays the media when a
direct connection is not possible. Both run from `remote/compose.yaml`. The full guide is
[remote/README.md](https://github.com/ibrahimbisen/CodeBot-Servers/blob/main/remote/README.md); these are the steps for this set-up.

1. DNS: `signal.example.com` and `turn.example.com` point to the server. Open TCP 443, TCP and UDP 3478, TCP 5349
   and UDP 16384-65535 (the relay range).
2. Copy `remote/.env.example` to `remote/.env.self-hosted` and set:
   - `SIGNAL_DOMAIN`, `TURN_DOMAIN`, `TURN_PUBLIC_IP`, `ACME_EMAIL`. The `acme` container gets the
     certificates with a DNS challenge. `ACME_DNS_PROVIDER` is `cloudflare` by default; any
     [lego DNS provider](https://go-acme.github.io/lego/dns/) works if you also give its variables to the
     `acme` service. If a reverse proxy on the server already holds the certificates, set
     `REMOTE_TLS_DISABLED=true` and the proxy values that `remote/README.md` names.
   - `REMOTE_TICKET_JWKS_URL=https://account.example.com/.well-known/jwks.json`. Or give the public key set
     with `REMOTE_TICKET_PUBLIC_JWKS`, so that Signal needs no request to the account service.
   - `REMOTE_CONTROL_PLANE_URL=https://account.example.com`.
   - `REMOTE_AUTH_WEBHOOK_SECRET`: the same value as in the account service.
   - `REMOTE_SESSION_SECRET`, `TURN_SHARED_SECRET`, `REMOTE_METRICS_TOKEN`: new secrets (`openssl rand -base64 48`).
   - Leave the Slack, GitHub, Discord and Telegram values empty. They need apps that only the upstream project owns.
3. Start and check:

   ```sh
   bun run remote:up
   bun run remote:check
   curl -fsS https://signal.example.com/health/ready
   curl -fsS https://signal.example.com/health/turn
   ```

4. In the account service, `REMOTE_SIGNAL_URL=wss://signal.example.com/v1/signal`,
   `REMOTE_AUTH_WEBHOOK_URL=https://signal.example.com/internal/auth-events` and the same
   `REMOTE_AUTH_WEBHOOK_SECRET`. Restart the account service.

4. Point the app at the services. In the desktop app open Settings > Profile > Account service, enter
   `https://account.example.com` and save it, then choose Sign in. The app opens your browser at the Nextcloud
   sign-in page and returns to a loopback address of the app when you finish. The environment variable
   `CODEBOT_AUTH_API_URL` overrides the saved address (the field is then read-only). `bun run dev` sets it to its
   local API, so unset it there to test the address field.
   `CODEBOT_REMOTE_SIGNAL_URL=wss://signal.example.com/v1/signal` still comes from the environment.

   Sign-in is optional (decision D9, PRD 11.7). With no address saved the app makes no request to any account
   service and works with a local profile. Sign out returns to the local profile; the saved address stays. When
   Nextcloud disables the user, the next check of the service answers 401 and the app signs out.

A ticket for your Signal is signed with your key. A Signal that you do not run cannot accept it, and your
Signal accepts no ticket from another key set.

## Access ends when Nextcloud removes a user (PRD 11.5)

- The service stores the refresh token of each user, encrypted with `ACCOUNT_SECRET_KEY`.
- Every `ACCOUNT_REVALIDATE_SECONDS`, and before any request that is older than `ACCOUNT_TICKET_FRESHNESS_SECONDS`
  since the last confirmation, it uses the refresh token and reads the user at Nextcloud. A token that is
  revoked, a user that is missing and a user that is disabled all end the access.
- When access ends, the service marks the identity blocked, deletes the stored token, revokes every session and
  phone link of the user, ends the remote sessions, raises the `authEpoch` of the hosts that the user owns (so
  that they get no new ticket), and sends signed events to Signal. Signal closes the sockets of the user and the
  hosts at once.
- The user keeps the account record. When Nextcloud enables the user again, a new sign-in gives the same account
  back.
- When Nextcloud does not answer (network error, Nextcloud down), the access stays for
  `ACCOUNT_REVALIDATE_GRACE_SECONDS` after the last confirmation. After that, the service answers 503
  `identity_provider_unreachable` with `Retry-After`, and it does not block the account. Nothing is deleted.

## Secret key

`ACCOUNT_SECRET_KEY` encrypts the refresh tokens. The service writes a check value at the first start and
refuses to start with another key (exit code 78). If you lose the key, start once with
`ACCOUNT_REPLACE_SECRET_KEY=true` and the new key: every session ends, and each user signs in again and keeps the
same account. An account of an identity provider is blocked with the reason `key_replaced` until that sign-in; an
own account stays active. Then remove the variable.

An older release blocked own accounts too ("This account is disabled" with the correct password). Open them with
`admin unblock-account --all`, or `--email <address>` for one. The command changes only own accounts with the reason
`key_replaced`; it does not change the key check, and each person still needs the password.

## Data and backup

`ACCOUNT_DATA_DIR` holds `account.sqlite` (with `-wal` and `-shm` files while the service runs),
`blobs/avatars`, the Marketplace bundles `blobs/skills` and the built catalog `marketplace-catalog`. Back up the folder, `ACCOUNT_SECRET_KEY` and the ticket key pair. `bun run --cwd apps/auth-api backup --to <folder>`
makes a checked copy while the service runs and keeps the newest 14. Nothing starts it by itself: see
[Backup of the account data](https://github.com/ibrahimbisen/CodeBot-Servers/blob/main/remote/BACKUP.md).

Each hour the service deletes sessions, tickets and links that ended, and invitations that ended more than a day ago.
A chat or server invitation stays for 90 days, because its state shows in the app.

`/health/ready` answers 503 when the database cannot be written, for example on a full disk. `/health/live` does not
check the database.

## Who sees which data (PRD 11.6, service part)

A user sees and changes only the hosts where it has a membership, and only with the role of that membership
(owner, admin or member). Another user gets 403 or 404 on the host, its members, its invitations and its
sessions. A removed member loses the host. Chats and projects stay on the computer or host of the user; the
account service never holds them.

## Routes

The Bun router serves the kept routes of the upstream account API unchanged: the list is
`ROUTE_FILES` in `apps/auth-api/src/bun/routes/remote-access.ts`. The sign-in routes are new
(`/v1/auth/config`, `/v1/auth/oidc/start`, `/v1/auth/oidc/callback`, `/v1/auth/oidc/exchange`,
`/v1/auth/device/start`, `/v1/auth/device/poll`, `/device`, `/v1/auth/password/sign-in`,
`/v1/auth/password/sign-up`). The phone and the desktop use the device flow when
the app cannot open a browser.

## People and chat invitations

An invitation to a chat is a normal member invitation of the computer (`remote_invites`) with more data in
`chat_invitations` (migration `migrations-codebot/0003_chat_invitations.sql`). The contract is
`packages/contracts/src/chat-invitations.ts`; the code is in `src/bun/people` and `src/bun/invitations`.

| Route | What it does |
| --- | --- |
| `GET /v2/people` | The people that the caller may invite by account (see the rules below) |
| `GET /v2/people/access` | The owner only (`ACCOUNT_DIRECTORY_OWNER_ID`, others get 403): all accounts with their state |
| `PUT /v2/people/access` | The owner only: `{ "allowNew": true \| false }`, the switch "Allow new people automatically". 204 |
| `PUT /v2/people/:userId/access` | The owner only: `{ "state": "allowed" \| "waiting" \| "refused" }`. 204 |
| `GET /v2/chat-invitations/config` | The version, and if the service sends email (no sign-in) |
| `POST /v2/remote/hosts/:hostId/chat-invitations` | Invite an account ID or an email (owner or admin of the computer) |
| `GET /v2/chat-invitations/sent?chatKey=` | What the caller sent for a chat, one line for each person |
| `GET /v2/chat-invitations`, `POST .../seen` | The open invitations of the caller |
| `POST /v2/chat-invitations/:inviteId/accept`, `.../decline` | Answer, only for the invited account |
| `POST /v2/chat-invitations/claim` | Connect the invitation of a link to the caller |
| `GET`, `PUT`, `DELETE /v2/chat-invitations/blocks` | People who cannot invite the caller |
| `PUT`, `DELETE /v2/me/push-device` | The push address of a phone (phone session only). Body: `token`, `environment`, optional `kinds` |
| `GET /join` | The web page of an invitation link. The secret is after `#` and does not reach the service |

An invitation is cancelled with `DELETE /v2/remote/invites/:inviteId`. A change sends `account-servers-changed` to the
accounts that may know about it.

Rules that keep strangers out:

- Strangers can create an account. `ACCOUNT_DIRECTORY_OWNER_ID` names the owner of the list of people. With an owner,
  a new account is "waiting": it sees nobody and is in no list, but sign-in, its own computers and the links and cards
  that it gets work as before. The owner can allow new accounts at once
  (table `account_directory_settings`, off without a row; it changes no account that exists). The owner allows or refuses an account (table `account_access`; no row = waiting). An
  allowed account sees the allowed accounts and the owner, with name and email, and can invite them by ID. It gets no
  other right of the owner (`seesAllAccounts` stays owner only). The owner sees the allowed and the waiting accounts
  (marked `access: "waiting"`); a refused account is in no list. One statement (`peopleStatement`) decides all of this,
  also for an invitation by ID. A change shows at the next read; it ends no chat. Without an owner, nobody decides and a
  caller sees only people with whom the caller shares a computer, as before.
- An invitation by email gives the same answer with and without an account. The inviter sees `sent` until the person
  joins. "Seen" and "declined" do not show. The directory owner sees all states.
- The service does not check email addresses yet, so no account has a confirmed email. An email that somebody typed makes
  no card for an account with an unconfirmed email, at any age, also when the directory owner typed it. That person must
  open the link. The same check runs at accept by ID, so an account gets in only with a confirmed email or the link
  (`claimed_at`). The people list marks such an account `unconfirmed`. An invitation by account ID works.
- Only the invited account can accept by ID. All other calls get the same 404. The check runs again in the write.
- Limits: 30 invitations each day for an account, 50 open for a chat and for a computer. After a decline, the same inviter
  waits 24 hours; after 3 declines for a chat it ends. A person and a phone get at most 6 pushes in 15 minutes, with no
  name in the text.
- An account gets at most 30 cards each day from typed emails, 10 of them from one inviter, and no more while 100 are
  open. After that, only the link works. The inviter sees no difference. The directory owner has no such limit.
- Ended invitations are deleted after 90 days.

Way back: an older release runs on the new database. It writes one warning about the migration that it does not know.
Links that were sent still work.

## Push to iPhones

Notifications and Live Activities reach a phone with a closed app only through Apple's push service. The service sends
them when it has a push key of the Apple team that signs the phone app. Without a key, the push routes answer 503
(`notification_unavailable`, `live_activity_unavailable`), and the Live Activity changes only while the phone app is open.

1. At [developer.apple.com](https://developer.apple.com/account/resources/authkeys/list), with the team that signs the
   phone app, add a key with **Apple Push Notifications service (APNs)**, for the environment **Sandbox & Production**.
   Apple lets you download `AuthKey_<KEY_ID>.p8` only one time.
2. Put the settings in the environment file of the service. The key goes on one line, with `\n` for each line end:

   ```sh
   { printf 'APNS_PRIVATE_KEY=%s\n' "$(awk '{printf "%s\\n", $0}' AuthKey_<KEY_ID>.p8)"
     printf 'APNS_KEY_ID=<KEY_ID>\nAPNS_TEAM_ID=<TEAM_ID>\n'; } >> /etc/codebot/account.env
   ```

   `APNS_TOPIC` is the bundle ID of the phone app (default `run.codebot.mobile`).
3. Restart the service. The log says `Push to iPhones is on.`, or it names the setting that is wrong. A wrong setting
   does not stop the service.

An app from Xcode uses the sandbox address, and an app from TestFlight or the App Store uses the production address.
The phone names its address, and the same key works for both. The service does not log or store a push.
For invitations it stores the push address of each signed-in phone (`account_push_devices`). A phone app that shows
server invitations sends `kinds: ["chat", "server"]` with its address (column `server_invitations`, migration
`0007_push_device_server_invitations.sql`). A phone that does not send `server` gets pushes for chats only, because its
app shows no card for a server. The push has only `kind` (`chat-invitation` or `server-invitation`) and the invitation ID.

## Marketplace (Skills and Agents)

The service lists the CodeBot catalog of `marketplace/production-catalog` (`MARKETPLACE_ROUTE_FILES` in
`remote-access.ts`): the lists and filters of `/v1/skills/` and `/v1/marketplace/agents/`, details, icons, the
bundle downloads (signed in), install receipts and the own lists (`mine`). Skill publishing is on: a signed-in user
sends a skill (`POST /v1/skills/`), and it is listed at once as a Community skill (not Verified, no review). The
publisher owns the listing; only the owner can send a new version, change the photo choice (`PATCH`) or remove it
(`DELETE /v1/skills/<id>`). The service refuses a bundle over 10 MB, more than 200 files, a file type outside the text,
data, script and image list, an executable binary (ELF, Mach-O, Windows PE, or any NUL byte in a text file), an unsafe
path and a bad name. A user can have 5 skills and sends 5 uploads each minute. Agent publishing and the admin
routes are not served. Limits for each minute, in memory:
300 Marketplace requests for each network address and 30 install receipts for each account.

To load or update the catalog, build it and copy the output into the data folder:

```sh
bun run marketplace:build                       # out/marketplace-production/<version>
cp -R out/marketplace-production/v7 "$ACCOUNT_DATA_DIR/marketplace-catalog"
```

The service seeds it at start; `bun run --cwd apps/auth-api marketplace-seed` seeds it while the service runs
(home stack: `docker exec codebot-home-account-1 bun src/bun/marketplace-seed.ts`). A repeat with the same catalog
changes nothing. New listings are "Verified by CodeBot"; install counts, Featured and Verified stay on a repeat.
`bun run test:account-marketplace` checks all of this.

## Tests

All tests start the real service and a mock provider. They write `.codebot-build/<name>/report.json`.

| Command | What it checks |
| --- | --- |
| `bun run --cwd apps/auth-api test:safety` | New password, new secret key, deleted account, sign-in limits, clean-up, ready check, backup and restore |
| `bun run test:account-login` | Sign-in with the mock provider in both modes: redirects, PKCE, device flow, faults |
| `bun run test:account-user-disabled` | Encrypted token at rest, timer, check before a request, disabled and removed users, Signal events, grace time, secret key |
| `bun run test:account-remote-access` | Hosts, invitations, members with no plan limit, sessions, tickets, removed routes, isolation between users |
| `bun run test:account-marketplace` | Catalog seed (start, command, repeat), lists, filters, search, details, downloads, install receipts, skill publishing (checks, owner rules, unpublish), agent publishing off, rate limit |
| `bun run test:account-push` | The iPhone push relay with a mock of Apple's HTTP/2 service: headers, addresses, answers, missing and wrong keys, and the push of an invitation |
| `bun run test:account-chat-invitations` | People list, chat invitations, limits, blocks, attacks, and changes in the middle of an accept |
| `bun run test:account-join-page` | The page `/join` in a headless Chrome: states, HTML in names, headers, light and dark, narrow and wide |
| `bun run test:account-signal` | The real Signal service with the account service: tickets, TURN credentials, access ends when the user is disabled |
| `bun run --cwd apps/auth-api test` | Migrations, including the CodeBot chain `migrations-codebot/` |

## Limits that remain

- Not tested against a real Nextcloud.
- Push to iPhones needs your own Apple push key (see "Push to iPhones"). Push to Android (FCM) is not served.
- The Slack, Discord, Telegram and GitHub connectors need secrets that only the upstream project has. Their routes are
  not served.
- TURN over TLS (TCP 5349) in the home stack needs a certificate for the TURN name in `remote/turn-tls/`
  (see [remote-desktop-setup.md](remote-desktop-setup.md), 2B), or `TURN_TLS_DISABLED=true`.

## The Mac app (Rust)

The Mac app signs in with the same routes as the Electron app: `/v1/auth/oidc/start` and
`/v1/auth/oidc/exchange` with a loopback redirect (`http://127.0.0.1:<port>/company-sign-in`), then `/v1/me`.
Mobile Connect uses `/v1/mobile-auth/ticket` and `/v1/mobile-auth/link`, and the host registers with
`/v2/remote/hosts/register`. The service needs no change for the Mac app. What the Mac serves as a host
and what it cannot join yet is in [server-mode.md](server-mode.md#the-mac-app-rusttauri).
- Transfer of host ownership works by email and is not served.

### Invitations to a whole server

A server invitation is the same row as a chat invitation (`chat_invitations.kind = 'server'`, migration
`0006_server_invitations.sql`) on top of a normal `remote_invites` row. The owner or an admin chooses the role
(`member` or `admin`) in `remote_invites.role`; the invited person cannot change it. The name on the card is the
name of the server from `remote_hosts`, never text from the caller. The chat key is `server:<hostId>`.

| Route | What it does |
| --- | --- |
| `POST /v2/remote/hosts/:hostId/server-invitations` | Owner or admin. Body: `role` and `userId` or `email`. Same answer for an email with and without an account |
| `GET /v2/remote/hosts/:hostId/server-invitations` | Owner or admin. All server invitations of the host with their state |
| `GET /v2/chat-invitations?kinds=chat,server` | Without `kinds=server` an older app sees chats only |
| `GET /v2/chat-invitations/config` | Has `serverInvitations: true` |

Accept, decline, block, seen and cancel are the routes of chat invitations. The link route `claim` is for
chats only. All rules of chat invitations stay: only the invited account accepts, the same 404
for others, confirmed emails, daily limits, blocks and the list of allowed people.

