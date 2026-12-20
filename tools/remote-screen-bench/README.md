# Remote screen bench

This tool measures the delay of the remote desktop stream without a real screen capture and without
a window. It uses the real parts of the app:

- the H.264 encoder of the Mac host (`crates/tauri-shell/src/remote_screen/video.rs`, included as it is),
- the gateway of the host (`crates/host/src/remote_screen.rs`) with its flow control and its viewer page,
- the viewer page in headless WebKit (Playwright), which decodes with WebCodecs as the app does,
- in mode `rtc`, two real WebRTC data channels (ordered and reliable, as in the app).

A synthetic display gives the pictures (a turning 3D model, a text page that scrolls, a still
picture). Each encoded frame carries its times in an H.264 SEI message, so the rig knows the delay
of each frame. In mode `rtc`, all UDP packets go through a relay in the script that adds delay,
jitter, loss and a speed limit.

It does not measure: the capture of the real screen (ScreenCaptureKit), the two Tauri IPC steps
and the viewer proxy of the app, the wait for the next refresh of the viewer's display, and a real
network.

## Use

```sh
# 1. The test pictures (about 1.3 GB for each size).
swiftc -O gen_frames.swift -o /tmp/gen_frames
/tmp/gen_frames <folder> 2560 1440

# 2. The bench (its own workspace; never build in a cloud-synced folder).
CARGO_TARGET_DIR=<target folder> cargo build --release --offline

# 3. One run. `--expect` makes it a test: the exit code is 1 when a limit fails.
node rig.mjs --bench <target folder>/release/remote-screen-bench --frames <folder> \
  --mode rtc --size 2560x1440 --content model --rtt 100 --seconds 25 \
  --out report.json --expect "fps>=55,keyFrames<=12,p95<=120"
```

Options of `rig.mjs`: `--mode direct|rtc`, `--size`, `--content model|scroll|still|cad`, `--seconds`,
`--viewers`, `--rtt` (ms), `--jitter` (ms), `--loss` (%), `--mbit`, `--change <second>:<mbit>`,
`--cut <second>`, `--fps`, `--bitrate`, `--click-every` (ms), `--shot <png>`, `--out <json>`, `--expect`.

In the `rtc` mode the video goes on the unordered lane of `packages/team-client/src/remote-video-lane.ts`, as
in the app (Node 24 is necessary: the rig removes the types of that file). `--lane off` uses the reliable
channel only, as an old viewer does. Together with `BENCH_NO_HOLD=1` it shows the behaviour before the lane.
The report has `gapMs` (the time between two pictures: `max`, `p99`, `over100`, `over250`), `lane` (packets,
resends, repairs, skipped frames) and the host values `holds` and `heldMs`. `--expect` knows `gap` (the largest
gap) and `skipped` too. The test of the lane for packet loss:

```sh
node rig.mjs --mode rtc --size 2560x1440 --content model --rtt 20 --loss 1 --seconds 60 \
  --expect "gap<=250,keyFrames<=4,skipped<=0"
```

With `--lane off` and `BENCH_NO_HOLD=1` this command fails.

Without `--bench` and `--frames`, the rig uses `target/release/remote-screen-bench` and `frames/` in this
folder. It uses the `playwright-core` of the repository with WebKit (`PLAYWRIGHT_CORE=<path>` for another one).
