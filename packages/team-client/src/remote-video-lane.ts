export const REMOTE_VIDEO_LANE_LABEL = "codebot.remote-desktop.video.v1";
export const REMOTE_VIDEO_LANE_REPAIR_LABEL = "codebot.remote-desktop.video-repair.v1";
export const REMOTE_VIDEO_LANE_TICK_MS = 4;
export const REMOTE_VIDEO_LANE_QUEUE_BYTES = 1024 * 1024;

const PACKET_DATA = 1;
const PACKET_PARITY = 2;
const PACKET_FEED = 3;
const PACKET_GONE = 4;
const HEADER_BYTES = 16;
const CHUNK_BYTES = 1100;
const SMALLEST_CHUNK_BYTES = 64;
const LARGEST_CHUNK_BYTES = 1200;
const LARGEST_MESSAGE_BYTES = 1024 * 1024 + 128;
const FLAG_KEY = 1;
const FLAG_RESEND = 2;
const FLAG_PROBE = 4;
const WHOLE_MESSAGE = 0xffff;
const HISTORY_MS = 2_500;
const HISTORY_BYTES = 24 * 1024 * 1024;
const RESEND_GAP_MS = 8;
const LONGEST_RESEND_GAP_MS = 500;
const STALL_MS = 700;
const LOST_MS = 1_500;
const OWED_ACK_MS = 300;
const GONE_GAP_MS = 20;
const TAIL_PROBE_MS = 50;
const TAIL_PROBES = 6;
const READY_MS = 3_500;
const FEED_IDLE_MS = 250;
const NACK_HOLD_MS = 3;
const QUIET_MESSAGE_MS = 250;
const FIRST_ROUND_TRIP_MS = 40;
const SHORTEST_RETRY_MS = 12;
const LONGEST_RETRY_MS = 250;
const SHORTEST_GIVE_UP_MS = 1_200;
const LONGEST_GIVE_UP_MS = 2_000;
const WAITING_MESSAGES = 512;
const WAITING_BYTES = 48 * 1024 * 1024;
const LARGEST_FEED_NACKS = 150;
const LOSS_WINDOW_MS = 500;
const LOSS_WINDOW_PACKETS = 20;
const ACK_LIFETIME_MS = 5_000;
const KNOWN_STREAMS = 8;
const FEC_FROM_PERMILLE = 2;
const FEC_SMALLEST_MESSAGE = 12;
const STREAM_ID = /^[A-Za-z0-9_-]{1,64}$/u;
const ACK_TEXT =
  /^\{"type":"text","streamId":"([A-Za-z0-9_-]{1,64})","data":"\{\\"type\\":\\"ack\\",\\"sequence\\":(\d{1,10})\}"\}$/u;

export interface RemoteVideoLaneFrame {
  streamId: string;
  sequence: number;
  key: boolean;
}

export interface RemoteVideoLaneAck {
  streamId: string;
  sequence: number;
}

export function remoteVideoLaneFrame(data: ArrayBuffer): RemoteVideoLaneFrame | null {
  const bytes = new Uint8Array(data);
  if (bytes.length < 5 || bytes[0] !== 0x4f || bytes[1] !== 0x42 || bytes[2] !== 0x44 || bytes[3] !== 0x31) return null;
  const idLength = bytes[4] ?? 0;
  const start = 5 + idLength;
  if (idLength === 0 || idLength > 64 || bytes.length < start + 16) return null;
  if (bytes[start] !== 0x4f || bytes[start + 1] !== 0x42 || bytes[start + 2] !== 0x48 || bytes[start + 3] !== 0x31)
    return null;
  let streamId = "";
  for (let index = 5; index < start; index += 1) streamId += String.fromCharCode(bytes[index] ?? 0);
  if (!STREAM_ID.test(streamId)) return null;
  return {
    streamId,
    sequence: new DataView(data).getUint32(start + 4),
    key: ((bytes[start + 12] ?? 0) & 1) === 1,
  };
}

export function remoteVideoLaneAckOfText(text: string): RemoteVideoLaneAck | null {
  if (text.length > 320) return null;
  const match = ACK_TEXT.exec(text);
  const streamId = match?.[1];
  const sequence = Number(match?.[2]);
  if (streamId === undefined || !Number.isInteger(sequence) || sequence > 0xffffffff) return null;
  return { streamId, sequence };
}

