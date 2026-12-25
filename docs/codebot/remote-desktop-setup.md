# Remote desktop: set-up guide

With remote desktop you see and control the screen of one of your computers from another computer, like
Chrome Remote Desktop, from inside CodeBot. This guide is for a home server with Debian and Docker.

## What you need

Each computer signs in to your own account service. The account service gives the computers short
tickets, and Signal uses the tickets to connect them. The picture then goes directly between the two
computers. Choose one of two ways for the network:

| | A. Tailscale (simple) | B. Cloudflare Tunnel and TURN |
| --- | --- | --- |
| Works from | Devices in your tailnet only | Any network, also for people who do not use Tailscale |
| Router ports | None | UDP and TCP 3478, TCP 5349 and a small UDP range |
| DNS | None (Tailscale names) | `account`, `signal` and `turn` names in Cloudflare |
| Relay when no direct path | Tailscale does it (DERP) | Your TURN server (coturn) |

The services are the same for both: `remote/compose.home.yaml` starts the account service, Signal and TURN
in Docker. Each service listens on `127.0.0.1` only; Tailscale or the tunnel takes the traffic to them.

The account service uses your Nextcloud for sign-in. See [account-service.md](account-service.md),
step 1, for the Nextcloud client.

## 1. Server: common steps

Do these on the home server.

