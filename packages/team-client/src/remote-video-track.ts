export const REMOTE_VIDEO_TRACK_FEEDBACK_LABEL = "codebot.remote-desktop.video-feedback.v1";
export const REMOTE_VIDEO_TRACK_SDP_LINE = "a=x-codebot-video-track:1";
export const REMOTE_VIDEO_TRACK_TICK_MS = 5;

const PACE_KBPS = 160_000;
const DESKTOP_MAGIC = 0x4f424431;
const VIDEO_MAGIC = 0x4f424831;
const FRAME_MAGIC = 0x43425654;
const FEEDBACK_MAGIC = 0x43425646;
const CHUNK_HEADER_BYTES = 28;
const FRAME_TAIL_BYTES = 8;
const FEEDBACK_HEADER_BYTES = 28;
const FEEDBACK_ENTRY_BYTES = 8;
const FEEDBACK_ENTRIES = 48;
const FEEDBACK_EVERY_MS = 8;
const SMALLEST_CHUNK_BYTES = 1_100;
const CAREFUL_FRAME_BYTES = 16 * 1024;
const LARGEST_FRAME_BYTES = 24 * 1024;
const LARGEST_FRAME_MS = 8;
const MAX_MESSAGE_BYTES = 2 * 1024 * 1024;
const START_KBPS = 19_000;
const SMALLEST_KBPS = 700;
const LARGEST_KBPS = 120_000;
const SLOW_START_BYTES = 48 * 1024;
const WINDOW_SLACK_MS = 30;
const QUEUE_MS = 25;
const QUEUE_CLEAR_MS = 12;
const SLOW_START_QUEUE_MS = 15;
const SAMPLE_WINDOW_MS = 160;
const OVERDUE_MS = 150;
const OVERDUE_CUT = 0.6;
const RATE_WINDOW_MS = 250;
const ROUND_TRIP_BUCKET_MS = 10_000;
const GROW_EVERY_MS = 250;
const GROW_AFTER_MS = 1_000;
const GROW_FAST = 1.05;
const GROW_FAR = 1.12;
const GROW_NEAR = 1.01;
const CEILING_MS = 30_000;
const CUT_EVERY_MS = 200;
const CUT_TO = 0.88;
const ENCODER_SHARE = 0.85;
const SILENT_MS = 1_500;
const PROBE_EVERY_MS = 1_000;
const LOST_MS = 2_000;
const GAP_PATIENCE_MS = 800;
const RELIABLE_PATIENCE_MS = 1_000;
const FULL_MS = 70;
const FULL_CLEAR_MS = 25;
const REPEAT_SLACK_MS = 12;
const MOST_REPEATS = 5;
const COLLAPSE_DRAIN_MS = 150;
const COLLAPSE_SHARE = 0.3;
const COLLAPSE_WINDOW_MS = 100;
const COLLAPSE_LATE_MS = 45;
const STALL_LATE_MS = 115;
const STALL_SETTLE_MS = 40;
const COLLAPSE_FLOOR = 0.05;
const COLLAPSE_CAUTION = 0.5;
const STALL_MS = 30;
const GROW_USED = 0.6;
const COLLAPSE_EVERY_MS = 400;
const COLLAPSE_AFTER_MS = 1_000;
const CLIMB_AFTER_MS = 500;
const CLIMB = 1.2;
const TAIL_POKES_MS = [4, 12, 35, 100];

export interface RemoteVideoFrameInfo {
  streamId: string;
  sequence: number;
  key: boolean;
}

export function remoteVideoFrameInfo(data: ArrayBuffer): RemoteVideoFrameInfo | null {
  if (data.byteLength < 22) return null;
  const view = new DataView(data);
  if (view.getUint32(0) !== DESKTOP_MAGIC) return null;
  const idLength = view.getUint8(4);
  const start = 5 + idLength;
  if (idLength === 0 || start + 16 > data.byteLength || view.getUint32(start) !== VIDEO_MAGIC) return null;
  return {
    streamId: new TextDecoder().decode(new Uint8Array(data, 5, idLength)),
    sequence: view.getUint32(start + 4),
    key: (view.getUint8(start + 12) & 1) === 1,
  };
}

