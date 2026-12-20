// The test rig of the remote screen bench. It starts the bench (the app's gateway and encoder on a synthetic display),
// opens the app's real viewer page in a headless browser, and measures each frame from the display to the canvas.
//
// mode "direct": the viewer page talks to the gateway over a WebSocket on this computer (no network).
// mode "rtc":    as the app. A second page stands in for the app's hidden WebRTC page of the host. The frames go over a
//                real WebRTC data channel (ordered, reliable, the app's labels and its 256 KiB send queue rule), and
//                input goes over the app's second channel. With `--lane on` (the default) the H.264 frames go over
//                the app's video lane (packages/team-client/src/remote-video-lane.ts, the app's own file): a third
//                channel that is not ordered and not reliable. `--lane off` is the app before the video lane.
//                All UDP packets pass a relay in this script that adds delay, jitter, loss and a speed limit.
//
//   node rig.mjs --size 2560x1440 --content model --seconds 30 --mode rtc --rtt 20 --loss 1 --mbit 20
import { spawn } from "node:child_process";
import dgram from "node:dgram";
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire, stripTypeScriptTypes } from "node:module";
import os from "node:os";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const { webkit, chromium } = require(process.env.PLAYWRIGHT_CORE ?? "playwright-core");
const here = fileURLToPath(new URL(".", import.meta.url));

const argument = (name, fallback) => {
  const index = process.argv.indexOf(`--${name}`);
  return index > 0 ? process.argv[index + 1] : fallback;
};
const options = {
  bench: argument("bench", `${here}target/release/remote-screen-bench`),
  frames: argument("frames", `${here}frames`),
  size: argument("size", "1920x1080"),
  content: argument("content", "model"),
  seconds: Number(argument("seconds", "20")),
  mode: argument("mode", "direct"),
  lane: argument("lane", "on"),
  browser: argument("browser", "webkit"),
  viewers: Number(argument("viewers", "1")),
  rtt: Number(argument("rtt", "1")),
  jitter: Number(argument("jitter", "0")),
  loss: Number(argument("loss", "0")),
  mbit: Number(argument("mbit", "0")),
  // "<second>:<mbit>": the speed limit changes at that second.
  change: argument("change", ""),
  // "<second>": the data channel of the viewer closes at that second.
  cut: Number(argument("cut", "0")),
  native: argument("native", "auto"),
  fps: Number(argument("fps", "0")),
  bitrate: Number(argument("bitrate", "0")),
  clickEvery: Number(argument("click-every", "1000")),
  out: argument("out", ""),
  // A PNG of the viewer's picture at the end.
  shot: argument("shot", ""),
  // Limits that make the run a test, for example "fps>=50,keyFrames<=10,p95<=120": the exit code is 1 when one fails.
  expect: argument("expect", ""),
  label: argument("label", ""),
};
const [width, height] = options.size.split("x").map(Number);

// ---------------------------------------------------------------------------------------------------------------
// The UDP relay with the network conditions.
class Lane {
  constructor(link) {
    this.link = link;
    this.queue = [];
    this.busyUntil = 0;
    this.lastRelease = 0;
    this.sent = 0;
    this.dropped = 0;
    this.bytes = 0;
    this.sizes = {};
  }
  push(packet, send) {
    const now = performance.now();
    const link = this.link;
    if (link.loss > 0 && Math.random() * 100 < link.loss) {
      this.dropped += 1;
      return;
    }
    let ready = now;
    if (link.mbit > 0) {
      const start = Math.max(this.busyUntil, now);
      // A router queue of 100 ms: a packet that would wait longer is dropped.
      if (start - now > 100) {
        this.dropped += 1;
        return;
      }
      this.busyUntil = start + (packet.length * 8) / (link.mbit * 1000);
      ready = this.busyUntil;
    }
    let release = ready + link.rtt / 2 + (link.jitter > 0 ? Math.random() * link.jitter : 0);
    if (release < this.lastRelease) release = this.lastRelease;
    this.lastRelease = release;
    this.queue.push({ release, packet, send });
  }
  flush(now) {
    while (this.queue.length > 0 && this.queue[0].release <= now) {
      const { packet, send } = this.queue.shift();
      this.sent += 1;
      this.bytes += packet.length;
      const size = Math.ceil(packet.length / 200) * 200;
      this.sizes[size] = (this.sizes[size] ?? 0) + 1;
      send(packet);
    }
  }
}

