import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import { createRequire } from "node:module";
import { basename, join, resolve } from "node:path";
import { makeRelay, relayCandidate } from "../tools/remote-screen-bench/relay.mjs";

const ROOT = resolve(import.meta.dirname, "..");
const OUT = join(ROOT, ".codebot-build/remote-video-track-e2e");
const TEAM = "src/renderer/src/features/team";
const TRACK = "packages/team-client/src/remote-video-track.ts";
const WORKER = "team-webrtc-video-worker.ts";
const require = createRequire(import.meta.url);
const { webkit, chromium } = require(process.env.PLAYWRIGHT_CORE ?? "playwright-core");
const { WebSocketServer } = require("ws");

const argument = (name, fallback) => {
  const index = process.argv.indexOf(`--${name}`);
  return index > 0 ? process.argv[index + 1] : fallback;
};
const legacyRef = argument("legacy-ref", "");
const only = argument("only", "");
const isMedia = (packet) => packet[0] >= 128 && packet[0] <= 191;
const legacy = legacyRef ? legacyFolder() : "";
const legacyLane = legacy && existsSync(join(legacy, WORKER)) ? "track" : "reliable";

const CASES = [
  { name: "track", link: {}, lane: "track" },
  { name: "track-loss-3-percent", link: { loss: 3 }, lane: "track", gapMs: 250 },
  {
    name: "answers-lost-on-a-slow-line",
    link: { mbit: 4, toHost: { loss: 20 } },
    lane: "track",
    startKbps: 1_500,
    onlyLane: true,
  },
  { name: "track-after-ice-restart", link: {}, lane: "track", restartAt: 3 },
  { name: "media-blocked-from-the-start", link: { blocks: isMedia }, lane: "reliable" },
  { name: "media-blocked-later", link: {}, lane: "track", blockAt: 3, endLane: "reliable", gapMs: 3_000 },
  {
    name: "media-comes-back",
    link: {},
    lane: "track",
    blockAt: 2,
    openAt: 5,
    endLane: "track",
    gapMs: 3_000,
    seconds: 10,
  },
  { name: "host-without-the-track", link: {}, lane: "reliable", host: "plain" },
  { name: "viewer-without-the-track", link: {}, lane: "reliable", viewer: "plain" },
  { name: "chromium-host", link: {}, lane: "track", hostBrowser: "chromium" },
  { name: "older-host", link: {}, lane: legacyLane, host: "legacy", legacy: true },
  { name: "older-viewer", link: {}, lane: legacyLane, viewer: "legacy", legacy: true },
];

function bundle(entry) {
  const built = spawnSync("bun", ["build", entry, "--target=browser", "--format=esm"], {
    cwd: ROOT,
    encoding: "utf8",
    maxBuffer: 1 << 26,
  });
  if (built.status !== 0) throw new Error(`bun build ${entry}: ${built.stderr}`);
  return built.stdout;
}

function legacyFolder() {
  const folder = join(OUT, "legacy");
  rmSync(folder, { recursive: true, force: true });
  mkdirSync(folder, { recursive: true });
  const git = (...args) => {
    const done = spawnSync("git", args, { cwd: ROOT, encoding: "utf8" });
    if (done.status !== 0) throw new Error(`git ${args.join(" ")}: ${done.stderr}`);
    return done.stdout;
  };
  for (const file of git("ls-tree", "--name-only", legacyRef, `${TEAM}/`, TRACK).split("\n")) {
    const isPart = file === TRACK || /^team-webrtc[a-z-]*\.ts$/u.test(basename(file));
    if (!isPart) continue;
    const source = git("show", `${legacyRef}:${file}`);
    writeFileSync(
      join(folder, basename(file)),
      source.replaceAll("@codebot/team-client/remote-video-track", "./remote-video-track"),
    );
  }
  return folder;
}