export function remoteVideoTrackOfferSdp(sdp: string): string {
  const payload = /^a=rtpmap:(\d+) VP8\/90000/imu.exec(sdp)?.[1];
  if (payload === undefined) return sdp;
  const rate = ["start", "min", "max"].map((name) => `x-google-${name}-bitrate=${PACE_KBPS}`).join(";");
  const known = `a=fmtp:${payload} `;
  if (sdp.includes(known)) return sdp.replace(known, `${known}${rate};`);
  return sdp.replace(new RegExp(`^(a=rtpmap:${payload} [^\\r\\n]*)`, "mu"), `$1\r\na=fmtp:${payload} ${rate}`);
}

export function announceRemoteVideoTrack(sdp: string): string {
  return sdp.replace(/^(t=[^\r\n]*\r\n)/mu, `$1${REMOTE_VIDEO_TRACK_SDP_LINE}\r\n`);
}

export function announcesRemoteVideoTrack(sdp: string): boolean {
  return sdp.split(/\r?\n/u).includes(REMOTE_VIDEO_TRACK_SDP_LINE);
}

interface Chunk {
  epoch: number;
  sequence: number;
  message: number;
  total: number;
  offset: number;
  after: number;
  data: Uint8Array;
}

export function packRemoteVideoTrackFrame(carrier: Uint8Array, chunks: readonly Uint8Array[]): ArrayBuffer {
  const size = chunks.reduce((sum, chunk) => sum + chunk.byteLength, 0);
  const bytes = new Uint8Array(carrier.byteLength + size + FRAME_TAIL_BYTES);
  bytes.set(carrier);
  let offset = carrier.byteLength;
  for (const chunk of chunks) {
    bytes.set(chunk, offset);
    offset += chunk.byteLength;
  }
  const view = new DataView(bytes.buffer);
  view.setUint32(offset, carrier.byteLength);
  view.setUint32(offset + 4, FRAME_MAGIC);
  return bytes.buffer;
}

export function unpackRemoteVideoTrackFrame(data: ArrayBuffer): { carrier: ArrayBuffer; chunks: Chunk[] } | null {
  const end = data.byteLength - FRAME_TAIL_BYTES;
  if (end < 0) return null;
  const view = new DataView(data);
  const carrierBytes = view.getUint32(end);
  if (view.getUint32(end + 4) !== FRAME_MAGIC || carrierBytes > end) return null;
  const chunks: Chunk[] = [];
  let offset = carrierBytes;
  while (offset + CHUNK_HEADER_BYTES <= end) {
    const length = view.getUint32(offset + 24);
    const start = offset + CHUNK_HEADER_BYTES;
    if (start + length > end) return null;
    chunks.push({
      epoch: view.getUint32(offset),
      sequence: view.getUint32(offset + 4),
      message: view.getUint32(offset + 8),
      total: view.getUint32(offset + 12),
      offset: view.getUint32(offset + 16),
      after: view.getUint32(offset + 20),
      data: new Uint8Array(data, start, length),
    });
    offset = start + length;
  }
  return offset === end ? { carrier: data.slice(0, carrierBytes), chunks } : null;
}

interface Waiting {
  message: number;
  after: number;
  data: Uint8Array;
  offset: number;
}

interface Sent {
  at: number;
  bytes: number;
  chunk: Uint8Array;
  repeatAt: number;
  repeats: number;
}

export interface RemoteVideoTrackSenderPorts {
  now(): number;
  poke(): void;
  rate(kbps: number): void;
  ready(ready: boolean): void;
  full(full: boolean): void;
  restart(): void;
}

