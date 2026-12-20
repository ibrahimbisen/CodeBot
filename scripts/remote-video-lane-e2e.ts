import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import {
  RemoteVideoLaneReceiver,
  RemoteVideoLaneSender,
  remoteVideoLaneAckOfText,
  remoteVideoLaneAckText,
  remoteVideoLaneFrame,
} from "@codebot/team-client/remote-video-lane";

const ROOT = resolve(import.meta.dirname, "..");
const OUT = join(ROOT, ".codebot-build/remote-video-lane-e2e");
const FRAME_MS = 1000 / 60;
const RELIABLE_REPAIR_MS = 30;

interface Link {
  roundTripMs: number;
  lossPercent: number;
  burst?: { everyMs: number; lengthMs: number };
  queue?: { everyMs: number; delayMs: number };
}

interface Case {
  name: string;
  link: Link;
  seconds: number;
  frameBytes: number;
  keyEveryFrames: number;
  limits: { gapMs: number; brokenChains: number; overheadPercent?: number; reliableFrames?: number };
}

const CASES: Case[] = [
  {
    name: "clean",
    link: { roundTripMs: 20, lossPercent: 0 },
    seconds: 60,
    frameBytes: 60_000,
    keyEveryFrames: 3_600,
    limits: { gapMs: 30, brokenChains: 0, overheadPercent: 0 },
  },
  {
    name: "loss-1-percent",
    link: { roundTripMs: 20, lossPercent: 1 },
    seconds: 300,
    frameBytes: 12_000,
    keyEveryFrames: 3_600,
    limits: { gapMs: 100, brokenChains: 0 },
  },
  {
    name: "loss-1-percent-large-frames",
    link: { roundTripMs: 20, lossPercent: 1 },
    seconds: 300,
    frameBytes: 60_000,
    keyEveryFrames: 3_600,
    limits: { gapMs: 100, brokenChains: 0 },
  },
  {
    name: "loss-3-percent",
    link: { roundTripMs: 20, lossPercent: 3 },
    seconds: 300,
    frameBytes: 12_000,
    keyEveryFrames: 3_600,
    limits: { gapMs: 250, brokenChains: 0 },
  },
  {
    name: "long-path-loss-1-percent",
    link: { roundTripMs: 100, lossPercent: 1 },
    seconds: 120,
    frameBytes: 12_000,
    keyEveryFrames: 3_600,
    limits: { gapMs: 400, brokenChains: 0 },
  },
  {
    name: "outage-of-2-seconds",
    link: { roundTripMs: 20, lossPercent: 0, burst: { everyMs: 20_000, lengthMs: 2_000 } },
    seconds: 60,
    frameBytes: 12_000,
    keyEveryFrames: 30,
    limits: { gapMs: 2_600, brokenChains: 1_000_000, reliableFrames: 1_000_000 },
  },
  {
    name: "full-queue-loss-3-percent",
    link: { roundTripMs: 20, lossPercent: 3, queue: { everyMs: 4_000, delayMs: 400 } },
    seconds: 20,
    frameBytes: 12_000,
    keyEveryFrames: 3_600,
    limits: { gapMs: 1_000, brokenChains: 1_000_000, reliableFrames: 1_000_000 },
  },
];

interface Timed {
  at: number;
  order: number;
  run: () => void;
}

const earlier = (left: Timed, right: Timed) => left.at < right.at || (left.at === right.at && left.order < right.order);

function pushTimed(heap: Timed[], item: Timed): void {
  heap.push(item);
  let index = heap.length - 1;
  while (index > 0) {
    const parent = (index - 1) >> 1;
    const above = heap[parent];
    if (!above || !earlier(item, above)) break;
    heap[index] = above;
    index = parent;
  }
  heap[index] = item;
}

function popTimed(heap: Timed[]): Timed | undefined {
  const top = heap[0];
  const last = heap.pop();
  if (!top || !last || heap.length === 0) return top;
  let index = 0;
  for (;;) {
    const left = index * 2 + 1;
    if (left >= heap.length) break;
    const right = left + 1;
    const leftItem = heap[left];
    const rightItem = heap[right];
    const child = rightItem && leftItem && earlier(rightItem, leftItem) ? right : left;
    const below = heap[child];
    if (!below || !earlier(below, last)) break;
    heap[index] = below;
    index = child;
  }
  heap[index] = last;
  return top;
}

function randomOf(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let value = state;
    value = Math.imul(value ^ (value >>> 15), value | 1);
    value ^= value + Math.imul(value ^ (value >>> 7), value | 61);
    return ((value ^ (value >>> 14)) >>> 0) / 4_294_967_296;
  };
}