1. Get the code of the release that your computers use:

   ```sh
   git clone https://github.com/ibrahimbisen/CodeBot.git /opt/codebot
   cd /opt/codebot
   ```

   Install Bun (https://bun.sh) to run the helper commands.

2. Make the keys of the account service:

   ```sh
   bun install --frozen-lockfile --ignore-scripts
   bun run --cwd apps/auth-api keys
   ```

   Keep the printed values secret and make a backup of them.

3. Copy `apps/auth-api/.env.example` to `remote/account.env` and fill it:
   - `ACCOUNT_PUBLIC_URL`: the HTTPS address of the account service (see 2A or 2B).
   - `ACCOUNT_SECRET_KEY`, `REMOTE_TICKET_KEY_ID`, `REMOTE_TICKET_PRIVATE_JWK`, `REMOTE_TICKET_PUBLIC_JWKS`:
     the values of step 2.
   - `OIDC_ISSUER_URL` (or `NEXTCLOUD_URL`), `OIDC_CLIENT_ID`, `OIDC_CLIENT_SECRET`: your Nextcloud client.
     Its redirect address is `<ACCOUNT_PUBLIC_URL>/v1/auth/oidc/callback`.
   - `REMOTE_SIGNAL_URL`: the `wss://` address of Signal (see 2A or 2B), ending in `/v1/signal`.
   - Leave `REMOTE_AUTH_WEBHOOK_URL`, `ACCOUNT_LISTEN_HOST`, `ACCOUNT_PORT` and `ACCOUNT_DATA_DIR` as they are.
     The compose file sets them.

4. Copy `remote/home.env.example` to `remote/.env.home` and fill it:
   - `REMOTE_AUTH_WEBHOOK_SECRET`: the value of step 2.
   - `REMOTE_SESSION_SECRET`, `REMOTE_METRICS_TOKEN`, `TURN_SHARED_SECRET`: a new secret for each one
     (`openssl rand -base64 48`).
   - `TURN_DOMAIN`, `TURN_PUBLIC_IP`: see 2A or 2B.
   - `TURN_TLS_DIR`, `TURN_TLS_CERT_FILE`, `TURN_TLS_KEY_FILE`: the folder with the TLS certificate and key of
     `TURN_DOMAIN` for TURN over TLS on port 5349 (see 2B). For 2A, or to run without TURN over TLS, set
     `TURN_TLS_DISABLED=true`.
   - If port 3100, 8081 or 9642 is already in use on the server, change `ACCOUNT_LOCAL_PORT`,
     `SIGNAL_LOCAL_PORT` or `SIGNAL_HEALTH_PORT`.

5. Start the services and check them:

   ```sh
   bun run remote:home:up
   curl -fsS http://127.0.0.1:3100/health/ready
   curl -fsS http://127.0.0.1:8081/health/ready
   curl -fsS http://127.0.0.1:8081/health/turn
   ```

   `bun run remote:home:logs` shows the logs. `bun run remote:home:down` stops the services; the account
   data stays in the Docker volume `account-data`.

## 2A. Network with Tailscale

1. Install Tailscale on the server and on each computer and phone, and sign in to the same tailnet.
2. On the server, turn on HTTPS for the tailnet (Tailscale admin console > DNS > HTTPS certificates), then
   publish the two services in the tailnet:

   ```sh
   sudo tailscale serve --bg --https=443 http://127.0.0.1:3100
   sudo tailscale serve --bg --https=8443 http://127.0.0.1:8081
   ```

3. Use the Tailscale name of the server, for example `homeserver.example-tailnet.ts.net`:
   - `ACCOUNT_PUBLIC_URL=https://homeserver.example-tailnet.ts.net`
   - `REMOTE_SIGNAL_URL=wss://homeserver.example-tailnet.ts.net:8443/v1/signal`
   - `TURN_DOMAIN=homeserver.example-tailnet.ts.net` and `TURN_PUBLIC_IP=<Tailscale IPv4 of the server>`.
     TURN is not used on this path, but the compose file needs the values.
   - `TURN_TLS_DISABLED=true`: no TLS certificate is necessary for TURN on this path.
4. In CodeBot on each computer that you want to control, open Settings > Mobile Connect > How devices
   connect and choose **Private network**. The badge "Tailscale found" shows that the computer is in the
   tailnet. With this choice the computer uses no STUN and no TURN: the picture goes directly between the
   Tailscale addresses (100.x.y.z) of the two computers, or through Tailscale's own relay when there is no
   direct path. Only devices in the tailnet (or on the same Wi-Fi) can connect to it.

Restart the services after a change to `remote/account.env` or `remote/.env.home`
(`bun run remote:home:up`).

## 2B. Network with Cloudflare Tunnel and TURN

The tunnel carries the account service and Signal (HTTPS and WebSocket). It cannot carry TURN, because TURN
uses UDP. So TURN needs a DNS-only name and open ports on the router.

1. In Cloudflare Zero Trust > Networks > Tunnels, use your tunnel (or make one) and add two public
   hostnames:
   - `account.example.com` > `http://localhost:3100`
   - `signal.example.com` > `http://localhost:8081`

   If cloudflared does not run on this server yet, put the tunnel token in `CLOUDFLARE_TUNNEL_TOKEN` and set
   `COMPOSE_PROFILES=tunnel` in `remote/.env.home`. Then the compose file also starts cloudflared.
2. In Cloudflare DNS, add an `A` record `turn.example.com` with the public IPv4 address of your home, with
   **Proxy status: DNS only** (grey cloud). A proxied (orange) name does not work for TURN.
3. On the router, forward to the server: UDP 3478, TCP 3478, TCP 5349 and the UDP range `TURN_MIN_PORT` to
   `TURN_MAX_PORT` (default 49160-49200). If the server has a firewall (ufw), open the same ports there.
   TCP 5349 is TURN over TLS: it lets a computer or phone on a network that allows only HTTPS-like traffic
   use the relay.
4. Set:
   - `ACCOUNT_PUBLIC_URL=https://account.example.com`
   - `REMOTE_SIGNAL_URL=wss://signal.example.com/v1/signal`
   - `TURN_DOMAIN=turn.example.com` and `TURN_PUBLIC_IP=<public IPv4 of your home>`.
5. Get a TLS certificate for `turn.example.com` and put it in `remote/turn-tls/` (the default
   `TURN_TLS_DIR`) as `fullchain.pem` and `privkey.pem`. The name is DNS only, so use a DNS challenge, for
   example with certbot and its Cloudflare plugin:

   ```sh
   sudo certbot certonly --dns-cloudflare --dns-cloudflare-credentials /root/cloudflare.ini -d turn.example.com
   sudo install -d -m 0755 remote/turn-tls
   sudo install -m 0444 /etc/letsencrypt/live/turn.example.com/fullchain.pem remote/turn-tls/fullchain.pem
   sudo install -o 65534 -g 65534 -m 0400 /etc/letsencrypt/live/turn.example.com/privkey.pem remote/turn-tls/privkey.pem
   ```

   coturn runs as the user `nobody` (65534) in its container, so that user must be able to read the key.
   Repeat the two `install` lines after each renewal (a certbot `--deploy-hook` can do it). coturn reads the
   new certificate within 5 minutes; no restart is necessary. Without a readable certificate coturn does not
   start and says why in `bun run remote:home:logs`.
6. If your home IPv4 address changes, change `TURN_PUBLIC_IP` and the `turn` DNS record, and start the
   services again. A dynamic DNS client can update the record.

Notes:

- `REMOTE_SIGNAL_IDLE_SECONDS=40` makes Signal ping a quiet connection before Cloudflare closes it
  (Cloudflare closes a WebSocket with no traffic after about 100 seconds).
- With `TURN_TLS_DISABLED=true`, Signal gives no `turns:` address and coturn does not listen on 5349.
  Networks that allow only HTTPS can then fail to relay.
- A computer in your home that uses `turn.example.com` needs a router that supports NAT loopback (hairpin).
  At home the computers normally connect directly, so this matters only when a direct path is blocked.

## 3. App settings on each computer

1. Install CodeBot from the GitHub release.
2. Settings > Profile > Account service: enter the `ACCOUNT_PUBLIC_URL`, save, and choose **Sign in**. Sign in
   with your Nextcloud user. Use the same user on all your computers.
3. Server Settings > Hidden features > **Remote desktop** is on by default. Server Settings > Remote desktop
   access:
   - **Who can control this computer**: "Only the owner" is the default. Choose "Owner and admins" or "All
     members" only for people you trust.
   - **Ask on this computer**: when on, a person at this computer must accept each session of another person.
     The owner is not asked. Leave it off for a computer that nobody sits at.
   - **Stop all remote control** ends every session at once.
4. Give the operating system permissions (next section), then select **Check again** and **Test on this
   Mac** (or this computer) in the Remote desktop access panel.
5. On the other computer, open the server rail, choose the computer, and open its desktop.

## 4. Permissions on each computer that you control

Only the computer that you control (the host) needs these. Nothing here installs a driver or a system
service.

### macOS

- System Settings > Privacy & Security > **Screen Recording**: turn on CodeBot (macOS can also list
  `Sunshine`; turn on the one that the prompt names). If Sunshine is not in the list, select **Show Sunshine in
  Finder** in the app and add `Sunshine.app` with **+**.
- System Settings > Privacy & Security > **Accessibility**: the same, for mouse and keyboard control.
- Allow **Local Network** if macOS asks, so that computers on the same network can connect directly.
- A user must be logged in. The login window and a locked screen cannot be controlled.
- The release builds are not notarized today. Without a Developer ID signature a new version can make macOS
  ask for the two permissions again after an update.

### Windows

- No permission list. CodeBot captures the screen and sends the input itself; it installs no driver and no
  system service.
- A user must be logged in. The monitor can be off, asleep or not connected: when the normal capture (Desktop
  Duplication) gives no picture, CodeBot uses Windows.Graphics.Capture. The log line `remote screen: ready` names
  the method. Set `CODEBOT_REMOTE_CAPTURE=graphics` to use only the second method. When Windows has no display at
  all, the viewer says so; then use an HDMI or DisplayPort dummy plug.
- The video comes from the encoder of the graphics card that drives the selected monitor (NVIDIA NVENC, AMD AMF,
  Intel Quick Sync). Without one, CodeBot uses the software encoder of Windows, which uses more CPU. The details
  of the viewer and the log (`remote screen:` lines) name the card and the encoder. Set
  `CODEBOT_REMOTE_SOFTWARE_ENCODER=1` to force the software encoder.
- With two graphics cards, connect the monitor (or the dummy plug) to the card that must show and encode the
  program. Windows draws a program on the card that drives its monitor fastest.
- Windows does not let a normal program see or control UAC prompts, the lock screen or the sign-in screen. The
  owner of the PC can turn on a separate part for this: Server Settings > Remote desktop > "Allow access when this
  computer is locked", at the PC itself, with an administrator. Only the owner can then see and control these screens
  and send Ctrl+Alt+Del. Without it, the viewer shows a message until a person at the PC answers the prompt. See
  [windows-lock-screen.md](windows-lock-screen.md). Windows with administrator rights on the normal desktop do not
  take the mouse and the keyboard.
- The wheel sends small turns. Set `CODEBOT_REMOTE_WHEEL=steps` when a program needs whole wheel steps.
- The left Command key of a Mac is Control on the PC. The right Command key is the Windows key.

### Linux

- The desktop must be an **X11** session (on the login screen choose "Ubuntu on Xorg" or similar). Wayland
  is not supported; the panel shows "Needs an X11 session".
- Install the libraries of the runtime once:

  ```sh
  sudo apt install libcap2 libcurl4t64 libevdev2 libglib2.0-0t64 libnuma1 libpulse0 libssl3t64 libva2 \
    libx11-6 libxcb-shm0 libxcb-xfixes0 libxcb1 libxfixes3 libxrandr2 libxtst6
  ```

  On older releases the names can have no `t64` ending.
- Linux encodes the picture in software, so it uses more CPU than macOS and Windows.

## Limits today

- One monitor at a time, no sound, no lock or login screen (other work is on these).
- Not tested with a real Nextcloud and not on the real home server. The Docker stack is tested in CI with a
  mock identity provider (`bun run test:remote-home-stack`, workflow "Remote home stack").