export class RemoteVideoTrackSender {
  private readonly ports: RemoteVideoTrackSenderPorts;
  readonly stats = {
    messages: 0,
    chunks: 0,
    cuts: 0,
    silences: 0,
    repeats: 0,
    questions: 0,
    restarts: 0,
    dropped: 0,
    kbps: START_KBPS,
    roundTripMs: 0,
    queueMs: 0,
  };
  private epoch = 1;
  private sequence = 0;
  private message = 0;
  private isReady = false;
  private waiting: Waiting[] = [];
  private waitingBytes = 0;
  private isFull = false;
  private readonly sent = new Map<number, Sent>();
  private inFlight = 0;
  private repeats: Uint8Array[] = [];
  private newestHeard = 0;
  private askedUpTo = 0;
  private kbps = START_KBPS;
  private toldKbps = 0;
  private slowStart = SLOW_START_BYTES;
  private slow = true;
  private samples: { at: number; roundTrip: number }[] = [];
  private buckets: { at: number; least: number }[] = [];
  private received: { at: number; bytes: number }[] = [];
  private congestedAt = 0;
  private cutAt = 0;
  private steadyKbps = START_KBPS;
  private kbpsBeforeRestart = START_KBPS;
  private cutQueue = 0;
  private idleCuts = 0;
  private grownAt = 0;
  private ceiling = { kbps: 0, at: 0 };
  private heardAt = 0;
  private resumedAt = Number.NEGATIVE_INFINITY;
  private askedAt = 0;
  private probedAt = Number.NEGATIVE_INFINITY;
  private tail = TAIL_POKES_MS.length;
  private lastSentAt = 0;
  private arrived: { at: number; bytes: number }[] = [];
  private offered: { at: number; bytes: number }[] = [];
  private restartedAt = Number.NEGATIVE_INFINITY;
  private keyed: Set<string> | null = null;
  private beganAt = 0;
  private climbing = false;

  constructor(ports: RemoteVideoTrackSenderPorts) {
    this.ports = ports;
  }

  get ready(): boolean {
    return this.isReady;
  }

  push(data: ArrayBuffer, after: number): void {
    if (this.outdated(data)) {
      this.stats.dropped += 1;
      return;
    }
    this.message += 1;
    this.waiting.push({ message: this.message, after, data: new Uint8Array(data), offset: 0 });
    this.waitingBytes += data.byteLength;
    this.stats.messages += 1;
    this.tellFull();
    if (this.room() > 0) this.ports.poke();
  }

  take(): Uint8Array[] {
    const now = this.ports.now();
    if (!this.isReady) return this.probe(now);
    const chunks: Uint8Array[] = this.repeats;
    this.repeats = [];
    let room = Math.min(this.room(), this.frameBytes(now));
    while (this.waiting.length > 0 && room > 0) {
      const next = this.waiting[0];
      if (!next) break;
      const left = next.data.byteLength - next.offset;
      const size = Math.min(left, Math.max(Math.floor(room), SMALLEST_CHUNK_BYTES));
      chunks.push(this.chunk(next, size, now));
      next.offset += size;
      room -= size;
      this.waitingBytes -= size;
      if (next.offset >= next.data.byteLength) this.waiting.shift();
    }
    this.tellFull();
    if (chunks.length > 0) {
      this.tail = 0;
      this.lastSentAt = now;
    }
    return chunks;
  }

  wantsMore(): boolean {
    return this.isReady && this.waiting.length > 0 && this.room() > 0;
  }