async function makeRelay(link) {
  const bind = () =>
    new Promise((resolve) => {
      const socket = dgram.createSocket("udp4");
      socket.bind(0, "0.0.0.0", () => resolve(socket));
    });
  // The viewer sends to `towardHost`; the host sends to `towardViewer`.
  const towardHost = await bind();
  const towardViewer = await bind();
  const relay = { host: null, viewer: null, down: new Lane(link), up: new Lane(link), towardHost, towardViewer };
  // A browser hides the address of its candidate (a ".local" name) and has one socket for each network interface.
  // So the relay learns the address of each peer from the first packet that the peer sends to the relay, and takes
  // packets only from that address.
  const same = (peer, from) => peer.address === from.address && peer.port === from.port;
  towardHost.on("error", () => undefined);
  towardViewer.on("error", () => undefined);
  towardHost.on("message", (packet, from) => {
    if (!relay.viewer) relay.viewer = { address: from.address, port: from.port };
    if (!same(relay.viewer, from) || !relay.host) return;
    const host = relay.host;
    relay.up.push(packet, (bytes) => towardViewer.send(bytes, host.port, host.address, () => undefined));
  });
  towardViewer.on("message", (packet, from) => {
    if (!relay.host) relay.host = { address: from.address, port: from.port };
    if (!same(relay.host, from) || !relay.viewer) return;
    const viewer = relay.viewer;
    relay.down.push(packet, (bytes) => towardHost.send(bytes, viewer.port, viewer.address, () => undefined));
  });
  // A timer of 1 ms is not exact in Node: a tight loop on `setImmediate` gives packets their time within about 0.1 ms.
  let running = true;
  const turn = () => {
    if (!running) return;
    const now = performance.now();
    relay.down.flush(now);
    relay.up.flush(now);
    setImmediate(turn);
  };
  turn();
  relay.stop = () => {
    running = false;
    towardHost.close();
    towardViewer.close();
  };
  return relay;
}

function localAddress() {
  for (const list of Object.values(os.networkInterfaces()))
    for (const item of list ?? []) if (item.family === "IPv4" && !item.internal) return item.address;
  return "127.0.0.1";
}

/** The first UDP host candidate of a peer goes to the other peer with the address of the relay. */
function relayCandidate(candidate, relaySocket, first) {
  const parts = candidate.candidate.split(" ");
  if (parts.length < 8 || parts[2].toLowerCase() !== "udp" || parts[7] !== "host" || parts[4].includes(":"))
    return null;
  if (!first()) return null;
  parts[4] = LOCAL;
  parts[5] = String(relaySocket.address().port);
  return { ...candidate, candidate: parts.join(" ") };
}
const LOCAL = localAddress();

// ---------------------------------------------------------------------------------------------------------------
// The scripts of the pages.

/** In the viewer page: the times of each frame, and the pointer presses. */
const clock = `
  // The wall clock with the fine steps of performance.now(): the difference of the two clocks, taken as a median.
  const clockOffset = (() => {
    const samples = [];
    for (let index = 0; index < 200; index += 1) samples.push(Date.now() - performance.now());
    samples.sort((a, b) => a - b);
    return samples[100] + 0.5;
  })();
  const now = () => clockOffset + performance.now();
`;
const viewerProbe = `(() => {
  ${clock}
  const bench = (window.__bench = { frames: new Map(), done: [], clicks: [], results: [], lastMarker: 0, unseen: 0, closed: null, texts: [] });
  const decoder = new TextDecoder();
  bench.received = (data) => {
    if (!(data instanceof ArrayBuffer) || data.byteLength < 48) return;
    const view = new DataView(data);
    if (view.getUint32(0) !== 0x4f424831) return;
    const sequence = view.getUint32(4);
    const start = 16 + view.getUint16(14);
    const record = { sequence, key: (view.getUint8(12) & 1) === 1, bytes: data.byteLength, received: now() };
    const bytes = new Uint8Array(data, start, Math.min(260, data.byteLength - start));
    if (bytes[4] === 6 && bytes[5] === 5) {
      const text = decoder.decode(bytes.subarray(7 + 16, 7 + bytes[6]));
      for (const part of text.split(";")) {
        const [name, value] = part.split("=");
        if (name) record[name] = Number(value);
      }
    }
    bench.frames.set(sequence, record);
    if (bench.frames.size > 600) bench.frames.delete(bench.frames.keys().next().value);
  };
  // A pointer event that a script makes has no pointer to capture: the viewer's capture call must not stop its handler.
  const capture = Element.prototype.setPointerCapture;
  Element.prototype.setPointerCapture = function (id) { try { capture.call(this, id); } catch {} };
  const draw = CanvasRenderingContext2D.prototype.drawImage;
  CanvasRenderingContext2D.prototype.drawImage = function (image, ...rest) {
    const result = draw.call(this, image, ...rest);
    if (typeof VideoFrame === "function" && image instanceof VideoFrame) {
      const record = bench.frames.get(image.timestamp);
      if (record) {
        record.painted = now();
        bench.frames.delete(image.timestamp);
        bench.done.push(record);
        // The marker of the host changes at each pointer press that reaches it: the first picture with another marker
        // than the one painted before the press shows that press.
        if (bench.clicks.length > 0 && record.m !== bench.clicks[0].before && record.i / 1000 >= bench.clicks[0].at - 2) {
          const click = bench.clicks.shift();
          bench.results.push({ number: click.number, at: click.at, shown: record.painted - click.at, reached: record.i / 1000 - click.at });
          while (bench.clicks.length > 0) { bench.clicks.shift(); bench.unseen += 1; }
        }
        bench.lastMarker = record.m;
      }
    }
    return result;
  };
  let presses = 0;
  bench.click = () => {
    const canvas = document.querySelector("canvas");
    if (!canvas || !canvas.width) return false;
    const rect = canvas.getBoundingClientRect();
    const init = { isPrimary: true, pointerId: 1, button: 0, bubbles: true, clientX: rect.left + rect.width / 2, clientY: rect.top + rect.height / 2 };
    presses += 1;
    // A press that no picture showed before the next press counts as not seen.
    while (bench.clicks.length > 0) { bench.clicks.shift(); bench.unseen += 1; }
    bench.clicks.push({ number: presses, at: now(), before: bench.lastMarker });
    canvas.dispatchEvent(new PointerEvent("pointerdown", init));
    canvas.dispatchEvent(new PointerEvent("pointerup", init));
    return true;
  };
  bench.take = () => {
    const out = { frames: bench.done, clicks: bench.results, waiting: bench.frames.size, pendingClicks: bench.unseen, closed: bench.closed, status: document.getElementById("status")?.textContent ?? "", memory: performance.memory ? performance.memory.usedJSHeapSize : null, texts: bench.texts };
    bench.done = [];
    bench.results = [];
    bench.texts = [];
    return out;
  };
})();`;