export function remoteVideoLaneAckText(ack: RemoteVideoLaneAck): string {
  return JSON.stringify({
    type: "text",
    streamId: ack.streamId,
    data: JSON.stringify({ type: "ack", sequence: ack.sequence }),
  });
}

export function remoteVideoLaneParityGroups(count: number, lossPermille: number): number {
  if (lossPermille < FEC_FROM_PERMILLE || count <= 0) return 0;
  const share = Math.min(0.3, Math.max(0.06, (lossPermille / 1000) * 5));
  const groups = Math.round(count * share);
  if (groups >= 2) return Math.min(count, groups);
  return count >= FEC_SMALLEST_MESSAGE ? 2 : 0;
}

function packetHeader(
  type: number,
  flags: number,
  message: number,
  total: number,
  index: number,
  groups: number,
  payloadBytes: number,
): { packet: Uint8Array; buffer: ArrayBuffer } {
  const buffer = new ArrayBuffer(HEADER_BYTES + payloadBytes);
  const packet = new Uint8Array(buffer);
  const view = new DataView(buffer);
  packet[0] = type;
  packet[1] = flags;
  view.setUint32(2, message);
  view.setUint32(6, total);
  view.setUint16(10, CHUNK_BYTES);
  view.setUint16(12, index);
  view.setUint16(14, groups);
  return { packet, buffer };
}

interface SentMessage {
  message: number;
  bytes: Uint8Array;
  key: boolean;
  count: number;
  groups: number;
  sentAt: number;
  resentAt: Float64Array;
  resends: Uint8Array;
  streamId: string;
  sequence: number;
  probes: number;
  probedAt: number;
}

export interface RemoteVideoLaneSenderPort {
  send(packet: ArrayBuffer): void;
  repair(packet: ArrayBuffer): void;
  now(): number;
  ack(ack: RemoteVideoLaneAck): void;
}

export interface RemoteVideoLaneSenderStats {
  messages: number;
  packets: number;
  parity: number;
  resent: number;
  gone: number;
  lossPermille: number;
}

export class RemoteVideoLaneSender {
  readonly stats: RemoteVideoLaneSenderStats = {
    messages: 0,
    packets: 0,
    parity: 0,
    resent: 0,
    gone: 0,
    lossPermille: 0,
  };
  private readonly port: RemoteVideoLaneSenderPort;
  private readonly history = new Map<number, SentMessage>();
  private readonly acked = new Map<string, number>();
  private readonly goneAt = new Map<number, number>();
  private historyBytes = 0;
  private next = 1;
  private done = 1;
  private pathMs = 0;
  private owed: { streamId: string; sequence: number; at: number } | null = null;
  private feedAt = Number.NEGATIVE_INFINITY;

  constructor(port: RemoteVideoLaneSenderPort) {
    this.port = port;
  }

  ready(): boolean {
    const now = this.port.now();
    if (now - this.feedAt > READY_MS) return false;
    const oldest = this.history.values().next().value;
    if (!oldest) return true;
    const age = now - oldest.sentAt;
    return age <= STALL_MS || age > HISTORY_MS;
  }

  sendMessage(data: ArrayBuffer, key: boolean): void {
    const bytes = new Uint8Array(data);
    if (bytes.length === 0 || bytes.length > LARGEST_MESSAGE_BYTES) return;
    const now = this.port.now();
    const count = Math.ceil(bytes.length / CHUNK_BYTES);
    const groups = remoteVideoLaneParityGroups(count, this.stats.lossPermille);
    const frame = remoteVideoLaneFrame(data);
    const sent: SentMessage = {
      message: this.next,
      bytes,
      key,
      count,
      groups,
      sentAt: now,
      resentAt: new Float64Array(count),
      resends: new Uint8Array(count),
      streamId: frame?.streamId ?? "",
      sequence: frame?.sequence ?? 0,
      probes: 0,
      probedAt: now,
    };
    this.next += 1;
    this.history.set(sent.message, sent);
    this.historyBytes += bytes.length;
    this.stats.messages += 1;
    for (let index = 0; index < count; index += 1) this.sendData(sent, index, 0);
    for (let group = 0; group < groups; group += 1) this.sendParity(sent, group);
    this.trim(now);
  }

