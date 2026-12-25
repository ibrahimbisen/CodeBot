# Remote desktop: the video track

This page is for developers of the remote screen. The H.264 video of a remote screen goes over a WebRTC media track
between the hidden WebRTC pages of the two computers. Pointer, keys, clipboard and control stay on the reliable data
channels, see [pointer and input messages](remote-desktop-input.md).

## Why a media track

A data channel uses SCTP. A lost packet stops a reliable channel until the packet comes again, and SCTP lowers its
speed after each loss, also on a channel without repeats. A media track (RTP) has neither limit.

## How it works

WebKit and Chromium cannot send a finished H.264 stream on a track. So the host page makes a track of 16 by 16 pixels
(the carrier), and an encoded transform (`RTCRtpScriptTransform`) adds the parts of the real frames to each encoded
carrier frame. The transform of the viewer page takes them out before the playout buffer, so no playout delay is
added. WebRTC sends lost packets again (NACK). The viewer page of the remote screen decodes the same bytes as before.

| File | Part |
|---|---|
| `packages/team-client/src/remote-video-track.ts` | Parts, order, feedback, speed control. No browser objects. |
| `src/renderer/src/features/team/team-webrtc-video-worker.ts` | The worker: carrier frames and the two transforms. |
| `src/renderer/src/features/team/team-webrtc-video-track.ts` | The page side: track, feedback channel, messages to the gateway. |
| `src/renderer/src/features/team/team-webrtc.ts` | The second offer and the choice of the path. |
| `crates/host/src/remote_screen/video.rs` | `Lane`: the gateway follows the speed that the page measured. |

1. The host adds `a=x-codebot-video-track:1` to its SDP answer. An older viewer ignores this line.
2. At the first remote screen message, the viewer makes the feedback channel
   (`codebot.remote-desktop.video-feedback.v1`, not ordered, no repeats) and sends a second offer with a video line.
   A connection without a remote screen never has a track. An older host never gets such an offer.
3. The host sends empty parts on the track until the first feedback comes. Only then the video uses the track.
4. When parts wait and no feedback comes for 1.5 s, the host uses the data channel again and asks for a key frame.
   It tries the track each second, and goes back to it when feedback comes.

## Speed control

The WebRTC estimate starts low and needs about 30 s to reach 30 Mbit/s. So the page fixes it at a high value
(`x-google-*-bitrate`) and `RemoteVideoTrackSender` controls the speed: the queue delay and the received bytes of the
feedback set the number of bytes on the way and the bitrate of the encoder. The page tells the gateway with
`{ "type": "lane", "lane": "track", "kbps", "full" }`, or `"lane": "reliable"`. A bitrate that the user chose stays
the upper limit. With `full`, the gateway calls `VideoControl::hold(true)`: the encoder leaves pictures out until the
waiting parts are sent. A screen host without `hold` (the default returns false) works too.

When the speed of the network falls suddenly (for example from 50 to 5 Mbit/s), most packets on the way are lost and
WebRTC would send all of them again. So when the oldest part waits longer than the round trip and 45 ms, less than
30 % of the sent bytes came through, and the parts on the way need more than 150 ms at that speed, the sender starts
again: it drops all parts and frames that wait, uses a new number for its parts, asks the carrier for a key frame
(this ends the repeats of the old packets) and the gateway for a small key frame at the speed that the oldest part
proves. It then sends only the frames from that key frame on, and the speed climbs fast while the network is calm.
While no feedback comes for 30 ms and the oldest part is late, it sends no new parts.

A short Wi-Fi stall only delays packets and loses none. So while the feedback stopped, and for 40 ms after it came back,
the oldest part must wait 115 ms longer than the round trip (not 45 ms) before the sender starts again.

A feedback message can be lost too. When parts are on the way and nothing is heard for two round trips and 12 ms, the
sender sends an empty part with the number 0. The viewer has no use for it, but answers it with its feedback. The sender
sends the parts again that went out before the question and are not in the answer. Without this question, one lost
message with a full window stops the picture until the 1.5 s of step 4 are over.

When nothing came back between a new start of the sender and the change to the data channel, the network was gone and
not slow. The sender then goes back to the track with the speed from before the break.

## Home network

Each computer adds a copy of its `.local` ICE candidates with its private network address, so the direct pair does not
depend on mDNS. A path is a home network path when both candidates are direct, no address is public and the round trip
is 50 ms at most. The viewer proxy of the viewing computer then asks for 80 Mbit/s and the full width when the quality
is Auto, and the statistics show "Direct, home network". The host needs no update for this.

## Permissions

The track carries only frames that the gateway gives to the stream of this viewer. The gateway checks the role, the
question on the host computer, the viewer limit and the end of the session as before. When the gateway closes the
stream, no frame reaches the track.

## Test

`scripts/remote-video-track-e2e.mjs` runs the real page code of both computers in headless browsers through a relay
with packet loss:

```sh
node scripts/remote-video-track-e2e.mjs --legacy-ref codebot/main
```

`--legacy-ref` also tests an older host and an older viewer of that commit.

`scripts/remote-desktop-two-apps-e2e.ts` runs two hidden debug copies of the app with their own data folders, the
account service and the signal server (`CODEBOT_REMOTE_API_DIR`). The host has a test screen (debug builds only,
`CODEBOT_SHELL_TEST_SCREEN=picture` or `real`): it records the input in a file and never moves the pointer, and a file
gives the answer of the question on the host. `CODEBOT_E2E_GUEST_SHELL_BIN` gives an older app as the viewer. The report is
`.codebot-build/remote-video-track-e2e/report.json`. The delay and the stops are measured with
[`tools/remote-screen-bench`](../../tools/remote-screen-bench/README.md).