const harness = `
  const { port1, port2 } = new MessageChannel();
  const waiting = new Map();
  let number = 0;
  window.messages = [];
  window.received = [];
  window.lanes = [];
  window.acks = [];
  window.others = [];
  const checksum = (bytes) => bytes.reduce((sum, byte, index) => (sum + byte * ((index % 251) + 1)) >>> 0, 0);
  const videoFrame = (sequence, key, size) => {
    const bytes = new Uint8Array(5 + 4 + 16 + 4 + size);
    const view = new DataView(bytes.buffer);
    bytes.set([0x4f, 0x42, 0x44, 0x31, 4, 0x74, 0x65, 0x73, 0x74, 0x4f, 0x42, 0x48, 0x31]);
    view.setUint32(13, sequence);
    bytes[21] = key ? 1 : 0;
    const body = bytes.subarray(29);
    for (let offset = 0; offset < size; offset += 65536) crypto.getRandomValues(body.subarray(offset, offset + 65536));
    view.setUint32(25, checksum(body));
    return bytes.buffer;
  };
  port1.onmessage = ({ data }) => {
    if (data.type === "command-complete" || data.type === "command-error") {
      waiting.get(data.commandId)?.(data);
      waiting.delete(data.commandId);
      return;
    }
    if (data.type !== "data") { window.messages.push(data); return; }
    if (data.channel !== "desktop") return;
    if (typeof data.data === "string") {
      const inner = JSON.parse(JSON.parse(data.data).data);
      if (inner.type === "lane") {
        window.lanes.push(inner.lane);
        window.lane = inner;
      }
      else if (inner.type === "ack") window.acks.push(inner.sequence);
      else window.others.push(inner.type);
      if (inner.type === "keyframe") window.keyFrameWanted = true;
      return;
    }
    const bytes = new Uint8Array(data.data);
    const view = new DataView(data.data);
    const sequence = view.getUint32(13);
    const body = bytes.subarray(29);
    window.received.push({ sequence, at: performance.now(), whole: view.getUint32(25) === checksum(body), key: bytes[21] === 1 });
    window.command({ type: "send", peerId: "viewer", channel: "desktop", data: window.text({ type: "ack", sequence }) });
  };
  port1.start();
  window.text = (message) => JSON.stringify({ type: "text", streamId: "test", data: JSON.stringify(message) });
  window.command = (command) => new Promise((resolve) => {
    const commandId = String(++number);
    waiting.set(commandId, resolve);
    port1.postMessage({ ...command, commandId });
  });
  window.startFrames = ({ peerId, startKbps }) => {
    let sequence = 0;
    window.framesTimer = setInterval(() => {
      if (window.lane?.full) return;
      sequence += 1;
      window.sentFrames = sequence;
      const key = sequence === 1 || window.keyFrameWanted === true;
      window.keyFrameWanted = false;
      if (key) window.lastKeyFrame = sequence;
      const size = Math.min(30000, ((window.lane?.kbps ?? startKbps) * 1000) / 8 / 30);
      void window.command({ type: "send", peerId, channel: "desktop", data: videoFrame(sequence, key, Math.floor(size)) });
    }, 33);
  };
  window.postMessage("codebot-team-webrtc-port", "*", [port2]);
`;

function startServer(pages) {
  const server = http.createServer((request, response) => {
    const found = pages[new URL(request.url, "http://localhost").pathname];
    response.writeHead(found ? 200 : 404, {
      "content-type": found?.type ?? "text/plain",
      "content-security-policy": "default-src 'none'; connect-src ws:; script-src 'self' 'unsafe-inline'",
    });
    response.end(found?.body ?? "");
  });
  const sockets = new WebSocketServer({ server });
  return new Promise((done) =>
    server.listen(0, "127.0.0.1", () => done({ server, sockets, port: server.address().port })),
  );
}

function startSignal(sockets, relay) {
  let host = null;
  let viewer = null;
  const first = new Set();
  const once = (side) => () => !first.has(side) && Boolean(first.add(side));
  const offers = [];
  const send = (socket, message) => socket?.send(JSON.stringify({ version: 1, ...message }));
  const version = (message) => ({ version: message.version });
  sockets.removeAllListeners("connection");
  sockets.on("connection", (socket) => {
    socket.on("message", (data) => {
      const message = JSON.parse(String(data));
      if (message.type === "hello") {
        const isHost = message.peer === "host";
        if (isHost) host = socket;
        else viewer = socket;
        send(socket, {
          ...version(message),
          type: "ready",
          connectionId: isHost ? null : "connection-1",
          resumeToken: "resume",
          iceServers: [],
        });
        if (!isHost)
          send(host, {
            ...version(message),
            type: "peer-ready",
            connectionId: "connection-1",
            sessionId: "session-1",
            userId: "user-1",
            membershipId: "member-1",
            role: "owner",
            resumed: false,
            sessionExpiresAt: Date.now() + 3_600_000,
          });
        return;
      }
      if (message.type === "offer") offers.push(message.sdp.includes("m=video "));
      const other = socket === host ? viewer : host;
      if (message.type !== "ice-candidate") return send(other, message);
      const fromHost = socket === host;
      const moved = relayCandidate(
        message,
        fromHost ? relay.towardHost : relay.towardViewer,
        once(fromHost ? "host" : "viewer"),
      );
      if (moved) send(other, moved);
    });
  });
  return { offers };
}