  receive(packet: ArrayBuffer): void {
    if (packet.byteLength < 15) return;
    const bytes = new Uint8Array(packet);
    if (bytes[0] !== PACKET_FEED) return;
    const view = new DataView(packet);
    const now = this.port.now();
    this.feedAt = now;
    const done = view.getUint32(2);
    if (done > this.done && done <= this.next) {
      const newest = this.history.get(done - 1);
      if (newest && newest.sequence > 0) this.owed = { streamId: newest.streamId, sequence: newest.sequence, at: now };
      if (newest) {
        const sample = now - newest.sentAt;
        this.pathMs = this.pathMs === 0 ? sample : this.pathMs + (sample - this.pathMs) / 8;
      }
      for (let message = this.done; message < done; message += 1) this.forget(message);
      this.done = done;
    }
    this.stats.lossPermille = Math.min(1000, view.getUint16(10));
    let offset = 13;
    const ackCount = bytes[12] ?? 0;
    for (let index = 0; index < ackCount; index += 1) {
      const idLength = bytes[offset] ?? 0;
      if (idLength === 0 || idLength > 64 || offset + 1 + idLength + 4 > bytes.length) return;
      let streamId = "";
      for (let at = offset + 1; at <= offset + idLength; at += 1) streamId += String.fromCharCode(bytes[at] ?? 0);
      const sequence = view.getUint32(offset + 1 + idLength);
      offset += 1 + idLength + 4;
      if (!STREAM_ID.test(streamId)) return;
      this.noteAck({ streamId, sequence });
    }
    if (offset + 2 > bytes.length) return;
    const nackCount = view.getUint16(offset);
    offset += 2;
    for (let index = 0; index < nackCount && offset + 6 <= bytes.length; index += 1) {
      this.resend(view.getUint32(offset), view.getUint16(offset + 4), now);
      offset += 6;
    }
    this.probe(now);
  }

  tick(): void {
    const now = this.port.now();
    this.probe(now);
  }

  private probe(now: number): void {
    this.trim(now);
    const newest = this.history.get(this.next - 1);
    if (!newest || this.done > newest.message || !this.ready()) return;
    if (newest.probes >= TAIL_PROBES || now - newest.probedAt < TAIL_PROBE_MS) return;
    newest.probes += 1;
    newest.probedAt = now;
    this.sendData(newest, newest.count - 1, FLAG_PROBE);
  }

  private noteAck(ack: RemoteVideoLaneAck): void {
    const known = this.acked.get(ack.streamId);
    if (known !== undefined && ack.sequence <= known) return;
    if (known === undefined && this.acked.size >= KNOWN_STREAMS) {
      const oldest = this.acked.keys().next().value;
      if (oldest !== undefined) this.acked.delete(oldest);
    }
    this.acked.set(ack.streamId, ack.sequence);
    this.port.ack(ack);
  }

  private resend(message: number, index: number, now: number): void {
    const sent = this.history.get(message);
    if (!sent) {
      if (message >= this.next || now - (this.goneAt.get(message) ?? Number.NEGATIVE_INFINITY) < GONE_GAP_MS) return;
      this.goneAt.set(message, now);
      if (this.goneAt.size > 256) {
        const oldest = this.goneAt.keys().next().value;
        if (oldest !== undefined) this.goneAt.delete(oldest);
      }
      const packet = new Uint8Array(6);
      packet[0] = PACKET_GONE;
      new DataView(packet.buffer).setUint32(2, message);
      this.stats.gone += 1;
      this.port.repair(packet.buffer);
      return;
    }
    const first = index === WHOLE_MESSAGE ? 0 : index;
    const last = index === WHOLE_MESSAGE ? sent.count - 1 : index;
    if (last >= sent.count) return;
    for (let at = first; at <= last; at += 1) {
      const before = sent.resentAt[at] ?? 0;
      const resends = sent.resends[at] ?? 0;
      const gap = Math.min(
        LONGEST_RESEND_GAP_MS,
        resends <= 1 ? RESEND_GAP_MS : Math.max(RESEND_GAP_MS, this.pathMs / 2) * 2 ** (resends - 2),
      );
      if (resends !== 0 && now - before < gap) continue;
      sent.resentAt[at] = now;
      sent.resends[at] = Math.min(255, resends + 1);
      this.stats.resent += 1;
      this.sendData(sent, at, FLAG_RESEND);
    }
  }

