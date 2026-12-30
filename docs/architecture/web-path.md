# Web path

The web path is the last backup path between a device and its host. It carries chat, live updates, small files and
control as normal secure web traffic: one WebSocket over HTTPS on port 443, through the user's own server. It is for
networks such as hotels where WebRTC finds no path.

State (2026-12-30): the shared protocol, the TypeScript session code and the server side exist, with tests. The
server side is off by default. No app uses the path yet. See [What comes next](#what-comes-next).

## Why it is necessary

| Network | Direct path | Relay (TURN over TLS, port 443) | Web path |
| --- | --- | --- | --- |
| Blocks UDP only | No | Yes | Not used |
| Permits only TCP 443 | No | Yes | Not used |
| Permits only web traffic through an HTTP proxy | No | Depends on the WebRTC library | Yes |
| Opens and checks TLS, and stops what is not HTTP | No | No | Yes, when the proxy permits WebSocket |
| Blocks the address of the relay | No | No | Yes |

An own TURN server on port 443 does not help in the last three rows, because TURN is not HTTP. Signal is already a
WebSocket on port 443 and works on these networks. The web path uses the same address, so it needs no new domain, no
new port and no public address for each computer.

A network that blocks Signal too stops the web path. A captive portal must be completed first.

## Start and end

| Step | What occurs |
| --- | --- |
| 1 | The device uses a direct path, then a relay, as now. A lost path gets its patient repair, as now |
| 2 | The device asks for the web path when a new WebRTC connection failed one time after the repair stopped, or when a first connection found no path in 15 s. It asks only when Signal and the host both have `web-path-v1` |
| 3 | The interface keeps its rules: `connecting` after 5 s, `offline` after 60 s. The web path is a normal `online` state. The connection details show "Web path" |
| 4 | On the web path, the device tries WebRTC in the background: after 30 s, then 1, 2, 5 and 10 minutes, then each 10 minutes, and at once after a network change |
| 5 | When WebRTC connects, the session moves to it (see below) and the web path closes |

The device never opens a web path for a host with the network route **Private network**. Such a host does not name the
capability, and closes a web path when the owner selects that route.

### The move back to WebRTC

The device opens one RTC data channel with the label `codebot-web-path-v1` and sends `resume` on it. The host answers with
`resume`, and both sides send again what the other side did not confirm. The old WebSocket closes after that. The session,
the sign-in, open requests and the event stream stay the same, so the workspace does not load again. The link keeps
this one data channel until the connection ends. The next new connection uses the normal data channels again.

The host accepts this channel only when the Signal session of the RTC connection is the session of the link. The keys
of the link then prove that both ends are the same as before.

## Parts

```mermaid
sequenceDiagram
  participant D as Device
  participant S as Signal (user's server)
  participant H as Host
  D->>S: web-path-open (signed-in Signal socket)
  S->>D: web-path-offer (path ID, token A)
  S->>H: web-path-offer (path ID, token B)
  D->>S: WebSocket /v1/web-path, web-path-join (token A)
  H->>S: WebSocket /v1/web-path, web-path-join (token B)
  S->>D: web-path-joined
  S->>H: web-path-joined
  D->>H: client-hello, host-hello (encryption opens)
  D->>H: auth-init ... auth-confirmed (host key is checked)
  D->>H: chat, events, files (encrypted)
```

| File | Content |
| --- | --- |
| `packages/contracts/src/signal-protocol/web-path.ts` | Capability, route, join messages, limits, close codes |
| `packages/contracts/src/signal-protocol/messages.ts` | `web-path-open`, `web-path-offer`, `web-path-refused`, `hello.capabilities` |
| `packages/contracts/src/team-protocol/web-path-v1.ts` | The bytes between the two devices |
| `packages/contracts/test-vectors/web-path-v1.json` | Fixed keys and the exact bytes, for the Rust code |
| `packages/team-client/src/web-path-noise.ts` | The handshake and the encryption |
| `packages/team-client/src/web-path-session.ts` | Order, flow control, confirmation, resume, for the device and the host |
| `remote/api/src/web-paths.ts` in CodeBot-Servers | The server side |

## Compatibility

- The apps name `web-path-v1` in `hello.capabilities`. An older Signal ignores the field.
- Signal names `web-path-v1` in `ready.capabilities` only when the server setting is on and the app named it. For a
  device, the current host must have named it too. Older apps get no new field and no new message.
- `web-path-refused` gives the reason: `off`, `host_unsupported`, `busy`, `data_limit` or `rate_limited`, and the time to
  wait.
- The close codes are in `WEB_PATH_CLOSE_CODES`. After `other_side_left`, `silent`, `unavailable` or a network error, the device opens
  a new path and resumes. After `data_limit` it waits for the next day. After `session_ended` it signs in again as now. After
  `replaced` it does nothing.
- A change of the bytes between the devices needs a new version number. The first byte of each message is the version.

## Messages

Each binary WebSocket message is one frame of at most 20 KiB. Numbers are big-endian.

| Frame | Bytes |
| --- | --- |
| `client-hello` | version, 1, link ID (16), Noise message 1 (32) |
| `host-hello` | version, 2, link ID (16), Noise message 2 (48) |
| `resume` | version, 3, link ID (16), received through (8) |
| `record` | version, 4, sequence (8), encrypted content |
| `unknown-link` | version, 5, link ID (16) |

The content of a record is: received through (8), channel (1), flags (1), and at most 16 KiB of data. Channel 1 is `rpc`, 2
is `events`, 3 is `files`. Channel 0 with no data is only a confirmation. Flag 1 is the last part of a message, flag 2 is
text. The messages inside are the same Team API v2 frames as on the data channels.

- **Order.** Records have one sequence for each direction. A record that came before is ignored. A gap or a changed record
  ends the link.
- **Priority.** `rpc` and `events` take turns. `files` gets a turn when nothing else waits, or after 8 other records.
- **Flow control.** A side has at most 256 KiB that the other side did not confirm. A confirmation goes with the next record,
  or alone after 150 ms or 64 KiB.
- **Resume.** Each side keeps what is not confirmed. After a break, both sides send `resume` and then the missing records, with
  the same bytes. `resume` is not encrypted, so it removes nothing: only an encrypted confirmation does. A wrong number
  ends the link.
- **Quiet lines.** Each side sends a confirmation after 25 s without traffic. Cloudflare closes a quiet WebSocket, and also
  closes WebSockets when it restarts its servers. A side that hears nothing for 60 s closes the WebSocket and opens a new one.
- **Host restart.** The host answers `unknown-link`. The device starts a new link and signs in again. A cut message is sent
  again with its `clientMessageId`, as after each new connection.

## What it carries

| Traffic | Web path |
| --- | --- |
| Chat, requests, control, live updates | Yes |
| Files | Up to 25 MiB for one file (`WEB_PATH_FILE_BYTES_LIMIT`). A larger file waits, and the app says why |
| Remote desktop (picture, sound, input) | No |
| Live browser view, browser egress, voice | No |

One message has at most 4 MiB, as a split into parts. A side keeps at most 8 MiB of messages that wait.

The reasons for the limits: each byte uses the home internet's upload, and the
[Cloudflare terms](https://www.cloudflare.com/service-specific-terms-application-services/) for the normal proxy do not permit
it to serve video and large files without a paid service for that.

## Security

**Encryption.** The devices use the Noise handshake `Noise_NN_25519_ChaChaPoly_SHA256`: X25519, ChaCha20-Poly1305 and
SHA-256, new keys for each link. The TypeScript code uses `@noble/curves`, `@noble/ciphers` and `@noble/hashes`. The
handshake is checked against a public Noise test vector.

**Host key.** The handshake alone does not say who the other side is, as DTLS in WebRTC does not. The existing sign-in
does: the host signs with the key that the devices already know, and the device signs with the key in its ticket. On WebRTC,
the signed text contains both DTLS fingerprints. On the web path, both places contain
`codebot-web-path-v1 <handshake hash>`. A server in the middle that opens the encryption has a different hash on each side,
so the signature is wrong and the device stops. Before `auth-confirmed`, both sides accept only sign-in frames.

| Danger | Answer |
| --- | --- |
| The server reads or changes content | It has no key. A changed record ends the link |
| The server opens the encryption in the middle | The signature of the host key does not match. It could see the `auth-init` ticket, which works one time and only with the key of the device |
| Replay of old records | The sequence is the nonce, and each link has new keys |
| A stolen path token | Each side has its own 256-bit token. It works one time, for 30 s. It is never in an address or a log. Without the keys, its owner sees only encrypted bytes |
| A removed member or an ended session | The path belongs to the Signal session. The same event that ends the Signal connection ends the path at once, and the host ends the session as now |
| An expired sign-in | The path ends at the end of the session |
| Too much traffic | Limits for each path, the server, each device and each account; see below |
| Too much memory | 384 KiB for each direction, then the path ends. A socket must join in 10 s, and one address has a limit of waiting sockets |

**What the server can still see:** the account, host and session, the IP addresses, the times, the direction, the size and
number of the messages, and whether a message is a handshake, a resume or a record. It does not see the kind of traffic, text,
file names or commands. Sizes and times can let someone guess what kind of work occurs. The server can always slow or stop the
path.

Cloudflare opens TLS in front of the server. It sees the same as the server, and the path tokens.

## Server limits

| Limit | Default |
| --- | --- |
| Paths at the same time | 32, and 8 for one account. A device has one; a new one replaces it |
| Speed | 4 Mbit/s for one path, 8 Mbit/s for all |
| Data for each day (UTC) | 1 GB for one device, 2 GB for one account. In memory; a server restart sets them to zero |
| New paths | 12 each minute for one device |
| Silence | 90 s |

The settings are in `remote/README.md` of CodeBot-Servers. `REMOTE_WEB_PATH` turns the path on.

## Load on the home internet

These numbers are calculated, not measured.

- A byte that a host at home sends to a hotel goes up two times when the server is in the same home: host to
  Cloudflare, and server to Cloudflare. It comes down one time. A byte from the hotel comes down two times and goes up one time.
- The header adds less than 1% to files. A short message gets 36 bytes, and the usual bytes of WebSocket, TLS and TCP.
- A quiet path uses about 1 MB each day.
- With the default limits, all web paths together use at most about 16 Mbit/s of upload. A 25 MiB file takes about 53 s at
  4 Mbit/s.

## What comes next

The five parts can run side by side. Part 5 joins them. Each part uses the test vectors or the TypeScript session as the other
side, so no part waits for another.

### 1. Rust link (Mac, Windows and Linux)

- New module `crates/team-webrtc/src/web_link/`: the frames, the handshake and the session of `web-path-v1.ts`, `web-path-noise.ts` and
  `web-path-session.ts`, for both sides. No network code.
- `ring` cannot load a fixed X25519 key, which the test vectors need. Use `x25519-dalek`, which is already in `Cargo.lock`, or
  `snow`. Use `ring` for ChaCha20-Poly1305 and SHA-256.
- Tests: `packages/contracts/test-vectors/web-path-v1.json`, both sides, and the cases of `scripts/web-path-protocol-e2e.ts`.

### 2. Host (Mac, Windows and Linux)

- A WebSocket client with `tokio-tungstenite` that joins with the host token and gives the bytes to the link.
- `crates/team-webrtc/src/host_gateway.rs`: take `web-path-offer`. Keep one link for each session. Answer `unknown-link` for others.
- `crates/team-webrtc/src/host_peer.rs`: `Binding` gets the web path text in both fields. `on_connected` keeps the session when the
  binding is the same, which is the resume. Hold a link without a WebSocket as long as a lost WebRTC client, with the same limit
  of 8.
- Do not send `disconnect` for a lost WebRTC client while its web path is open: it ends the path.
- End the link on a revoked session, a removed member and the route **Private network**. Refuse files above the limit.
- Linux: `crates/team-webrtc-native/src/signal.rs` reads the new messages, `peer.rs` names the capability in `hello` and accepts the
  `codebot-web-path-v1` data channel. Mac and Windows: the same in `src/renderer/src/features/team/team-webrtc.ts`, which passes
  the messages and the bytes of that channel to Rust and does nothing else with them.

### 3. Desktop as the device (Mac, Windows and Linux)

- `crates/servers/src/webrtc.rs`: the start rule, `web-path-open`, the retry times of `web-path-refused`, the binding in
  `begin_authentication`, the background WebRTC attempts and the move back.
- Do not send `disconnect` for the Signal connection while the web path is open: it ends the path.
- Desktop features that need other channels show that they are not available on this path. Connection details show "Web path".
- Uses the link from part 1. Until then, work against its interface.

### 4. Phone and web app

- `packages/team-client/src/remote-peer.ts`: the capability in `hello`, the start rule, `WebPathClientSession` with the WebSocket of the
  platform, the binding in `beginAuthentication`, `sendPayload` through the session, and the move back. `failPeer` must not end a peer that
  has a working web path.
- CodeBot-Phone: copy the shared packages, add `@noble/ciphers` and `@noble/curves` to its catalog, and give `randomBytes` from
  `expo-crypto`. Close the WebSocket when the app goes to the background and resume on the return.
- Tests: extend the fake host of the phone connection tests with `WebPathHostSession`.

### 5. Test of the whole path

- A local Signal with `REMOTE_WEB_PATH=on`, a real host and a real device, with UDP and the relay blocked: chat, a cut WebSocket, a file, a
  revoked session, and the move back to WebRTC.
- Measure the upload, and check the path one time through the real tunnel before the setting goes on for the user.

The part that turns the path on in an app also updates `PRIVACY.md` and adds a release note. No app sends data on this path yet,
so this version changes neither.

Release order: the server (off), the apps, then the setting. Each step alone changes nothing for older versions.