/** In the viewer page, mode "direct": the real WebSocket, with the time of each message. */
const directSocket = `(() => {
  const Real = window.WebSocket;
  window.WebSocket = class extends Real {
    constructor(...rest) {
      super(...rest);
      this.addEventListener("message", (event) => {
        if (typeof event.data === "string") { if (event.data.includes('"stream"')) window.__bench.texts.push(event.data); }
        else window.__bench.received(event.data);
      }, true);
      this.addEventListener("close", (event) => { window.__bench.closed = { code: event.code, reason: event.reason, at: Date.now() }; });
    }
  };
})();`;

/** The app's framing of a payload on a data channel (packages/team-client/src/webrtc-framing.ts). */
const framing = `
const FRAME_MAGIC = 0x4f425732, FRAME_HEADER = 17;
const encodePayload = (data, maximum) => {
  if (typeof data === "string") return [data];
  const bytes = new Uint8Array(data);
  const chunkBytes = Math.min(maximum, 262144) - FRAME_HEADER;
  const id = crypto.getRandomValues(new Uint32Array(1))[0];
  const frames = [];
  for (let offset = 0; offset < bytes.byteLength; offset += chunkBytes) {
    const chunk = bytes.subarray(offset, Math.min(bytes.byteLength, offset + chunkBytes));
    const frame = new Uint8Array(FRAME_HEADER + chunk.byteLength);
    const view = new DataView(frame.buffer);
    view.setUint32(0, FRAME_MAGIC); view.setUint32(4, id); view.setUint32(8, bytes.byteLength); view.setUint32(12, offset);
    frame[16] = 2;
    frame.set(chunk, FRAME_HEADER);
    frames.push(frame.buffer);
  }
  return frames;
};
const makeDecoder = () => {
  const parts = new Map();
  return (data) => {
    if (typeof data === "string") return data;
    const frame = new Uint8Array(data);
    const view = new DataView(data);
    const id = view.getUint32(4), total = view.getUint32(8), offset = view.getUint32(12);
    let whole = parts.get(id);
    if (offset === 0) { whole = { bytes: new Uint8Array(total), got: 0 }; parts.set(id, whole); }
    if (!whole) return undefined;
    whole.bytes.set(frame.subarray(FRAME_HEADER), offset);
    whole.got += frame.byteLength - FRAME_HEADER;
    if (whole.got < total) return undefined;
    parts.delete(id);
    return whole.bytes.buffer;
  };
};
const waitWritable = (channel, limit) => new Promise((resolve) => {
  if (channel.bufferedAmount <= limit) return resolve();
  const low = () => { channel.removeEventListener("bufferedamountlow", low); resolve(); };
  channel.addEventListener("bufferedamountlow", low);
});
`;

/** The app's video lane, as the app's file has it (the types and the exports are taken out). */
let laneSource = stripTypeScriptTypes(
  readFileSync(new URL("../../packages/team-client/src/remote-video-lane.ts", import.meta.url), "utf8"),
).replace(/^export /gmu, "");
// For experiments only: "NAME=value,NAME=value" changes constants of the lane in this run.
for (const change of argument("lane-set", "").split(",").filter(Boolean)) {
  const [name, value] = change.split("=");
  const pattern = new RegExp(`const ${name} = [^;]+;`, "u");
  if (!pattern.test(laneSource)) throw new Error(`the lane has no constant ${name}`);
  laneSource = laneSource.replace(pattern, `const ${name} = ${value};`);
}
const USE_LANE = options.lane !== "off";
const NO_REPAIR_LANE = options.lane === "one";
/** The frame of the app's desktop channel around one binary message (crates/team-webrtc/src/codec.rs). */
const desktopWrap = `
const STREAM = "bench";
const wrapDesktop = (payload) => {
  const bytes = new Uint8Array(5 + STREAM.length + payload.byteLength);
  bytes.set([0x4f, 0x42, 0x44, 0x31, STREAM.length]);
  for (let index = 0; index < STREAM.length; index += 1) bytes[5 + index] = STREAM.charCodeAt(index);
  bytes.set(new Uint8Array(payload), 5 + STREAM.length);
  return bytes.buffer;
};
const unwrapDesktop = (data) => data.slice(5 + new Uint8Array(data)[4]);
`;