  private sendData(sent: SentMessage, index: number, how: number): void {
    const start = index * CHUNK_BYTES;
    const part = sent.bytes.subarray(start, Math.min(sent.bytes.length, start + CHUNK_BYTES));
    const flags = (sent.key ? FLAG_KEY : 0) | how;
    const { packet, buffer } = packetHeader(
      PACKET_DATA,
      flags,
      sent.message,
      sent.bytes.length,
      index,
      sent.groups,
      part.length,
    );
    packet.set(part, HEADER_BYTES);
    this.stats.packets += 1;
    if (how === FLAG_RESEND) this.port.repair(buffer);
    else this.port.send(buffer);
  }

  private sendParity(sent: SentMessage, group: number): void {
    const flags = sent.key ? FLAG_KEY : 0;
    const { packet, buffer } = packetHeader(
      PACKET_PARITY,
      flags,
      sent.message,
      sent.bytes.length,
      group,
      sent.groups,
      CHUNK_BYTES,
    );
    for (let index = group; index < sent.count; index += sent.groups) {
      const start = index * CHUNK_BYTES;
      const end = Math.min(sent.bytes.length, start + CHUNK_BYTES);
      for (let at = start; at < end; at += 1)
        packet[HEADER_BYTES + at - start] = (packet[HEADER_BYTES + at - start] ?? 0) ^ (sent.bytes[at] ?? 0);
    }
    this.stats.parity += 1;
    this.port.send(buffer);
  }

  private forget(message: number): void {
    const sent = this.history.get(message);
    if (!sent) return;
    this.history.delete(message);
    this.historyBytes -= sent.bytes.length;
  }

  private trim(now: number): void {
    let lost: SentMessage | undefined;
    for (const sent of this.history.values()) {
      if (now - sent.sentAt < LOST_MS) break;
      if (sent.sequence > 0) lost = sent;
    }
    if (lost) this.noteAck({ streamId: lost.streamId, sequence: lost.sequence });
    if (this.owed && now - this.owed.at >= OWED_ACK_MS) {
      this.noteAck({ streamId: this.owed.streamId, sequence: this.owed.sequence });
      this.owed = null;
    }
    for (const sent of this.history.values()) {
      if (sent.message === this.next - 1) break;
      if (now - sent.sentAt <= HISTORY_MS && this.historyBytes <= HISTORY_BYTES) break;
      this.forget(sent.message);
    }
  }
}

interface WaitingMessage {
  message: number;
  total: number;
  chunk: number;
  count: number;
  groups: number;
  key: boolean;
  parts: (Uint8Array | undefined)[];
  have: number;
  highest: number;
  parity: Map<number, Uint8Array>;
  firstAt: number;
  lastAt: number;
  gapAt: number;
  nackAt: number;
  askedAt: number;
  ended: boolean;
}

interface UnknownMessage {
  since: number;
  nackAt: number;
}

export interface RemoteVideoLaneReceiverPort {
  send(packet: ArrayBuffer): void;
  now(): number;
  deliver(data: ArrayBuffer): void;
}

export interface RemoteVideoLaneReceiverStats {
  delivered: number;
  skipped: number;
  packets: number;
  repeats: number;
  recovered: number;
  resent: number;
  nacks: number;
  lossPermille: number;
  roundTripMs: number;
}

export class RemoteVideoLaneReceiver {
  readonly stats: RemoteVideoLaneReceiverStats = {
    delivered: 0,
    skipped: 0,
    packets: 0,
    repeats: 0,
    recovered: 0,
    resent: 0,
    nacks: 0,
    lossPermille: 0,
    roundTripMs: FIRST_ROUND_TRIP_MS,
  };
  private readonly port: RemoteVideoLaneReceiverPort;
  private readonly waiting = new Map<number, WaitingMessage>();
  private readonly unknown = new Map<number, UnknownMessage>();
  private readonly acks = new Map<string, { sequence: number; at: number }>();
  private readonly skipped = new Set<number>();
  private waitingBytes = 0;
  private next = 1;
  private highest = 0;
  private feedAt = Number.NEGATIVE_INFINITY;
  private feedDue = false;
  private checkedAt = Number.NEGATIVE_INFINITY;
  private lossAt = Number.NEGATIVE_INFINITY;
  private lossExpected = 0;
  private lossMissed = 0;
  private loss = 0;