  feedback(data: ArrayBuffer): void {
    if (data.byteLength < FEEDBACK_HEADER_BYTES) return;
    const view = new DataView(data);
    if (view.getUint32(0) !== FEEDBACK_MAGIC || view.getUint32(4) !== this.epoch) return;
    const now = this.ports.now();
    if (now - this.heardAt > STALL_MS) this.resumedAt = now;
    this.heardAt = now;
    if (!this.isReady) this.begin(now);
    const delivered = view.getUint32(8);
    const count = view.getUint32(24);
    for (let index = 0; index < count; index += 1) {
      const at = FEEDBACK_HEADER_BYTES + index * FEEDBACK_ENTRY_BYTES;
      if (at + FEEDBACK_ENTRY_BYTES > data.byteLength) break;
      const sequence = view.getUint32(at);
      const sent = this.sent.get(sequence);
      this.newestHeard = Math.max(this.newestHeard, sequence === 0 ? this.askedUpTo : sequence);
      if (!sent) continue;
      const roundTrip = Math.max(0.1, now - sent.at - view.getFloat32(at + 4));
      this.arrived.push({ at: now - view.getFloat32(at + 4), bytes: sent.bytes });
      if (sent.repeats === 0) {
        this.samples.push({ at: now, roundTrip });
        this.noteRoundTrip(now, roundTrip);
      }
      this.settle(sequence, sent);
    }
    for (const [sequence, sent] of this.sent) if (sequence <= delivered) this.settle(sequence, sent);
    this.received.push({ at: view.getFloat64(16), bytes: view.getUint32(12) });
    if (!this.checkCollapse(now)) this.control(now);
    if (this.wantsMore()) this.ports.poke();
  }

  tick(): void {
    const now = this.ports.now();
    if (!this.isReady) {
      if (now - this.probedAt >= PROBE_EVERY_MS) this.ports.poke();
      return;
    }
    const outstanding = this.sent.size > 0 || this.waiting.length > 0;
    if (!outstanding) this.askedAt = now;
    else if (now - Math.max(this.heardAt, this.askedAt) > SILENT_MS) {
      this.silence();
      return;
    }
    for (const [sequence, sent] of this.sent) {
      if (now - sent.at < LOST_MS) break;
      this.settle(sequence, sent);
    }
    if (!this.checkCollapse(now)) this.cutOverdue(now);
    this.repeatLate(now);
    this.askAgain(now);
    const tail = TAIL_POKES_MS[this.tail];
    if (this.wantsMore()) this.ports.poke();
    else if (tail !== undefined && now - this.lastSentAt >= tail) {
      this.tail += 1;
      this.ports.poke();
    }
  }

  private outdated(data: ArrayBuffer): boolean {
    if (!this.keyed) return false;
    const info = remoteVideoFrameInfo(data);
    if (!info || this.keyed.has(info.streamId)) return false;
    if (!info.key) return true;
    this.keyed.add(info.streamId);
    return false;
  }

  private carried(now: number): number {
    this.arrived = this.arrived.filter((entry) => now - entry.at <= COLLAPSE_WINDOW_MS);
    return (this.arrived.reduce((sum, entry) => sum + entry.bytes, 0) * 8) / COLLAPSE_WINDOW_MS;
  }

  private sentRate(now: number, least: number): number {
    const end = now - least / 2;
    this.offered = this.offered.filter((entry) => end - entry.at <= COLLAPSE_WINDOW_MS);
    return (this.offered.reduce((sum, entry) => sum + (entry.at <= end ? entry.bytes : 0), 0) * 8) / COLLAPSE_WINDOW_MS;
  }

  private checkCollapse(now: number): boolean {
    const least = this.leastRoundTrip();
    const [oldest] = this.sent.values();
    if (!oldest || !Number.isFinite(least) || this.inFlight < SLOW_START_BYTES) return false;
    if (this.slow || now - this.beganAt < COLLAPSE_AFTER_MS) return false;
    if (now - oldest.at < least + this.collapseLate(now)) return false;
    const carried = this.carried(now);
    if (carried > this.sentRate(now, least) * COLLAPSE_SHARE || (this.inFlight * 8) / carried < COLLAPSE_DRAIN_MS)
      return false;
    const proven = (oldest.bytes * 8) / (now - oldest.at - least / 2);
    return this.restart(now, Math.max(Math.min(carried, proven * COLLAPSE_CAUTION), this.kbps * COLLAPSE_FLOOR));
  }

  private collapseLate(now: number) {
    const steady = now - this.heardAt <= STALL_MS && now - this.resumedAt >= STALL_SETTLE_MS;
    return steady ? COLLAPSE_LATE_MS : STALL_LATE_MS;
  }