/** In the viewer page, mode "rtc": a WebSocket that is the two data channels of the app (desktop and input). */
const rtcSocket = `(() => {
  ${framing}
  ${laneSource}
  ${desktopWrap}
  const connection = new RTCPeerConnection({ iceServers: [] });
  const desktop = connection.createDataChannel("codebot.remote-desktop.signal.v1", { ordered: true });
  const input = connection.createDataChannel("codebot.remote-desktop.input.v1", { ordered: true });
  desktop.binaryType = "arraybuffer";
  let receiver = null;
  if (${USE_LANE}) {
    const video = connection.createDataChannel(REMOTE_VIDEO_LANE_LABEL, { ordered: false, maxRetransmits: 0 });
    video.binaryType = "arraybuffer";
    receiver = new RemoteVideoLaneReceiver({
      now: () => performance.now(),
      send: (packet) => { if (video.readyState === "open") video.send(packet); },
      deliver: (wrapped) => {
        if (!remoteVideoLaneFrame(wrapped)) return;
        const data = unwrapDesktop(wrapped);
        window.__bench.received(data);
        socket?.onmessage?.({ data });
      },
    });
    video.onmessage = (event) => receiver.receive(event.data);
    const repair = connection.createDataChannel(REMOTE_VIDEO_LANE_REPAIR_LABEL, { ordered: false, maxRetransmits: 0 });
    repair.binaryType = "arraybuffer";
    repair.onmessage = (event) => receiver.receive(event.data);
    setInterval(() => { if (video.readyState === "open") receiver.tick(); }, REMOTE_VIDEO_LANE_TICK_MS);
    window.__lane = () => receiver.stats;
  }
  window.__rtc = { connection, desktop, input };
  connection.onicecandidate = (event) => { if (event.candidate) window.__signal({ candidate: event.candidate.toJSON() }); };
  window.__onSignal = async (message) => {
    if (message.answer) await connection.setRemoteDescription(message.answer);
    else if (message.candidate) await connection.addIceCandidate(message.candidate).catch(() => undefined);
  };
  let socket = null;
  let bridgeOpen = false;
  const decode = makeDecoder();
  const opened = () => {
    if (!socket || socket.readyState !== 0 || !bridgeOpen || desktop.readyState !== "open" || input.readyState !== "open") return;
    socket.readyState = 1;
    socket.onopen?.({});
  };
  desktop.onopen = () => { if (socket) desktop.send(JSON.stringify({ __bench: "open", url: socket.url })); };
  input.onopen = opened;
  desktop.onmessage = (event) => {
    const data = decode(event.data);
    if (data === undefined) return;
    if (typeof data === "string") {
      if (data.startsWith('{"__bench"')) {
        const control = JSON.parse(data);
        if (control.__bench === "opened") { bridgeOpen = true; opened(); }
        if (control.__bench === "closed" && socket) { socket.readyState = 3; window.__bench.closed = { code: control.code, reason: control.reason, at: Date.now() }; socket.onclose?.({ code: control.code, reason: control.reason }); }
        return;
      }
      if (data.includes('"stream"')) window.__bench.texts.push(data);
      socket?.onmessage?.({ data });
      return;
    }
    window.__bench.received(data);
    socket?.onmessage?.({ data });
  };
  desktop.onclose = () => { if (socket && socket.readyState !== 3) { socket.readyState = 3; window.__bench.closed = { code: 1006, reason: "data channel closed", at: Date.now() }; socket.onclose?.({ code: 1006, reason: "" }); } };
  const INPUT = new Set(["pointer", "key", "text", "clipboard"]);
  window.WebSocket = class {
    static OPEN = 1;
    constructor(url) {
      this.url = String(url);
      this.readyState = 0;
      this.binaryType = "arraybuffer";
      socket = this;
      if (desktop.readyState === "open") desktop.send(JSON.stringify({ __bench: "open", url: this.url }));
    }
    send(text) {
      let lane = desktop;
      try {
        const message = JSON.parse(text);
        if (INPUT.has(message.type)) lane = input;
        if (receiver && message.type === "ack") {
          const ack = remoteVideoLaneAckOfText(remoteVideoLaneAckText({ streamId: STREAM, sequence: message.sequence }));
          if (ack) receiver.ack(ack);
        }
      } catch {}
      if (lane.readyState === "open") lane.send(text);
    }
    close() { this.readyState = 3; }
  };
  (async () => {
    const offer = await connection.createOffer();
    await connection.setLocalDescription(offer);
    window.__signal({ offer: { type: offer.type, sdp: offer.sdp } });
  })();
})();`;

