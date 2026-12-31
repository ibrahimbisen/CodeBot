# Web path

The web path is the last backup path between a device and its host. It carries chat, live updates, small files and
control as normal secure web traffic: one WebSocket over HTTPS on port 443, through the user's own server. It is for
networks such as hotels where WebRTC finds no path.

State (2026-12-30): the shared protocol, the TypeScript session code, the server side, the Rust link and the host side exist, with
tests. The server side is off by default. No device asks for the path yet, so no app uses it. See
[What comes next](#what-comes-next).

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
| 5 | When WebRTC connects and has its own full sign-in, the traffic moves to it (see below) and the web path closes |

The device never opens a web path for a host with the network route **Private network**. Such a host does not name the
capability, and closes a web path when the owner selects that route.

### The move back to WebRTC

A WebRTC connection never carries the link. The link stays on its WebSocket until a normal WebRTC connection, with its own
sign-in, is ready. So the two are never mixed:

| Step | What occurs |
| --- | --- |
| 1 | The link works. The device makes a normal WebRTC connection for the same Signal session, with the normal channels |
| 2 | The device gets a new ticket and does the full sign-in on the `rpc` channel of that connection. The signed text has the DTLS fingerprints of that connection, not the web path text |
| 3 | The host checks the ticket and the signature. It keeps the open session, with its event numbers and answers, because the session is the same |
| 4 | After `auth-confirmed`, each side sends what still waits, then the end record on the link (`finish()`). A file that is being sent continues on WebRTC from its last confirmed part |
| 5 | When the other side confirmed the end record, this side sends on the normal channels. So the other side already has all earlier data, and nothing changes its order |
| 6 | When both ends are confirmed, the device closes the WebSocket. Remote desktop, the live browser view and large files are available again |

The state stays `online`, open requests get their answer on the new channels, and the event numbers continue. So the workspace does
not load again. The two sides exchange the end records in about one round trip.

When the sign-in fails or the connection breaks before step 4, the device closes that WebRTC connection and stays on the link. A side
waits for the end record as long as confirmations or records arrive: at most 10 s without one, and at most 120 s in all. When the link ends before
that, the host keeps the session on the WebRTC connection that is signed in, and sends `event-reset` there. The device does the same: it keeps that
connection, sends its open requests again with the same request IDs, and closes both connections only when WebRTC does not work.

### Rules for the two connections

These rules are necessary, because Signal knows the link ID and can put itself in the middle of a WebRTC connection that has no own sign-in.

For the host:

1. Each connection has its own sign-in state. A signed-in link does not sign in a WebRTC connection, and a signed-in WebRTC connection does
   not sign in a link. The Signal session, the link ID and an open local session are not a proof.
2. On a WebRTC connection without its own full sign-in, the host accepts only `auth-init` and `auth-complete` on `rpc`. Any other data on
   `rpc`, and any data on `events`, `files`, `desktop`, `input` or another channel, closes that WebRTC connection. It does not end the link.
3. The full sign-in uses the DTLS fingerprints of that connection. The host never puts the web path text in the binding of a WebRTC connection,
   and never keeps a session because a binding is the same as that of a link.
4. `resume` never signs in a connection. It only says which records to send again, and only on a WebSocket of the web path. A data channel
   with web path frames is refused.
5. From the link, only data that opens with the keys of the link goes to the host peer. Before the sign-in on the link, only sign-in
   frames go to it.
6. A new link that is not signed in does not replace a signed-in link. The host keeps at most one signed-in link and one that is not
   signed in for each session. The newest one that is not signed in replaces the one before it. The signed-in link ends only when the
   sign-in on the new link succeeded. A link that is not signed in ends after 30 s.

For the device:

1. It sends only sign-in frames on a WebRTC connection or a link until it has checked the host signature for that connection's own binding.
2. It accepts data from a connection only after `auth-confirmed` on the same connection. Other data closes that connection, not the link.
3. It never sends `resume` or other web path frames on a WebRTC connection.
4. It keeps the signed-in link until the new connection is signed in and both end records are confirmed.
5. `resume` from the host is not a proof of the host. Only records that open with the keys of the link are.

### The host code

`crates/team-webrtc/src/host_peer.rs` has one sign-in state (`SignIn`) for the WebRTC connection and one for each link. Each has its own
connection number, binding and `signed_in`. `Route` says which connection carries the session:

| Route | Meaning |
| --- | --- |
| `Rtc` | The WebRTC connection, as without a web path |
| `Opening` | A connection has its proof. Data waits until `auth-confirmed` is sent on it |
| `Link` | The link. Data for remote desktop and input is dropped |
| `Moving` | The WebRTC connection is signed in, and the end records are on the way. Data waits |

- A sign-in on a new link closes the local session and a signed-in WebRTC connection before it opens the session again. The event numbers start
  again. Only a resume and the move back to WebRTC keep the session.
- A file that is being sent when the move starts continues on WebRTC from the last confirmed part. A file above the limit that was already
  being sent waits for WebRTC. A new one is refused, and the message gives the reason.
- Data that waits for a route belongs to one local session. It is never sent in another session or on a connection that is not signed in.
- One sign-in check runs at a time for each connection. A newer `auth-init` waits, and only the newest one is used.
- The host reads at most 16 MiB from a link that it did not use yet. Then it stops reading, so the flow control stops the device.
- An offer with another DTLS fingerprint is always another connection. The page closes the old one and makes a new one, also without a web path.
  An ICE restart keeps the fingerprint, so it keeps the connection.
- Signal keeps one connection ID for the WebRTC connection and the web path. So the end of the WebRTC connection must not end the peer of the page
  while a web path is open. These page messages do that:

| Message | Direction | Content |
| --- | --- | --- |
| `web-path-offer` | Page to Rust | The offer from Signal. The page then keeps the peer |
| `peer-connection-closed` | Page to Rust | The WebRTC connection of a kept peer ended. The peer stays |
| `release-peer` | Rust to page | No web path is open. It names the path ID of the last offer, so it does nothing after a newer offer. A peer without a WebRTC connection then ends |
| `close-connection` | Rust to page | Closes only the WebRTC connection of the peer. It names the connection |
| `send` | Rust to page | As before. The host also names the connection, and the page refuses it for another one |

The name of a WebRTC connection is the DTLS fingerprint of the device in `peer-connected`. It is empty before that message.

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
| `crates/team-webrtc/src/web_link/` | The frames, the handshake and the session in Rust, for the device and the host. No network code |
| `crates/team-webrtc/src/web_path.rs` | The host's WebSocket, the join, and the task that runs a link and holds it without a WebSocket |
| `crates/team-webrtc/src/signal_socket.rs` | Opens a WebSocket to the Signal address, for Signal on Linux and for the web path |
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

Each binary WebSocket message is one frame of 18 bytes to 20 KiB. All numbers in the frames are unsigned and big-endian, with 8 bytes. A
number above 2^53 - 1 is invalid. "Version" and the frame type have one byte each. The version is 1.

| Frame | Bytes |
| --- | --- |
| `client-hello` | version, 1, link ID (16), Noise message 1 (32) |
| `host-hello` | version, 2, link ID (16), Noise message 2 (48) |
| `resume` | version, 3, link ID (16), received through (8) |
| `record` | version, 4, sequence (8), encrypted content |
| `unknown-link` | version, 5, link ID (16) |

### Encryption of a record

- **Prologue.** The UTF-8 bytes of this JSON, with no spaces: `["codebot-web-path-v1","<host ID>","<session ID>","<link ID>"]`. The link ID is
  32 lowercase hex characters. The host and session IDs have only characters that JSON does not change.
- **Handshake.** `Noise_NN_25519_ChaChaPoly_SHA256`, the device starts, both payloads are empty. An X25519 result of zero is refused. `Split`
  gives two keys: the first for device to host, the second for host to device.
- **Binding.** `codebot-web-path-v1 <handshake hash>`, one space, the hash as 64 lowercase hex characters.
- **Sequence.** Each direction starts at 1 and adds 1 for each record. 0 is invalid.
- **Nonce.** 12 bytes: 4 zero bytes, then the sequence as 8 bytes in **little-endian**, as Noise does for this cipher. This is the only
  little-endian number.
- **Associated data.** The 10 bytes at the start of the frame: version, type 4, and the sequence in big-endian.
- **Encrypted content.** The ChaCha20-Poly1305 output, then its 16-byte tag. The shortest record has 36 bytes.

### Content of a record

Received through (8), channel (1), flags (1), and at most 16 KiB of data.

| Channel | Flags | Data |
| --- | --- | --- |
| 1 `rpc`, 2 `events`, 3 `files` | 1 = last part, 2 = text, 3 = both | A message part. Each part that is not the last has exactly 16 KiB. The last has 0 to 16 KiB |
| 0 | 0 | None. Only a confirmation |
| 0 | 1 | None. The end record: this side sends no more messages, only confirmations |

Other values are invalid and end the link. All parts of a message have the same text flag. Text is UTF-8, and the receiver decodes it after it
joined the parts, because a part can stop inside a character. The messages inside are the same Team API v2 frames as on the data
channels.

### Rules

- **Order.** A record that came before is ignored. A gap or a changed record ends the link.
- **Lines.** A line is one WebSocket. A link has one current line, and the device can have one more that waits for an answer to its first
  frame. Bytes on any other line do nothing, except that the line is closed. A line must be ordered and reliable, as a WebSocket is.
- **Priority.** `rpc` and `events` take turns. `files` gets a turn when nothing else waits, or after 8 other records.
- **Flow control.** A side has at most 256 KiB that the other side did not confirm. Each record counts its length and 128 bytes
  (`WEB_PATH_MESSAGE_OVERHEAD_BYTES`). The server counts in the same way, so a side that does not count this can lose its path. A confirmation goes with the
  next record, or alone after 150 ms or 64 KiB. An end record is confirmed at once.
- **Resume.** Each side keeps what is not confirmed. On a new line, the device sends `resume`, the host answers `resume`, and both send the
  missing records with the same bytes. `resume` is not encrypted, so it removes nothing: only an encrypted confirmation does. A number lower
  than an encrypted confirmation is normal, because a confirmation on the old line can pass a slow `resume`. A number above the last sent
  sequence ends the link. A false number that is too high but valid makes a gap, and the gap ends the link at the next record, at the latest after 25 s.
- **Time limit for the first answer.** The device closes a new line when `host-hello` or `resume` does not come in 10 s
  (`WEB_PATH_GREETING_LIMIT_MS`), and tries again with a new line (`onAttachFailed`). The current line continues. The host closes a line
  that sends no first frame in 10 s.
- **Quiet lines.** Each side sends a confirmation after 25 s without traffic. Cloudflare closes a quiet WebSocket, and also
  closes WebSockets when it restarts its servers. A side that hears nothing for 60 s closes the WebSocket, and the device opens a new one.
- **Host restart.** The host answers `unknown-link`. The device starts a new link and signs in again. A cut message is sent
  again with its `clientMessageId`, as after each new connection.
- **Delivery.** `send()` finishes when the link took the message, not when the other side has it. Do not show or store a message as delivered
  because of it. Use the answer of the request. Only `finish()` waits for the confirmation of the other side.

## What it carries

| Traffic | Web path |
| --- | --- |
| Chat, requests, control, live updates | Yes |
| Files | Up to 25 MiB for one file (`WEB_PATH_FILE_BYTES_LIMIT`). A larger file waits, and the app says why |
| Remote desktop (picture, sound, input) | No |
| Live browser view, browser egress, voice | No |

One message has at most 4 MiB, split into parts. A side keeps at most 8 MiB of messages that wait.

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
| Too much memory | 384 KiB for each direction, then the path ends. Each message counts 128 bytes more, so small messages do not avoid a limit. Messages below 18 bytes end the path |
| Waiting sockets that block others | A socket must join in 10 s, and one address has a limit. When 256 sockets wait, a new one closes the oldest |
| Signal puts itself in the middle of a new WebRTC connection | That connection needs its own full sign-in. See [Rules for the two connections](#rules-for-the-two-connections) |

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
- The header adds less than 1% to files. A short message gets 36 bytes (the limits count 128 more), and the usual bytes of WebSocket, TLS and TCP.
- A quiet path uses about 1 MB each day.
- With the default limits, all web paths together use at most about 16 Mbit/s of upload. A 25 MiB file takes about 53 s at
  4 Mbit/s.

## What comes next

Parts 1 and 2 exist. Parts 3 and 4 can run side by side, and part 5 joins them. Each part uses the test vectors or a session from this
repository as the other side, so no part waits for another.

### 1. Rust link (done)

`crates/team-webrtc/src/web_link/` uses `x25519-dalek` for X25519, because `ring` cannot load the fixed keys of the test vectors, and `ring` for
the rest. There is no Noise library: the handshake is short, and the records need associated data. The tests use the test vectors with the
`refused` list, and the cases of `scripts/web-path-protocol-e2e.ts`.

### 2. Host (done)

See [The host code](#the-host-code). A link without a WebSocket is held for 10 minutes, at most 8 in one app. The host names the capability in
`hello`, but not with the route **Private network**. After a change of that route, the new value goes to Signal with the next Signal
connection. The tests are in `crates/team-webrtc/tests/web_path.rs` and `crates/team-webrtc/tests/sign_in.rs`.

### 3. Desktop as the device (Mac, Windows and Linux)

- `crates/servers/src/webrtc.rs`: the start rule, `web-path-open`, the retry times of `web-path-refused`, the binding in
  `begin_authentication`, the background WebRTC attempts and the move back. The new connection takes the last event number and the open
  requests of the link. Follow the device rules in [Rules for the two connections](#rules-for-the-two-connections).
- Do not send `disconnect` for the Signal connection while the web path is open: it ends the path.
- Desktop features that need other channels show that they are not available on this path. Connection details show "Web path".
- Use `Link::device` from `crates/team-webrtc/src/web_link/`.

### 4. Phone and web app

- `packages/team-client/src/remote-peer.ts`: the capability in `hello`, the start rule, `WebPathClientSession` with the WebSocket of the
  platform, the binding in `beginAuthentication`, `sendPayload` through the session, and the move back with `finish()`, the last event number and
  the open requests. Follow the device rules in [Rules for the two connections](#rules-for-the-two-connections). `failPeer` must not end a peer that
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