  private restart(now: number, carried: number): boolean {
    if (now - this.restartedAt < COLLAPSE_EVERY_MS + 2 * this.leastRoundTrip()) return false;
    this.stats.restarts += 1;
    if (this.heardAt > this.restartedAt) this.kbpsBeforeRestart = this.steadyKbps;
    this.restartedAt = now;
    this.ceiling = { kbps: 0, at: 0 };
    this.climbing = true;
    this.kbps = Math.max(SMALLEST_KBPS, Math.min(this.kbps, carried * CUT_TO));
    this.steadyKbps = this.kbps;
    this.congestedAt = now;
    this.cutAt = now + COLLAPSE_EVERY_MS / 2;
    this.slow = false;
    this.clear();
    this.keyed = new Set();
    this.tellRate(true);
    this.ports.full(false);
    this.ports.restart();
    return true;
  }

  private clear(): void {
    this.epoch += 1;
    this.sequence = 0;
    this.waiting = [];
    this.waitingBytes = 0;
    this.isFull = false;
    this.sent.clear();
    this.repeats = [];
    this.newestHeard = 0;
    this.askedUpTo = 0;
    this.inFlight = 0;
    this.samples = [];
    this.received = [];
    this.arrived = [];
    this.offered = [];
  }

  private tellFull(): void {
    const wait = (this.waitingBytes * 8) / this.kbps;
    const full = wait > (this.isFull ? FULL_CLEAR_MS : FULL_MS);
    if (full === this.isFull) return;
    this.isFull = full;
    this.ports.full(full);
  }

  private probe(now: number): Uint8Array[] {
    if (now - this.probedAt < PROBE_EVERY_MS / 2) return [];
    this.probedAt = now;
    return [this.chunk({ message: 0, after: 0, data: new Uint8Array(0), offset: 0 }, 0, now)];
  }

  private begin(now: number): void {
    this.isReady = true;
    this.beganAt = now;
    this.climbing = false;
    this.askedAt = now;
    this.sent.clear();
    this.inFlight = 0;
    this.congestedAt = now;
    this.grownAt = now;
    this.kbps = Math.min(Math.max(this.kbps, this.steadyKbps), START_KBPS);
    this.ceiling = { kbps: 0, at: 0 };
    this.tellRate(true);
    this.ports.ready(true);
  }

  private silence(): void {
    this.stats.silences += 1;
    if (this.heardAt < this.restartedAt) this.steadyKbps = this.kbpsBeforeRestart;
    this.isReady = false;
    this.clear();
    this.buckets = [];
    this.keyed = null;
    this.slow = true;
    this.slowStart = SLOW_START_BYTES;
    this.ports.ready(false);
  }

  private chunk(source: Waiting, size: number, now: number): Uint8Array {
    this.sequence += 1;
    const bytes = new Uint8Array(CHUNK_HEADER_BYTES + size);
    const view = new DataView(bytes.buffer);
    view.setUint32(0, this.epoch);
    view.setUint32(4, this.sequence);
    view.setUint32(8, source.message);
    view.setUint32(12, source.data.byteLength);
    view.setUint32(16, source.offset);
    view.setUint32(20, source.after);
    view.setUint32(24, size);
    bytes.set(source.data.subarray(source.offset, source.offset + size), CHUNK_HEADER_BYTES);
    this.sent.set(this.sequence, {
      at: now,
      bytes: bytes.byteLength,
      chunk: bytes,
      repeatAt: now + this.repeatAfter(),
      repeats: 0,
    });
    this.inFlight += bytes.byteLength;
    this.offered.push({ at: now, bytes: bytes.byteLength });
    this.stats.chunks += 1;
    return bytes;
  }

  private repeatAfter(): number {
    const least = this.leastRoundTrip();
    return Number.isFinite(least) ? 2 * least + REPEAT_SLACK_MS : LOST_MS;
  }