/** In the bridge page: the app's hidden WebRTC page of the host and its host peer, for one stream. */
const bridgeScript = `(() => {
  ${framing}
  ${laneSource}
  ${desktopWrap}
  ${clock}
  const connection = new RTCPeerConnection({ iceServers: [] });
  const arrived = (window.__arrived = []);
  window.__takeArrived = () => arrived.splice(0);
  let queued = 0;
  window.__buffered = () => {
    const most = Math.max(queued, (window.__desktop ? window.__desktop.bufferedAmount : 0) + (video ? video.bufferedAmount : 0));
    queued = 0;
    return most;
  };
  connection.onicecandidate = (event) => { if (event.candidate) window.__signal({ candidate: event.candidate.toJSON() }); };
  window.__onSignal = async (message) => {
    if (message.offer) {
      await connection.setRemoteDescription(message.offer);
      const answer = await connection.createAnswer();
      await connection.setLocalDescription(answer);
      window.__signal({ answer: { type: answer.type, sdp: answer.sdp } });
    } else if (message.candidate) await connection.addIceCandidate(message.candidate).catch(() => undefined);
  };
  let socket = null;
  let chain = Promise.resolve();
  let video = null;
  let repair = null;
  let sender = null;
  const counts = { laneFrames: 0, reliableFrames: 0, notReady: 0, videoQueueKb: 0, desktopQueueKb: 0 };
  window.__lane = () => (sender ? { ...sender.stats, ...counts } : counts);
  connection.ondatachannel = (event) => {
    const channel = event.channel;
    channel.binaryType = "arraybuffer";
    if (channel.label === REMOTE_VIDEO_LANE_REPAIR_LABEL) {
      repair = channel;
      return;
    }
    if (channel.label === REMOTE_VIDEO_LANE_LABEL) {
      video = channel;
      sender = new RemoteVideoLaneSender({
        now: () => performance.now(),
        send: (packet) => { if (channel.readyState === "open") channel.send(packet); },
        repair: (packet) => {
          const lane = repair && repair.readyState === "open" && !${NO_REPAIR_LANE} ? repair : channel;
          if (lane.readyState === "open") lane.send(packet);
        },
        ack: (ack) => {
          const told = JSON.parse(JSON.parse(remoteVideoLaneAckText(ack)).data);
          if (socket && socket.readyState === 1) socket.send(JSON.stringify(told));
        },
      });
      channel.onmessage = (message) => sender.receive(message.data);
      setInterval(() => { if (channel.readyState === "open") sender.tick(); }, REMOTE_VIDEO_LANE_TICK_MS);
      return;
    }
    if (channel.label.includes("input")) {
      channel.onmessage = (message) => { if (socket && socket.readyState === 1) socket.send(message.data); };
      return;
    }
    window.__desktop = channel;
    channel.bufferedAmountLowThreshold = 64 * 1024;
    channel.onmessage = (message) => {
      const data = message.data;
      if (typeof data === "string" && data.startsWith('{"__bench"')) {
        const control = JSON.parse(data);
        if (control.__bench !== "open") return;
        const url = new URL(control.url);
        socket = new WebSocket("ws://" + location.host + url.pathname);
        socket.binaryType = "arraybuffer";
        socket.onopen = () => channel.send(JSON.stringify({ __bench: "opened" }));
        socket.onclose = (closed) => { if (channel.readyState === "open") channel.send(JSON.stringify({ __bench: "closed", code: closed.code, reason: closed.reason })); };
        socket.onmessage = (frame) => {
          const payload = frame.data;
          if (payload instanceof ArrayBuffer && payload.byteLength > 16) arrived.push([new DataView(payload).getUint32(4), now()]);
          if (payload instanceof ArrayBuffer && sender) {
            counts.videoQueueKb = Math.max(counts.videoQueueKb, Math.round(video.bufferedAmount / 1000));
            counts.desktopQueueKb = Math.max(counts.desktopQueueKb, Math.round(channel.bufferedAmount / 1000));
            if (!sender.ready()) counts.notReady += 1;
          }
          if (payload instanceof ArrayBuffer) counts.reliableFrames += 1;
          if (payload instanceof ArrayBuffer && sender && video.readyState === "open" && sender.ready() && video.bufferedAmount <= REMOTE_VIDEO_LANE_QUEUE_BYTES) {
            const wrapped = wrapDesktop(payload);
            const frame = remoteVideoLaneFrame(wrapped);
            if (frame) { queued = Math.max(queued, video.bufferedAmount); counts.reliableFrames -= 1; counts.laneFrames += 1; sender.sendMessage(wrapped, frame.key); return; }
          }
          // The app sends each payload in order and waits while more than 256 KiB wait in the channel.
          chain = chain.then(async () => {
            const maximum = connection.sctp ? connection.sctp.maxMessageSize : 262144;
            for (const part of encodePayload(payload, maximum)) {
              await waitWritable(channel, 256 * 1024);
              if (channel.readyState !== "open") return;
              channel.send(part);
            }
          });
        };
        return;
      }
      if (socket && socket.readyState === 1) socket.send(data);
    };
  };
})();`;