  constructor(port: RemoteVideoLaneReceiverPort) {
    this.port = port;
  }

  ack(ack: RemoteVideoLaneAck): void {
    if (!STREAM_ID.test(ack.streamId)) return;
    const now = this.port.now();
    const known = this.acks.get(ack.streamId);
    if (!known && this.acks.size >= KNOWN_STREAMS) return;
    this.acks.set(ack.streamId, { sequence: Math.max(known?.sequence ?? 0, ack.sequence), at: now });
    this.check(now, true);
  }

  receive(packet: ArrayBuffer): void {
    const bytes = new Uint8Array(packet);
    const now = this.port.now();
    const type = bytes[0];
    if (type === PACKET_GONE && bytes.length >= 6) {
      this.giveUp(new DataView(packet).getUint32(2));
      this.advance();
    } else if ((type === PACKET_DATA || type === PACKET_PARITY) && bytes.length > HEADER_BYTES) {
      this.take(bytes, new DataView(packet), now);
    }
    if (now - this.checkedAt >= REMOTE_VIDEO_LANE_TICK_MS / 2) this.check(now, false);
  }

  tick(): void {
    this.check(this.port.now(), false);
  }

  private take(bytes: Uint8Array, view: DataView, now: number): void {
    const parity = bytes[0] === PACKET_PARITY;
    const flags = bytes[1] ?? 0;
    const repaired = (flags & FLAG_RESEND) !== 0;
    const message = view.getUint32(2);
    const total = view.getUint32(6);
    const chunk = view.getUint16(10);
    const index = view.getUint16(12);
    const groups = view.getUint16(14);
    this.stats.packets += 1;
    if (message < this.next) {
      this.stats.repeats += 1;
      return;
    }
    if (message >= this.next + WAITING_MESSAGES) return;
    if (this.skipped.has(message)) {
      this.stats.repeats += 1;
      return;
    }
    if (total === 0 || total > LARGEST_MESSAGE_BYTES || chunk < SMALLEST_CHUNK_BYTES || chunk > LARGEST_CHUNK_BYTES)
      return;
    const count = Math.ceil(total / chunk);
    if (groups > count || index >= (parity ? groups : count)) return;
    const payload = bytes.subarray(HEADER_BYTES);
    const expected = parity ? chunk : Math.min(chunk, total - index * chunk);
    if (payload.length !== expected) return;
    let entry = this.waiting.get(message);
    if (!entry) {
      entry = {
        message,
        total,
        chunk,
        count,
        groups,
        key: (flags & FLAG_KEY) !== 0,
        parts: new Array<Uint8Array | undefined>(count).fill(undefined),
        have: 0,
        highest: -1,
        parity: new Map(),
        firstAt: now,
        lastAt: now,
        gapAt: 0,
        nackAt: 0,
        askedAt: 0,
        ended: false,
      };
      this.waiting.set(message, entry);
      this.unknown.delete(message);
      if (!repaired) this.noteHighest(message, now);
    } else if (entry.total !== total || entry.chunk !== chunk || entry.groups !== groups) return;
    entry.lastAt = now;
    if (parity) {
      entry.ended = true;
      if (!entry.parity.has(index)) {
        entry.parity.set(index, payload.slice());
        this.waitingBytes += payload.length;
      }
      this.recover(entry, index);
    } else {
      if (entry.parts[index]) {
        this.stats.repeats += 1;
        return;
      }
      if (repaired) {
        this.stats.resent += 1;
        this.lossMissed += 1;
        if (entry.askedAt > 0) this.noteRoundTrip(now - entry.askedAt);
        entry.askedAt = 0;
      }
      this.fill(entry, index, payload.slice());
      if (!repaired) {
        entry.highest = Math.max(entry.highest, index);
        if (index === count - 1) entry.ended = true;
      }
      if (entry.groups > 0) this.recover(entry, index % entry.groups);
    }
    if (entry.have < entry.count && entry.gapAt === 0 && this.missing(entry, now).length > 0) entry.gapAt = now;
    if (entry.have === entry.count) this.advance();
    if (this.waitingBytes > WAITING_BYTES) {
      this.giveUp(this.next);
      this.advance();
    }
  }