async function until(label, check, patience = 15_000) {
  const end = Date.now() + patience;
  while (Date.now() < end) {
    const value = await check();
    if (value) return value;
    await new Promise((done) => setTimeout(done, 50));
  }
  throw new Error(`${label} did not happen in ${patience} ms`);
}

function frameFailures(test, told, sequences, longestGapMs) {
  const failures = [];
  const late = sequences.findIndex((sequence, index) => index > 0 && sequence <= sequences[index - 1]);
  if (late > 0) failures.push(`the frames are not in order: ${sequences[late]} after ${sequences[late - 1]}`);
  const came = new Set(sequences);
  const lost = Array.from({ length: told.sent }, (_, index) => index + 1).filter((sequence) => !came.has(sequence));
  if (lost.some((sequence) => sequence > told.lastKeyFrame))
    failures.push(`${sequences.length} of ${told.sent} frames came, after the key frame ${told.lastKeyFrame} too`);
  if (Math.max(0, ...told.acks) < told.sent) failures.push("the last answer did not reach the host");
  if (test.gapMs && longestGapMs > test.gapMs) failures.push(`the longest gap is ${longestGapMs} ms`);
  return failures;
}

async function run(test, browsers, served) {
  const link = { rtt: 20, jitter: 0, loss: 0, mbit: 0, ...test.link };
  const relay = await makeRelay(link);
  const signal = startSignal(served.sockets, relay);
  const failures = [];
  const open = async (side, kind, browser) => {
    const context = await browser.newContext();
    const page = await context.newPage();
    page.on("pageerror", (error) => {
      if (!test.onlyLane) failures.push(`${side}: ${String(error).slice(0, 300)}`);
    });
    if (kind === "plain") await page.addInitScript("delete window.RTCRtpScriptTransform;");
    await page.goto(`http://127.0.0.1:${served.port}/${kind === "legacy" ? "legacy" : "page"}`);
    await page.evaluate(harness);
    await until(`${side}: bridge-ready`, () =>
      page.evaluate(() => window.messages.some((message) => message.type === "bridge-ready")),
    );
    return { page, context };
  };
  const host = await open("host", test.host, test.hostBrowser === "chromium" ? browsers.chromium : browsers.webkit);
  const viewer = await open("viewer", test.viewer, browsers.webkit);
  const base = {
    type: "connect",
    signalUrl: `ws://127.0.0.1:${served.port}/signal`,
    token: "token",
    iceTransportPolicy: "all",
  };
  const result = { name: test.name, failures };
  try {
    await host.page.evaluate((command) => window.command(command), { ...base, peerId: "host", peer: "host" });
    await until("host signal", () =>
      host.page.evaluate(() => window.messages.some((message) => message.type === "signal-ready")),
    );
    await viewer.page.evaluate((command) => window.command(command), { ...base, peerId: "viewer", peer: "client" });
    const connected = (page) =>
      page.evaluate(() => window.messages.find((message) => message.type === "peer-connected")?.peerId);
    await until("viewer connected", () => connected(viewer.page));
    const peerId = await until("host connected", () => connected(host.page));
    const before = signal.offers.length;
    if (signal.offers.includes(true)) failures.push("the first offer has video");
    await new Promise((done) => setTimeout(done, 300));
    if (signal.offers.length !== before) failures.push("a video offer went out without a remote screen");
    await viewer.page.evaluate(() =>
      window.command({ type: "send", peerId: "viewer", channel: "desktop", data: window.text({ type: "hello" }) }),
    );
    await until("host got the first message", () => host.page.evaluate(() => window.others.includes("hello")));
    await host.page.evaluate((start) => window.startFrames(start), { peerId, startKbps: test.startKbps ?? 8_000 });
    const started = Date.now();
    const seconds = test.seconds ?? 6;
    let restarted = false;
    while (Date.now() - started < seconds * 1_000) {
      await new Promise((done) => setTimeout(done, 100));
      const second = (Date.now() - started) / 1_000;
      if (test.blockAt !== undefined)
        link.blocks =
          second >= test.blockAt && second < (test.openAt ?? Number.POSITIVE_INFINITY) ? isMedia : undefined;
      if (test.restartAt !== undefined && !restarted && second >= test.restartAt) {
        restarted = true;
        await viewer.page.evaluate(() => window.command({ type: "restart-ice", peerId: "viewer" }));
      }
    }
    await host.page.evaluate(() => clearInterval(window.framesTimer));
    await new Promise((done) => setTimeout(done, 700));
    const got = await viewer.page.evaluate(() => ({
      received: window.received,
      messages: window.messages.map((message) => message.type),
    }));
    const told = await host.page.evaluate(() => ({
      lanes: window.lanes,
      acks: window.acks,
      others: window.others,
      sent: window.sentFrames,
      lastKeyFrame: window.lastKeyFrame,
    }));
    const changed = (list) => list.filter((value, index) => index === 0 || value !== list[index - 1]);
    const sequences = got.received.map((frame) => frame.sequence);
    const gaps = got.received.slice(1).map((frame, index) => frame.at - got.received[index].at);
    Object.assign(result, {
      sent: told.sent,
      received: sequences.length,
      longestGapMs: Math.round(Math.max(0, ...gaps)),
      longestGapAfter: sequences[gaps.indexOf(Math.max(...gaps))],
      lanes: changed(told.lanes),
      offers: signal.offers,
      keyFrameRequests: told.others.filter((type) => type === "keyframe").length,
    });
    const usedTrack = told.lanes.includes("track");
    if (usedTrack !== (test.lane === "track")) failures.push(`the lanes were ${told.lanes.join(",") || "none"}`);
    if (test.lane === "track" && test.blockAt === undefined && told.lanes.includes("reliable"))
      failures.push("the track stopped on a link that works");
    if (test.endLane && told.lanes.at(-1) !== test.endLane) failures.push(`the last lane is ${told.lanes.at(-1)}`);
    if (test.blockAt !== undefined && result.keyFrameRequests === 0)
      failures.push("no key frame request after the track stopped");
    if (got.received.some((frame) => !frame.whole)) failures.push("a frame has other bytes");
    if (got.messages.includes("peer-disconnected") || got.messages.includes("peer-error"))
      failures.push("the connection had an error");
    if (!test.onlyLane) failures.push(...frameFailures(test, told, sequences, result.longestGapMs));
  } catch (error) {
    failures.push(String(error));
  }
  await host.context.close();
  await viewer.context.close();
  relay.stop();
  return result;
}

