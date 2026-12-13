# TEAM-RTC: the team WebRTC transport in Rust

Owner: TEAM-RTC. Flag: `CODEBOT_RUST_TEAM_WEBRTC` (off). Crate: `crates/team-webrtc` (lib `codebot_team_webrtc`).
Requests to other streams: `status/integration-health.md`, heading "TEAM-RTC".

## The spec (Electron)

| Part | Electron | Lines | Rust |
| --- | --- | --- | --- |
| Bridge, main side (hidden page, commands, events, liveness) | `src/main/team-webrtc-bridge.ts` | 505 | `bridge.rs`, `messages.rs` |
| Hidden page (RTCPeerConnection, Signal socket, ICE, private network) | `src/renderer/src/features/team/team-webrtc.ts`, `team-webrtc-private-network.ts`, `team-webrtc.html` | 1.2k | unchanged TS in a hidden Tauri web view; native peer (webrtc-rs) behind a cargo feature for the headless server |
| Preload (hands the page its `MessagePort`) | `src/preload/team-webrtc.ts` | 7 | `crates/tauri-shell/web/src/team-webrtc-port.ts` (in-page `MessageChannel` + Tauri channel) |
| Host gateway (Signal socket of the host, home moves, recovery) | `team-webrtc-host-gateway.ts` | 566 | `host_gateway.rs` |
| Host peer (end-to-end auth, RPC to the local Team API, events, desktop streams) | `team-webrtc-host-peer.ts` | 1.4k | `host_peer.rs` |
| File transfer (both sides) | `team-webrtc-file-transfer.ts` | 934 | `files.rs` |
| Client transport (join a server over WebRTC) | `team-webrtc-client-transport.ts` | 1.6k | `crates/servers/src/webrtc.rs` (transport), `webrtc_manager.rs` (directory, joins, events) |
| Frames, auth transcript, adapters | `packages/contracts/src/team-protocol/*` | | `codebot_team` (TEAM-PROTO, done) |

## Design

- Decision kept (team-plan.md section 6): the page owns each `RTCPeerConnection` (phase A); webrtc-rs only for the
  headless local server (phase B, cargo feature).
- The page code `team-webrtc.ts` stays byte-identical. Only the 7-line preload changes: in Tauri a small page script
  makes a `MessageChannel`, posts one port to `window` (as the preload does) after `team-webrtc.ts` registered its
  listener, and bridges the other port to Rust.