  private repeatLate(now: number): void {
    for (const [sequence, sent] of this.sent) {
      if (sequence >= this.newestHeard) break;
      if (now < sent.repeatAt || sent.repeats >= MOST_REPEATS || this.stats.queueMs > QUEUE_MS) continue;
      sent.repeats += 1;
      sent.repeatAt = now + this.repeatAfter();
      this.repeats.push(sent.chunk);
      this.stats.repeats += 1;
    }
    if (this.repeats.length > 0) this.ports.poke();
  }

  private askAgain(now: number): void {
    if (this.sent.size === 0 || this.repeats.length > 0) return;
    if (now - Math.max(this.heardAt, this.lastSentAt) < this.repeatAfter()) return;
    const question = new Uint8Array(CHUNK_HEADER_BYTES);
    new DataView(question.buffer).setUint32(0, this.epoch);
    this.askedUpTo = this.sequence + 1;
    this.repeats.push(question);
    this.stats.questions += 1;
    this.ports.poke();
  }

  private settle(sequence: number, sent: Sent): void {
    this.sent.delete(sequence);
    this.inFlight -= sent.bytes;
    if (this.slow) this.slowStart += sent.bytes;
  }

  private leastRoundTrip(): number {
    return this.buckets.reduce((least, bucket) => Math.min(least, bucket.least), Number.POSITIVE_INFINITY);
  }

  private noteRoundTrip(now: number, roundTrip: number): void {
    const last = this.buckets.at(-1);
    if (!last || now - last.at > ROUND_TRIP_BUCKET_MS) {
      this.buckets.push({ at: now, least: roundTrip });
      if (this.buckets.length > 2) this.buckets.shift();
    } else last.least = Math.min(last.least, roundTrip);
  }

  private fullWindow(): number {
    const least = this.leastRoundTrip();
    const roundTrip = Number.isFinite(least) ? least : 50;
    return (this.kbps / 8) * (roundTrip + WINDOW_SLACK_MS) + 2 * SMALLEST_CHUNK_BYTES;
  }

  private stalled(now: number): boolean {
    const least = this.leastRoundTrip();
    const [oldest] = this.sent.values();
    if (this.slow || !oldest || !Number.isFinite(least) || this.inFlight < SLOW_START_BYTES) return false;
    return now - oldest.at > least + STALL_MS && now - this.heardAt > STALL_MS;
  }

  private room(): number {
    if (this.stalled(this.ports.now())) return 0;
    const full = this.fullWindow();
    return (this.slow ? Math.min(full, this.slowStart) : full) - this.inFlight;
  }

  private frameBytes(now: number): number {
    if (!this.calm(now)) return CAREFUL_FRAME_BYTES;
    return Math.max(LARGEST_FRAME_BYTES, (this.kbps / 8) * LARGEST_FRAME_MS);
  }

  private calm(now: number): boolean {
    return !this.slow && now - this.congestedAt > GROW_AFTER_MS;
  }

  private queue(now: number): number {
    this.samples = this.samples.filter((sample) => now - sample.at <= SAMPLE_WINDOW_MS);
    if (this.samples.length < 3) return 0;
    const recent = this.samples.reduce((least, sample) => Math.min(least, sample.roundTrip), Number.POSITIVE_INFINITY);
    return Math.max(0, recent - this.leastRoundTrip());
  }

  private measured(): number {
    const last = this.received.at(-1);
    if (!last) return 0;
    this.received = this.received.filter((entry) => last.at - entry.at <= RATE_WINDOW_MS);
    const first = this.received[0];
    if (!first || last.at - first.at < 40) return 0;
    return ((last.bytes - first.bytes) * 8) / (last.at - first.at);
  }

  private control(now: number): void {
    const queue = this.queue(now);
    const measured = this.measured();
    this.stats.queueMs = queue;
    this.stats.roundTripMs = this.leastRoundTrip();
    if (this.slow && (queue > SLOW_START_QUEUE_MS || this.slowStart >= this.fullWindow())) this.slow = false;
    if (queue > QUEUE_MS) {
      this.congestedAt = now;
      this.climbing = false;
      this.cut(now, queue, measured);
    } else if (queue < QUEUE_CLEAR_MS) {
      this.idleCuts = 0;
      this.grow(now, measured);
    }
    this.tellRate(false);
  }