function desktopFrame(sequence: number, key: boolean, bytes: number, random: () => number): ArrayBuffer {
  const streamId = "stream-1";
  const frame = new Uint8Array(5 + streamId.length + 16 + bytes);
  const view = new DataView(frame.buffer);
  frame.set([0x4f, 0x42, 0x44, 0x31, streamId.length]);
  for (let index = 0; index < streamId.length; index += 1) frame[5 + index] = streamId.charCodeAt(index);
  const start = 5 + streamId.length;
  frame.set([0x4f, 0x42, 0x48, 0x31], start);
  view.setUint32(start + 4, sequence);
  frame[start + 12] = key ? 1 : 0;
  for (let index = start + 16; index < frame.length; index += 1) frame[index] = Math.floor(random() * 256);
  return frame.buffer;
}

function sameBytes(left: ArrayBuffer, right: ArrayBuffer): boolean {
  if (left.byteLength !== right.byteLength) return false;
  const a = new Uint8Array(left);
  const b = new Uint8Array(right);
  for (let index = 0; index < a.length; index += 1) if (a[index] !== b[index]) return false;
  return true;
}

function run(test: Case, seed: number) {
  const random = randomOf(seed);
  let now = 0;
  const events: Timed[] = [];
  let order = 0;
  const at = (time: number, action: () => void) => pushTimed(events, { at: time, order: order++, run: action });
  const later = (delay: number, action: () => void) => at(now + delay, action);
  const down = { packets: 0, bytes: 0, lost: 0 };
  const up = { packets: 0, bytes: 0, lost: 0 };
  const lost = () => {
    const burst = test.link.burst;
    if (burst && now % burst.everyMs >= burst.everyMs - burst.lengthMs) return true;
    return random() * 100 < test.link.lossPercent;
  };
  const acks: number[] = [];
  const sent = new Map<number, { data: ArrayBuffer; at: number }>();
  const deliveries: { sequence: number; at: number; delay: number }[] = [];
  const failures: string[] = [];
  let brokenChains = 0;
  let reliableFrames = 0;
  const paint = (data: ArrayBuffer) => {
    {
      const frame = remoteVideoLaneFrame(data);
      if (!frame) {
        failures.push("a delivered message is not a video frame");
        return;
      }
      const original = sent.get(frame.sequence);
      if (!original || !sameBytes(original.data, data)) failures.push(`frame ${frame.sequence} has other bytes`);
      const last = deliveries[deliveries.length - 1];
      if (last && frame.sequence <= last.sequence) failures.push(`frame ${frame.sequence} came after ${last.sequence}`);
      if (last && frame.sequence !== last.sequence + 1 && !frame.key) brokenChains += 1;
      deliveries.push({ sequence: frame.sequence, at: now, delay: now - (original?.at ?? now) });
      sent.delete(frame.sequence);
      const ack = remoteVideoLaneAckOfText(
        remoteVideoLaneAckText({ streamId: frame.streamId, sequence: frame.sequence }),
      );
      if (ack) receiver.ack(ack);
      else failures.push("the ack text does not decode");
    }
  };
  const receiver = new RemoteVideoLaneReceiver({
    now: () => now,
    send: (packet) => {
      up.packets += 1;
      up.bytes += packet.byteLength;
      if (lost()) {
        up.lost += 1;
        return;
      }
      later(test.link.roundTripMs / 2, () => sender.receive(packet));
    },
    deliver: paint,
  });
  const reliable = (data: ArrayBuffer) => {
    reliableFrames += 1;
    const burst = test.link.burst;
    const phase = burst ? now % burst.everyMs : 0;
    const outage = burst && phase >= burst.everyMs - burst.lengthMs ? burst.everyMs - phase : 0;
    later(outage + test.link.roundTripMs / 2 + RELIABLE_REPAIR_MS, () => paint(data));
  };
  const toViewer = (packet: ArrayBuffer) => {
    down.packets += 1;
    down.bytes += packet.byteLength;
    if (lost()) {
      down.lost += 1;
      return;
    }
    const queue = test.link.queue;
    const waits = queue ? queue.delayMs * (1 - Math.abs(1 - ((now % queue.everyMs) * 2) / queue.everyMs)) : 0;
    later(test.link.roundTripMs / 2 + waits, () => receiver.receive(packet));
  };
  const sender = new RemoteVideoLaneSender({
    now: () => now,
    send: toViewer,
    repair: toViewer,
    ack: (ack) => acks.push(ack.sequence),
  });
  const frames = Math.round((test.seconds * 1000) / FRAME_MS);
  let payloadBytes = 0;
  let needKey = true;
  let lastDelivered = 0;
  const tick = () => {
    sender.tick();
    receiver.tick();
    later(4, tick);
  };
  later(0, tick);
  for (let index = 1; index <= frames; index += 1) {
    const sequence = index;
    at(500 + index * FRAME_MS, () => {
      {
        const ready = sender.ready();
        if (!ready && deliveries.length === 0) {
          failures.push(`the lane was not ready for frame ${sequence}`);
          return;
        }
        const newest = deliveries[deliveries.length - 1];
        if (newest && newest.sequence !== lastDelivered) {
          const previous = deliveries[deliveries.length - 2];
          if (previous && newest.sequence !== previous.sequence + 1) needKey = true;
          lastDelivered = newest.sequence;
        }
        const key = needKey || sequence % test.keyEveryFrames === 0;
        needKey = false;
        const data = desktopFrame(sequence, key, key ? test.frameBytes * 4 : test.frameBytes, random);
        payloadBytes += data.byteLength;
        sent.set(sequence, { data, at: now });
        if (ready) sender.sendMessage(data, key);
        else reliable(data);
      }
    });
  }
  const end = 500 + (frames + 60) * FRAME_MS;
  for (;;) {
    const event = popTimed(events);
    if (!event || event.at > end) break;
    now = event.at;
    event.run();
  }
  let gapMs = 0;
  for (let index = 1; index < deliveries.length; index += 1) {
    const current = deliveries[index];
    const previous = deliveries[index - 1];
    if (current && previous) gapMs = Math.max(gapMs, current.at - previous.at);
  }
  const delays = deliveries.map((delivery) => delivery.delay).sort((a, b) => a - b);
  const overheadPercent = payloadBytes > 0 ? Math.round(((down.bytes - payloadBytes) / payloadBytes) * 1000) / 10 : 0;
  const headerPercent = Math.round((16 / 1100) * 1000) / 10;
  const result = {
    name: test.name,
    link: test.link,
    frames,
    delivered: deliveries.length,
    skipped: receiver.stats.skipped,
    brokenChains,
    gapMs: Math.round(gapMs * 10) / 10,
    delayMs: {
      p50: delays[Math.floor(delays.length / 2)] ?? 0,
      p99: delays[Math.floor(delays.length * 0.99)] ?? 0,
      max: delays[delays.length - 1] ?? 0,
    },
    ackedTo: acks[acks.length - 1] ?? 0,
    overheadPercent,
    reliableFrames,
    resendsForEachLoss: down.lost > 0 ? Math.round((sender.stats.resent / down.lost) * 100) / 100 : 0,
    down,
    up,
    sender: sender.stats,
    receiver: receiver.stats,
    failures,
  };
  if (result.gapMs > test.limits.gapMs)
    failures.push(`the longest gap is ${result.gapMs} ms, the limit is ${test.limits.gapMs}`);
  if (brokenChains > test.limits.brokenChains)
    failures.push(`${brokenChains} times a frame came after a lost frame and was not a key frame`);
  if (test.limits.overheadPercent !== undefined && overheadPercent > test.limits.overheadPercent + headerPercent + 0.5)
    failures.push(`the overhead is ${overheadPercent} %`);
  if (reliableFrames > (test.limits.reliableFrames ?? 0))
    failures.push(`${reliableFrames} frames went on the reliable channel`);
  if (result.ackedTo < (deliveries[deliveries.length - 1]?.sequence ?? 0) - 30)
    failures.push("the acks did not reach the sender");
  return result;
}

const only = process.argv.find((argument) => argument.startsWith("--only="))?.slice("--only=".length);
const results = CASES.filter((test) => !only || test.name === only).map((test, index) => run(test, 1_000 + index));
mkdirSync(OUT, { recursive: true });
writeFileSync(join(OUT, "report.json"), `${JSON.stringify(results, null, 1)}\n`);
for (const result of results) {
  const state = result.failures.length === 0 ? "ok  " : "FAIL";
  const delay = `p50 ${result.delayMs.p50.toFixed(1)} p99 ${result.delayMs.p99.toFixed(1)} max ${result.delayMs.max.toFixed(1)}`;
  const failed = result.failures.length > 0 ? ` -- ${result.failures.slice(0, 3).join("; ")}` : "";
  process.stdout.write(
    `${state} ${result.name}: gap ${result.gapMs} ms, delay ${delay} ms, skipped ${result.skipped}, overhead ${result.overheadPercent} %, resent ${result.sender.resent}, recovered ${result.receiver.recovered}${failed}\n`,
  );
}
if (results.some((result) => result.failures.length > 0)) process.exit(1);