- Page <-> Rust (replaces Electron's `MessagePort` and the IPC channel `codebot-team-webrtc-port`):
  - Rust -> page: a Tauri `Channel` that the page opens with the command `team_webrtc_port`; each message is raw bytes.
  - Page -> Rust: the command `team_webrtc_post` with a raw body.
  - One frame format both ways (`page.rs`): `CBW1`, u32 LE header length, header JSON, then the binary `data` when the
    message carries an `ArrayBuffer` (header key `"$binary": true`). Text `data` stays in the header.
  - Page -> Rust frames carry a sequence number (separate `invoke` calls may arrive out of order; a `MessagePort` is
    ordered). Rust delivers them in sequence order.
  - `team_webrtc::guard` wraps the app's invoke handler: the hidden web view (`team-webrtc`) may call only the two
    commands, and no other web view may call them (sender validation, as Electron's IPC checks). The window has no
    capability (no plugin API; Tauri lets a local page call app commands only when the app has no ACL manifest, so the
    guard does the check), no navigation away from its page, no new windows, no background throttling (macOS 14+).
- The main side is in Rust and does not know Tauri: a trait `PageHost` opens the page and gives a `PagePort`. The
  shell implements it (hidden web view); tests implement it with a fake page; the native peer implements it for the
  headless server. So the bridge, gateway, peers and file transfer are the same code on every path.
- `crates/team-webrtc` depends on `codebot-team` only (no cycle with `host` and `servers`). Port traits mirror the TS
  options (`TeamWebRtcHostGatewayOptions`, `TeamWebRtcHostPeerOptions`, `TeamWebRtcClientTransportOptions`); the
  adapters are at the wiring (SRV2's host, SRV1's servers).
- Framing and private-network rules are identical: frames from `codebot_team::framing`; the private-network filter
  stays in the page (TS); `private_network.rs` is its port for the native peer, tested against the TS function.

## Order

1. Plan (this file). Done.
2. Bridge (main side), page frame format, file transfer, host peer, host gateway; the shell page host
   (`crates/tauri-shell/src/team_webrtc.rs`, hook lines from CORE3-INT) and SRV2's host hooks. The host peer needs file
   transfer (`bodyTransferId` uploads, `sendStream` file answers), so file transfer is in this block.
3. Client transport (join a server over WebRTC); SRV1 plugs it into `client.rs`, `events.rs`, `manager.rs`.
4. File transfer details on the client side (progress, watches).
5. Native peer (webrtc-rs) for the headless local server, cargo feature, loopback test against a local fake Signal.

## Tests (plan)

- TS recordings replayed in Rust: recorders under `crates/team-webrtc/tests/ts/` drive the real TS classes with a fake
  bridge (EventEmitter), a fake account, a seeded team file and a local fake Team API; Rust replays the same inputs
  and compares outputs (frames, HTTP requests and headers, error texts, events). Only the host nonce, session tokens
  and UUIDs are placeholders.
- Bridge message decoding against zod `bridgeMessageSchema` (recorded: accepted messages give the same event, a bad
  field drops the message).
- Timeouts with paused tokio time. JS length rules (UTF-16 units) with a non-BMP case.
- One loopback test of the Rust host peer against SRV2's real `LoopbackTeamApi` (remote session bearer,
  `X-CodeBot-WebRTC-Session`, `/v1/events` with `codebot-token.<token>`).
- Loopback only, a local fake Signal; data folders under `$OBC/data/team-rtc/`. No real Signal, TURN or account.

## Not in scope here (list, not done)

- Browser egress host and client (`browser-egress-host.ts`, `browser-egress-client.ts`): they use the bridge's egress
  commands; the Rust mux exists (`codebot_team::egress_link`).
- Server safe mode gateway (`server-safe-mode.ts`).

## Status

Done (block 2, part 1):
- `crates/team-webrtc` (untracked until its first green check; CORE3-INT commits the lock entry right after):
  `page` (frames, reorder), `messages` (bridge messages as zod parses them), `bridge` (the main side of
  `team-webrtc-bridge.ts`), `files` (file transfer), `codec` (UI block extensions), `caps`, `texts`, `js`.
- Behind the off-by-default cargo feature `host-wip` until a lane check passes (green tree): `hooks` (`HostHooks`,
  the TS gateway callbacks), `host_peer` (`team-webrtc-host-peer.ts`: sign-in, RPC through a loopback hyper client,
  response cache, events, desktop streams, uploads and file answers), `host_gateway`
  (`team-webrtc-host-gateway.ts`: Signal connect, recovery, Signal home follow and return, lost report).
- Shell: `crates/tauri-shell/src/team_webrtc.rs` (page host, the two commands, `guard`, `install`, `shutdown`),
  `web/team-webrtc.html`, `web/src/team-webrtc-page.ts` (MessageChannel shim), `web/src/team-webrtc-frames.ts`.
  CORE3-INT puts the `main.rs` and `Cargo.toml` lines (integration-health, TEAM-RTC); the vite input is mine.
- Tests: TS recordings replayed in Rust: `tests/page_frames.rs` (shim frames, byte for byte),
  `tests/signal_home.rs` (`ticketSignalHome`, 21 cases); `tests/host_peer.rs` (sign-in, RPC, headers, events against
  a local fake Team API); vitest `team-webrtc-frames.dom.test.ts`.
Known differences (small): the parse error text of a broken local answer is not V8's; a `start` that `stop` cuts
returns "The host Signal connection was stopped."; the account crate's ticket error loses its JOSE code (AUTH).
Not verified: a hidden WKWebView runs WebRTC like Chromium (timers while hidden, mDNS candidates,
`sctp.maxMessageSize`, `getStats`, `onicecandidateerror`); WebKitGTK WebRTC on Linux is probably off by default.
Next: lane check with `host-wip`, commit, SRV2 hook lines; then the client transport (block 3).

Client transport (block 3, 2026-12-12): `crates/servers/src/webrtc.rs` ports `team-webrtc-client-transport.ts` on the
app bridge (the same hidden page as the host gateway): session and ticket from the account service, client key,
end-to-end sign-in, `http.request` frames with the v9/v10 codecs and side routes, file answers and uploads through
`FileTransfer`, event frames in sequence with acks, typing and snapshot controls, connect backoff, stage timeouts and
the errors of `transportFailure`. `crates/servers/src/webrtc_manager.rs` ports the manager parts: `#syncWebRtcHostsOnce`
(the account's hosts become `webrtc-v2` servers), the transport events, joins and previews of invitations of the account
service, retry, remove (owner removes, member leaves), hidden flag. `client.rs`, `events.rs` and `files.rs` route
`webrtc-v2` servers through it. Not ported: the `desktop` channel
(remote screen). Not tested against a live host yet.

Follow-up (2026-12-12): the session cache between runs (`session_cache.rs`, `remote-session-cache.ts`, with
`app:set-remote-session-reuse` and the sign-out), the connect trace (`trace.rs`, `remote-connect-trace.ts`: the
spans in `logs/trace.ndjson`; the analytics summary is not made, Electron's analytics do nothing), the team admin of
a `webrtc-v2` server and of a registered server of this computer through the account service
(`remote-team-directory.ts` control plane, in `webrtc_manager.rs`), the local server's `memberLimit` from the
account's host list, and `RemoteServerManager::hosted_server_starting` (`setHostStarting` and `setWaitForHost`).
Electron has no caller of `hostedServerStarting` since the hosted servers were removed (9ab8d9309), so nothing calls
it in Rust either. The hidden WKWebView was checked on macOS: `RTCPeerConnection`, data channels, the SDP
fingerprint, `sctp.maxMessageSize`, `getStats` and `onicecandidateerror` work, and a `tauri://` page is a secure
context; no WebKit setting is needed.