// ---------------------------------------------------------------------------------------------------------------

const percentile = (values, share) => {
  if (values.length === 0) return null;
  const sorted = [...values].sort((a, b) => a - b);
  return Math.round(sorted[Math.min(sorted.length - 1, Math.round((sorted.length - 1) * share))] * 10) / 10;
};
const summary = (values) => ({
  n: values.length,
  p50: percentile(values, 0.5),
  p95: percentile(values, 0.95),
  p99: percentile(values, 0.99),
  max: percentile(values, 1),
});

async function main() {
  const benchSeconds = options.seconds + 25;
  const bench = spawn(
    options.bench,
    [
      "--frames",
      options.frames,
      "--size",
      options.size,
      "--content",
      options.content,
      "--seconds",
      String(benchSeconds),
      "--sessions",
      String(options.viewers),
      "--path",
      options.mode === "rtc" ? "p2p" : "p2p",
    ],
    { stdio: ["ignore", "pipe", "pipe"] },
  );
  const stats = [];
  const notes = [];
  let ready;
  const whenReady = new Promise((resolve, reject) => {
    ready = resolve;
    bench.on("exit", (code) => reject(new Error(`the bench ended with ${code}: ${notes.join(" | ")}`)));
  });
  let rest = "";
  bench.stdout.on("data", (chunk) => {
    rest += chunk;
    const lines = rest.split("\n");
    rest = lines.pop();
    for (const line of lines) {
      if (line.startsWith("READY ")) ready(JSON.parse(line.slice(6)));
      else if (line.startsWith("STAT ")) stats.push({ ...JSON.parse(line.slice(5)), at: Date.now() });
    }
  });
  bench.stderr.on("data", (chunk) => notes.push(String(chunk).trim()));
  const info = await whenReady;
  bench.removeAllListeners("exit");

  const link = { rtt: options.rtt, jitter: options.jitter, loss: options.loss, mbit: options.mbit };
  const engine = options.browser === "chromium" ? chromium : webkit;
  const launch = options.browser === "chromium" ? { channel: "chrome", headless: true } : { headless: true };
  const browser = await engine.launch(launch);
  const viewers = [];
  const settings = {};
  if (options.native === "native" || width > 2560)
    Object.assign(settings, { videoSize: "custom", videoSizeCustom: { width, height } });
  if (options.fps > 0) settings.fps = options.fps;
  if (options.bitrate > 0) settings.bitrate = options.bitrate;
  for (const session of info.sessions) {
    const context = await browser.newContext({ viewport: { width: 1512, height: 982 }, deviceScaleFactor: 2 });
    const viewer = await context.newPage();
    const entry = {
      viewer,
      context,
      relay: null,
      bridge: null,
      frames: [],
      clicks: [],
      arrived: new Map(),
      samples: [],
      consoleErrors: [],
    };
    viewer.on("pageerror", (error) => entry.consoleErrors.push(String(error).slice(0, 200)));
    await viewer.addInitScript(`localStorage.setItem("mlSettings", ${JSON.stringify(JSON.stringify(settings))});`);
    await viewer.addInitScript(viewerProbe);
    if (options.mode === "rtc") {
      const relay = await makeRelay(link);
      const bridge = await context.newPage();
      entry.relay = relay;
      entry.bridge = bridge;
      // Only the first candidate of each side goes to the other side.
      const firstOf = (side) => {
        if (entry[side]) return false;
        entry[side] = true;
        return true;
      };
      await bridge.exposeFunction("__signal", (message) => {
        if (message.candidate) {
          const moved = relayCandidate(message.candidate, relay.towardHost, () => firstOf("hostCandidate"));
          if (moved)
            void viewer.evaluate((data) => window.__onSignal(data), { candidate: moved }).catch(() => undefined);
          return;
        }
        void viewer.evaluate((data) => window.__onSignal(data), message).catch(() => undefined);
      });
      await bridge.goto(`http://127.0.0.1:${info.port}/bridge`);
      await bridge.evaluate(bridgeScript);
      await viewer.exposeFunction("__signal", (message) => {
        if (message.candidate) {
          const moved = relayCandidate(message.candidate, relay.towardViewer, () => firstOf("viewerCandidate"));
          if (moved)
            void bridge.evaluate((data) => window.__onSignal(data), { candidate: moved }).catch(() => undefined);
          return;
        }
        void bridge.evaluate((data) => window.__onSignal(data), message).catch(() => undefined);
      });
      await viewer.addInitScript(rtcSocket);
    } else {
      await viewer.addInitScript(directSocket);
    }
    await viewer.goto(`${session.viewer}#${session.grant}`);
    viewers.push(entry);
  }

  const started = Date.now();
  const second = () => (Date.now() - started) / 1000;
  let changed = false;
  let cut = false;
  let lastClick = 0;
  while (second() < options.seconds) {
    await new Promise((resolve) => setTimeout(resolve, 250));
    if (options.change && !changed && second() >= Number(options.change.split(":")[0])) {
      changed = true;
      link.mbit = Number(options.change.split(":")[1]);
    }
    if (options.cut > 0 && !cut && second() >= options.cut) {
      cut = true;
      for (const entry of viewers)
        await entry.viewer.evaluate(() => window.__rtc?.connection.close()).catch(() => undefined);
    }
    for (const entry of viewers) {
      if (Date.now() - lastClick >= options.clickEvery)
        await entry.viewer.evaluate(() => window.__bench.click()).catch(() => false);
      const taken = await entry.viewer.evaluate(() => window.__bench.take()).catch(() => null);
      if (!taken) continue;
      if (entry.bridge) {
        const arrived = await entry.bridge
          .evaluate(() => [window.__takeArrived(), window.__buffered()])
          .catch(() => [[], 0]);
        for (const [sequence, at] of arrived[0]) entry.arrived.set(sequence, at);
        entry.buffered = arrived[1];
      }
      for (const frame of taken.frames) {
        frame.arrived = entry.arrived.get(frame.sequence) ?? null;
        entry.arrived.delete(frame.sequence);
        frame.second = second();
        entry.frames.push(frame);
      }
      if (entry.arrived.size > 5000) entry.arrived.clear();
      for (const click of taken.clicks) entry.clicks.push({ ...click, second: (click.at - started) / 1000 });
      entry.samples.push({
        second: second(),
        waiting: taken.waiting,
        pendingClicks: taken.pendingClicks,
        closed: taken.closed,
        status: taken.status,
        memory: taken.memory,
        buffered: entry.buffered ?? 0,
        texts: taken.texts,
      });
    }
    if (Date.now() - lastClick >= options.clickEvery) lastClick = Date.now();
  }

  if (options.shot)
    await viewers[0].viewer
      .locator("canvas.video-stream")
      .screenshot({ path: options.shot })
      .catch((error) => console.error("no picture:", error.message));
  const result = {
    label: options.label,
    options: { ...options, bench: undefined, frames: undefined },
    loadAverage: os.loadavg(),
    viewers: [],
  };
  for (const entry of viewers) {
    const frames = entry.frames.filter((frame) => frame.second >= 3 && frame.s);
    const total = frames.map((frame) => frame.painted - frame.s / 1000);
    const encode = frames.map((frame) => (frame.e - frame.s) / 1000);
    const toBridge = frames.filter((frame) => frame.arrived).map((frame) => frame.arrived - frame.e / 1000);
    const network = frames.filter((frame) => frame.arrived).map((frame) => frame.received - frame.arrived);
    const hostToViewer = frames.map((frame) => frame.received - frame.e / 1000);
    const decode = frames.map((frame) => frame.painted - frame.received);
    const span = frames.length > 1 ? frames[frames.length - 1].second - Math.max(3, frames[0].second) : 0;
    const clicks = entry.clicks.filter((click) => click.second >= 3);
    const paints = frames.map((frame) => frame.painted).sort((a, b) => a - b);
    const gaps = paints.slice(1).map((at, index) => at - paints[index]);
    entry.gaps = gaps;
    const lane = {
      viewer: await entry.viewer.evaluate(() => (window.__lane ? window.__lane() : null)).catch(() => null),
      host: entry.bridge
        ? await entry.bridge.evaluate(() => (window.__lane ? window.__lane() : null)).catch(() => null)
        : null,
    };
    const perSecond = [];
    for (let at = 0; at < options.seconds; at += 1) {
      const inside = entry.frames.filter((frame) => frame.second >= at && frame.second < at + 1 && frame.s);
      const delays = inside.map((frame) => frame.painted - frame.s / 1000);
      perSecond.push({
        second: at,
        fps: inside.length,
        p50: percentile(delays, 0.5),
        max: percentile(delays, 1),
        kbps: Math.round((inside.reduce((sum, frame) => sum + frame.bytes, 0) * 8) / 1000),
        keys: inside.filter((frame) => frame.key).length,
      });
    }
    const last = entry.samples[entry.samples.length - 1];
    result.viewers.push({
      framesPainted: frames.length,
      fps: span > 0 ? Math.round((frames.length / span) * 10) / 10 : 0,
      kbps: span > 0 ? Math.round((frames.reduce((sum, frame) => sum + frame.bytes, 0) * 8) / 1000 / span) : 0,
      keyFramesPainted: frames.filter((frame) => frame.key).length,
      gapMs: {
        ...summary(gaps),
        over100: gaps.filter((gap) => gap > 100).length,
        over250: gaps.filter((gap) => gap > 250).length,
      },
      lane,
      displayToCanvasMs: summary(total),
      encodeMs: summary(encode),
      hostToBridgeMs: summary(toBridge),
      networkMs: summary(network),
      hostToViewerMs: summary(hostToViewer),
      decodeAndDrawMs: summary(decode),
      clickToPictureMs: summary(clicks.map((click) => click.shown)),
      clickToHostMs: summary(clicks.filter((click) => click.reached !== null).map((click) => click.reached)),
      clicksLost: last ? last.pendingClicks : null,
      closed: last ? last.closed : null,
      status: last ? last.status : null,
      pageErrors: entry.consoleErrors.slice(0, 5),
      relay: entry.relay
        ? {
            downPackets: entry.relay.down.sent,
            downDropped: entry.relay.down.dropped,
            downSizes: entry.relay.down.sizes,
            downMbit: Math.round((entry.relay.down.bytes * 8) / 1e4 / options.seconds) / 100,
            upPackets: entry.relay.up.sent,
            upDropped: entry.relay.up.dropped,
          }
        : null,
      slowFrames: frames
        .filter((frame) => frame.painted - frame.s / 1000 > 100)
        .slice(0, 400)
        .map((frame) => [
          Math.round(frame.second),
          frame.sequence,
          Math.round(frame.painted - frame.s / 1000),
          Math.round((frame.e - frame.s) / 1000),
          frame.arrived ? Math.round(frame.arrived - frame.e / 1000) : -1,
          frame.arrived ? Math.round(frame.received - frame.arrived) : -1,
          Math.round(frame.painted - frame.received),
          frame.bytes,
        ]),
      queuedKb: entry.samples.map((sample) => Math.round(sample.buffered / 1000)),
      queuedBytes: summary(entry.samples.filter((sample) => sample.second >= 3).map((sample) => sample.buffered)),
      streamTexts: entry.samples.flatMap((sample) => sample.texts).slice(-3),
      memoryMb: entry.samples
        .filter((sample) => sample.memory)
        .map((sample) => Math.round(sample.memory / 1e6))
        .filter((_, index, all) => index === 0 || index === all.length - 1),
      perSecond,
    });
  }
  const steady = stats.filter((stat) => stat.second > 5);
  result.host = {
    seconds: stats.length,
    encodedFps: steady.length
      ? Math.round((steady.reduce((sum, stat) => sum + stat.encoded, 0) / steady.length) * 10) / 10
      : 0,
    submittedFps: steady.length
      ? Math.round((steady.reduce((sum, stat) => sum + stat.submitted, 0) / steady.length) * 10) / 10
      : 0,
    kbps: steady.length ? Math.round(steady.reduce((sum, stat) => sum + stat.kbps, 0) / steady.length) : 0,
    cpuPercent: steady.length ? Math.round(steady.reduce((sum, stat) => sum + stat.cpuMs, 0) / steady.length / 10) : 0,
    keyFrames: stats.reduce((sum, stat) => sum + stat.keyFrames, 0),
    keyRequests: stats.reduce((sum, stat) => sum + stat.keyRequests, 0),
    targetKbps: stats
      .map((stat) => stat.targetKbps)
      .filter((value, index, all) => index === 0 || value !== all[index - 1]),
    encodeP50: percentile(
      steady.map((stat) => stat.encodeMs.p50),
      0.5,
    ),
    encodeP95: percentile(
      steady.map((stat) => stat.encodeMs.p95),
      0.5,
    ),
    maxFrameBytes: Math.max(0, ...stats.map((stat) => stat.frameBytes.max)),
    encoderDrops: stats.length ? stats[stats.length - 1].encoderDrops : 0,
    holds: stats.length ? stats[stats.length - 1].holds : 0,
    heldMs: stats.length ? stats[stats.length - 1].heldMs : 0,
    streams: stats.length ? stats[stats.length - 1].streams : 0,
    notes: notes.slice(0, Number(process.env.RIG_NOTES ?? 6)),
  };
  result.hostPerSecond = stats.map((stat) => ({
    second: stat.second,
    encoded: stat.encoded,
    kbps: stat.kbps,
    target: stat.targetKbps,
    keys: stat.keyFrames,
    asks: stat.keyRequests,
    cpu: stat.cpuMs,
  }));
  await browser.close();
  for (const entry of viewers) entry.relay?.stop();
  bench.kill();
  const first = result.viewers[0];
  const values = {
    fps: first?.fps,
    kbps: first?.kbps,
    p50: first?.displayToCanvasMs.p50,
    p95: first?.displayToCanvasMs.p95,
    max: first?.displayToCanvasMs.max,
    gap: first?.gapMs.max,
    skipped: first?.lane?.viewer?.skipped ?? 0,
    click: first?.clickToPictureMs.p50,
    keyFrames: result.host.keyFrames,
    keyRequests: result.host.keyRequests,
  };
  result.failed = [];
  for (const rule of options.expect.split(",").filter(Boolean)) {
    const [, name, sign, limit] = /^(\w+)(<=|>=)([\d.]+)$/.exec(rule) ?? [];
    const value = values[name];
    if (typeof value !== "number" || (sign === "<=" ? value > Number(limit) : value < Number(limit)))
      result.failed.push(`${rule} (it is ${value})`);
  }
  if (result.failed.length > 0) process.exitCode = 1;
  if (options.out) writeFileSync(options.out, JSON.stringify(result, null, 1));
  const brief = {
    ...result,
    hostPerSecond: undefined,
    viewers: result.viewers.map((viewer) => ({ ...viewer, perSecond: undefined })),
  };
  console.log(JSON.stringify(brief, null, 1));
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