  private fill(entry: WaitingMessage, index: number, payload: Uint8Array): void {
    entry.parts[index] = payload;
    entry.have += 1;
    this.waitingBytes += payload.length;
  }

  private recover(entry: WaitingMessage, group: number): void {
    const parity = entry.parity.get(group);
    if (!parity || entry.groups === 0) return;
    let absent = -1;
    for (let index = group; index < entry.count; index += entry.groups) {
      if (entry.parts[index]) continue;
      if (absent >= 0) return;
      absent = index;
    }
    if (absent < 0) return;
    const whole = parity.slice();
    for (let index = group; index < entry.count; index += entry.groups) {
      const part = entry.parts[index];
      if (!part) continue;
      for (let at = 0; at < part.length; at += 1) whole[at] = (whole[at] ?? 0) ^ (part[at] ?? 0);
    }
    this.stats.recovered += 1;
    this.lossMissed += 1;
    this.fill(entry, absent, whole.subarray(0, Math.min(entry.chunk, entry.total - absent * entry.chunk)));
  }

  private noteHighest(message: number, now: number): void {
    if (message <= this.highest) return;
    for (let before = Math.max(this.next, this.highest + 1); before < message; before += 1)
      if (!this.waiting.has(before)) this.unknown.set(before, { since: now, nackAt: 0 });
    for (const entry of this.waiting.values()) if (entry.message < message) entry.ended = true;
    this.highest = message;
  }

  private noteRoundTrip(sample: number): void {
    const bounded = Math.min(1_000, Math.max(1, sample));
    this.stats.roundTripMs = this.stats.roundTripMs * 0.8 + bounded * 0.2;
  }

  private missing(entry: WaitingMessage, now: number): number[] {
    const whole = entry.ended || now - entry.lastAt >= QUIET_MESSAGE_MS;
    const end = whole ? entry.count : entry.highest;
    const absent: number[] = [];
    for (let index = 0; index < end; index += 1) if (!entry.parts[index]) absent.push(index);
    return absent;
  }

  private abandon(message: number): boolean {
    const entry = this.waiting.get(message);
    if (entry) {
      if (entry.have === entry.count) return false;
      this.lossMissed += entry.count - entry.have;
      this.lossExpected += entry.count;
      this.drop(entry);
    } else if (!this.unknown.delete(message)) return false;
    this.stats.skipped += 1;
    return true;
  }

  private giveUp(message: number): void {
    if (message >= this.next && this.abandon(message)) this.skipped.add(message);
  }

  private drop(entry: WaitingMessage): void {
    this.waiting.delete(entry.message);
    for (const part of entry.parts) if (part) this.waitingBytes -= part.length;
    for (const part of entry.parity.values()) this.waitingBytes -= part.length;
  }

  private advance(): void {
    let key = 0;
    for (const entry of this.waiting.values())
      if (entry.key && entry.have === entry.count && entry.message > key) key = entry.message;
    for (;;) {
      const entry = this.waiting.get(this.next);
      if (entry && entry.have === entry.count && (this.next >= key || entry.message === key)) {
        this.drop(entry);
        this.lossExpected += entry.count;
        this.next += 1;
        this.feedDue = true;
        const data = this.join(entry);
        const frame = remoteVideoLaneFrame(data);
        if (frame && (this.acks.get(frame.streamId)?.sequence ?? 0) >= frame.sequence) continue;
        this.stats.delivered += 1;
        this.port.deliver(data);
        continue;
      }
      if (this.skipped.delete(this.next)) {
        this.next += 1;
        this.feedDue = true;
        continue;
      }
      if (this.next < key) {
        if (entry) {
          this.lossExpected += entry.count;
          this.drop(entry);
          this.stats.skipped += 1;
        } else this.abandon(this.next);
        this.next += 1;
        this.feedDue = true;
        continue;
      }
      break;
    }
  }

  private join(entry: WaitingMessage): ArrayBuffer {
    const whole = new Uint8Array(entry.total);
    for (let index = 0; index < entry.count; index += 1) {
      const part = entry.parts[index];
      if (part) whole.set(part, index * entry.chunk);
    }
    return whole.buffer;
  }