mkdirSync(OUT, { recursive: true });
const script = (body) => ({ type: "text/javascript", body });
const document = (source) => ({
  type: "text/html",
  body: `<!doctype html><script type="module" src="${source}"></script>`,
});
const pagesOf = (name, address, folder) => ({
  [name]: document(`${address}/team-webrtc.js`),
  [`${address}/team-webrtc.js`]: script(bundle(join(folder, "team-webrtc.ts"))),
  ...(existsSync(join(folder, WORKER)) && { [`${address}/${WORKER}`]: script(bundle(join(folder, WORKER))) }),
});
const pages = {
  ...pagesOf("/page", "/team", join(ROOT, TEAM)),
  ...(legacy && pagesOf("/legacy", "/old", legacy)),
};
const served = await startServer(pages);
const browsers = { webkit: await webkit.launch({ headless: true }), chromium: null };
const results = [];
for (const test of CASES) {
  if ((only && test.name !== only) || (test.legacy && !legacyRef)) continue;
  if (test.hostBrowser === "chromium" && !browsers.chromium)
    browsers.chromium = await chromium.launch({ headless: true, channel: "chrome" });
  const result = await run(test, browsers, served);
  results.push(result);
  process.stdout.write(`${result.failures.length === 0 ? "ok  " : "FAIL"} ${JSON.stringify(result)}\n`);
}
await browsers.webkit.close();
await browsers.chromium?.close();
served.sockets.close();
served.server.closeAllConnections();
served.server.close();
writeFileSync(join(OUT, "report.json"), `${JSON.stringify(results, null, 1)}\n`);
process.exit(results.some((result) => result.failures.length > 0) ? 1 : 0);