  private cutOverdue(now: number): void {
    const least = this.leastRoundTrip();
    if (!Number.isFinite(least)) return;
    const [oldest] = this.sent.values();
    const patience = 3 * least + OVERDUE_MS;
    if (!oldest || now - oldest.at < patience || now - this.cutAt < patience) return;
    if (this.cutAt > 0 && this.heardAt <= this.cutAt) return;
    if (this.waiting.length === 0 && this.inFlight < SLOW_START_BYTES) return;
    this.ceiling = { kbps: this.kbps, at: now };
    this.kbps = Math.max(SMALLEST_KBPS, this.kbps * OVERDUE_CUT);
    this.congestedAt = now;
    this.cutAt = now;
    this.stats.cuts += 1;
    this.tellRate(false);
  }

  private cut(now: number, queue: number, measured: number): void {
    const pause = Math.max(CUT_EVERY_MS, 2 * this.leastRoundTrip());
    if (measured <= 0 || now - this.cutAt < pause) return;
    const stays = now - this.cutAt < 4 * pause && queue >= this.cutQueue * 0.8;
    this.idleCuts = stays ? this.idleCuts + 1 : 0;
    this.cutAt = now;
    this.cutQueue = queue;
    if (this.idleCuts >= 4 && measured < this.kbps * 0.7) {
      this.buckets = [{ at: now, least: this.leastRoundTrip() + queue }];
      this.idleCuts = 0;
      return;
    }
    const next = Math.max(SMALLEST_KBPS, measured * CUT_TO);
    if (next >= this.kbps) return;
    this.ceiling = { kbps: measured, at: now };
    this.kbps = next;
    this.stats.cuts += 1;
  }

  private grow(now: number, measured: number): void {
    const calm = this.climbing ? CLIMB_AFTER_MS : GROW_AFTER_MS;
    if (now - this.grownAt < GROW_EVERY_MS || now - this.congestedAt < calm) return;
    this.grownAt = now;
    this.steadyKbps = this.kbps;
    if (measured < this.kbps * GROW_USED) return;
    if (this.climbing) {
      this.kbps = Math.min(LARGEST_KBPS, this.kbps * CLIMB);
      return;
    }
    const known = now - this.ceiling.at < CEILING_MS && this.kbps < this.ceiling.kbps * 1.1;
    const near = known && this.kbps > this.ceiling.kbps * 0.85;
    const far = known && this.kbps < this.ceiling.kbps * 0.5;
    this.kbps = Math.min(LARGEST_KBPS, this.kbps * (near ? GROW_NEAR : far ? GROW_FAR : GROW_FAST));
  }

  private tellRate(always: boolean): void {
    const target = Math.round(this.kbps * ENCODER_SHARE);
    this.stats.kbps = target;
    if (!always && Math.abs(target - this.toldKbps) < this.toldKbps * 0.03) return;
    this.toldKbps = target;
    this.ports.rate(target);
  }
}

export interface RemoteVideoTrackReceiverPorts {
  now(): number;
  deliver(data: ArrayBuffer): void;
  feedback(data: ArrayBuffer): void;
}

export class RemoteVideoTrackReceiver {
  private readonly ports: RemoteVideoTrackReceiverPorts;
  readonly stats = { messages: 0, chunks: 0, lost: 0 };
  private epoch = 0;
  private next = 1;
  private readonly early = new Map<number, { chunk: Chunk; at: number }>();
  private partial: { message: number; bytes: Uint8Array; got: number; after: number } | null = null;
  private held: { data: ArrayBuffer; after: number; at: number }[] = [];
  private arrivals: { sequence: number; at: number }[] = [];
  private bytes = 0;
  private reliable = 0;
  private toldAt = Number.NEGATIVE_INFINITY;
  private unsaid = false;

  constructor(ports: RemoteVideoTrackReceiverPorts) {
    this.ports = ports;
  }