  private check(now: number, ackChanged: boolean): void {
    this.checkedAt = now;
    const retry = Math.min(LONGEST_RETRY_MS, Math.max(SHORTEST_RETRY_MS, this.stats.roundTripMs * 0.5 + 4));
    const patience = Math.min(LONGEST_GIVE_UP_MS, Math.max(SHORTEST_GIVE_UP_MS, this.stats.roundTripMs * 6));
    const nacks: [number, number][] = [];
    let gaveUp = false;
    for (const [message, state] of this.unknown) {
      if (message < this.next) {
        this.unknown.delete(message);
        continue;
      }
      if (now - state.since > patience) {
        this.giveUp(message);
        gaveUp = true;
        continue;
      }
      if (now - state.since < NACK_HOLD_MS || now - state.nackAt < retry) continue;
      if (nacks.length >= LARGEST_FEED_NACKS) break;
      state.nackAt = now;
      nacks.push([message, WHOLE_MESSAGE]);
    }
    for (const entry of this.waiting.values()) {
      if (entry.have === entry.count) continue;
      const absent = this.missing(entry, now);
      if (absent.length === 0) {
        entry.gapAt = 0;
        entry.nackAt = 0;
        continue;
      }
      if (entry.gapAt === 0) entry.gapAt = now;
      if (now - entry.gapAt > patience) {
        this.giveUp(entry.message);
        gaveUp = true;
        continue;
      }
      if (now - entry.gapAt < NACK_HOLD_MS || (entry.nackAt > 0 && now - entry.nackAt < retry)) continue;
      if (nacks.length + absent.length > LARGEST_FEED_NACKS) {
        if (nacks.length > 0) break;
        absent.length = LARGEST_FEED_NACKS;
      }
      if (entry.nackAt === 0) entry.askedAt = now;
      entry.nackAt = now;
      for (const index of absent) nacks.push([entry.message, index]);
    }
    if (gaveUp) this.advance();
    this.measureLoss(now);
    if (nacks.length > 0 || ackChanged || this.feedDue || now - this.feedAt >= FEED_IDLE_MS) this.feed(now, nacks);
  }

  private measureLoss(now: number): void {
    if (now - this.lossAt < LOSS_WINDOW_MS) return;
    this.lossAt = now;
    if (this.lossExpected < LOSS_WINDOW_PACKETS) {
      if (this.lossExpected === 0 && this.lossMissed === 0) this.loss *= 0.9;
      this.stats.lossPermille = Math.round(this.loss * 1000);
      return;
    }
    const sample = Math.min(1, this.lossMissed / this.lossExpected);
    this.loss = sample > this.loss ? (sample + this.loss) / 2 : this.loss * 0.85 + sample * 0.15;
    this.lossExpected = 0;
    this.lossMissed = 0;
    this.stats.lossPermille = Math.round(this.loss * 1000);
  }

  private feed(now: number, nacks: [number, number][]): void {
    for (const [streamId, ack] of this.acks) if (now - ack.at > ACK_LIFETIME_MS) this.acks.delete(streamId);
    let ackBytes = 0;
    for (const streamId of this.acks.keys()) ackBytes += 1 + streamId.length + 4;
    const packet = new Uint8Array(13 + ackBytes + 2 + nacks.length * 6);
    const view = new DataView(packet.buffer);
    packet[0] = PACKET_FEED;
    view.setUint32(2, this.next);
    view.setUint32(6, this.highest);
    view.setUint16(10, Math.min(1000, this.stats.lossPermille));
    packet[12] = this.acks.size;
    let offset = 13;
    for (const [streamId, ack] of this.acks) {
      packet[offset] = streamId.length;
      for (let index = 0; index < streamId.length; index += 1) packet[offset + 1 + index] = streamId.charCodeAt(index);
      view.setUint32(offset + 1 + streamId.length, ack.sequence);
      offset += 1 + streamId.length + 4;
    }
    view.setUint16(offset, nacks.length);
    offset += 2;
    for (const [message, index] of nacks) {
      view.setUint32(offset, message);
      view.setUint16(offset + 4, index);
      offset += 6;
    }
    this.stats.nacks += nacks.length;
    this.feedAt = now;
    this.feedDue = false;
    this.port.send(packet.buffer);
  }
}