  receive(chunks: readonly Chunk[]): void {
    const now = this.ports.now();
    for (const chunk of chunks) {
      if (chunk.epoch < this.epoch) continue;
      if (chunk.epoch > this.epoch) this.reset(chunk.epoch);
      this.bytes = (this.bytes + chunk.data.byteLength + CHUNK_HEADER_BYTES) >>> 0;
      this.arrivals.push({ sequence: chunk.sequence, at: now });
      this.stats.chunks += 1;
      this.unsaid = true;
      if (chunk.sequence < this.next) continue;
      if (chunk.total === 0) {
        this.next = chunk.sequence + 1;
        continue;
      }
      const early = chunk.sequence > this.next;
      this.early.set(chunk.sequence, { chunk: early ? { ...chunk, data: chunk.data.slice() } : chunk, at: now });
      if (!early) this.advance();
    }
    if (this.unsaid) this.tell(now);
  }

  reliableCount(count: number): void {
    this.reliable = count;
    this.release();
  }

  tick(): void {
    const now = this.ports.now();
    if (this.early.size > 0) {
      const oldest = [...this.early.values()].reduce((least, entry) => Math.min(least, entry.at), now);
      if (now - oldest > GAP_PATIENCE_MS) {
        this.next = [...this.early.keys()].reduce((least, sequence) => Math.min(least, sequence));
        this.partial = null;
        this.stats.lost += 1;
        this.advance();
      }
    }
    this.release();
    if (this.unsaid) this.tell(now);
  }

  private reset(epoch: number): void {
    this.epoch = epoch;
    this.next = 1;
    this.early.clear();
    this.partial = null;
    this.held = [];
    this.arrivals = [];
  }

  private advance(): void {
    for (let entry = this.early.get(this.next); entry; entry = this.early.get(this.next)) {
      this.early.delete(this.next);
      this.next += 1;
      this.add(entry.chunk);
    }
    this.release();
  }

  private add(chunk: Chunk): void {
    if (chunk.total === 0 || chunk.total > MAX_MESSAGE_BYTES) return;
    if (chunk.offset === 0)
      this.partial = { message: chunk.message, bytes: new Uint8Array(chunk.total), got: 0, after: chunk.after };
    const partial = this.partial;
    if (!partial || partial.message !== chunk.message || partial.got !== chunk.offset) return;
    if (chunk.offset + chunk.data.byteLength > partial.bytes.byteLength) return;
    partial.bytes.set(chunk.data, chunk.offset);
    partial.got += chunk.data.byteLength;
    if (partial.got < partial.bytes.byteLength) return;
    this.partial = null;
    this.held.push({ data: partial.bytes.slice().buffer, after: partial.after, at: this.ports.now() });
  }

  private release(): void {
    const now = this.ports.now();
    for (let first = this.held[0]; first; first = this.held[0]) {
      if (first.after > this.reliable && now - first.at < RELIABLE_PATIENCE_MS) return;
      this.held.shift();
      this.stats.messages += 1;
      this.ports.deliver(first.data);
    }
  }

  private tell(now: number): void {
    if (now - this.toldAt < FEEDBACK_EVERY_MS) return;
    this.toldAt = now;
    this.unsaid = false;
    this.arrivals = this.arrivals.slice(-FEEDBACK_ENTRIES);
    const data = new ArrayBuffer(FEEDBACK_HEADER_BYTES + this.arrivals.length * FEEDBACK_ENTRY_BYTES);
    const view = new DataView(data);
    view.setUint32(0, FEEDBACK_MAGIC);
    view.setUint32(4, this.epoch);
    view.setUint32(8, this.next - 1);
    view.setUint32(12, this.bytes);
    view.setFloat64(16, now);
    view.setUint32(24, this.arrivals.length);
    this.arrivals.forEach((arrival, index) => {
      const at = FEEDBACK_HEADER_BYTES + index * FEEDBACK_ENTRY_BYTES;
      view.setUint32(at, arrival.sequence);
      view.setFloat32(at + 4, now - arrival.at);
    });
    this.ports.feedback(data);
  }
}
