import {
  WEB_PATH_GREETING_LIMIT_MS,
  WEB_PATH_KEEPALIVE_MS,
  WEB_PATH_MESSAGE_BYTES_LIMIT,
  WEB_PATH_MESSAGE_OVERHEAD_BYTES,
  WEB_PATH_SILENCE_LIMIT_MS,
  WEB_PATH_WINDOW_BYTES,
} from "@codebot/contracts/signal-protocol/web-path";
import {
  decodeWebPathFrame,
  decodeWebPathRecord,
  encodeWebPathFrame,
  encodeWebPathRecord,
  WEB_PATH_CHANNELS,
  WEB_PATH_FRAGMENT_BYTES,
  WEB_PATH_LINK_ID_BYTES,
  WEB_PATH_PAYLOAD_BYTES_LIMIT,
  type WebPathChannel,
  type WebPathFragment,
  type WebPathFrame,
  type WebPathRecord,
  webPathBinding,
  webPathPrologue,
  webPathRecordHeader,
} from "@codebot/contracts/team-protocol/web-path-v1";
import { answerNoise, type NoiseInitiator, openNoise, sealNoise, startNoise, type WebPathKeys } from "./web-path-noise";

const EPHEMERAL_KEY_BYTES = 32;
const RECEIPT_DELAY_MS = 150;
const RECEIPT_BYTES = WEB_PATH_WINDOW_BYTES / 4;
const QUEUE_BYTES_LIMIT = 8 * 1024 * 1024;
const FILES_TURN = 8;

export type WebPathData = string | Uint8Array;

export type WebPathFailure =
  | "invalid_frame"
  | "wrong_key"
  | "missing_record"
  | "unknown_link"
  | "payload_too_large"
  | "closed";

export interface WebPathPipe {
  send(message: Uint8Array): void;
  close(): void;
}

export interface WebPathSessionOptions {
  hostId: string;
  sessionId: string;
  randomBytes: (size: number) => Uint8Array;
  onOpen: (binding: string) => void;
  onData: (channel: WebPathChannel, data: WebPathData) => void;
  onPipeChanged?: (connected: boolean) => void;
  onEnded?: () => void;
  onFailed: (reason: WebPathFailure) => void;
}

export interface WebPathClientOptions extends WebPathSessionOptions {
  greetingLimitMs?: number;
  onAttachFailed?: () => void;
}

export type WebPathRefusedSend = WebPathFailure | "queue_full" | "ended";

export class WebPathError extends Error {
  readonly reason: WebPathRefusedSend;

  constructor(reason: WebPathRefusedSend) {
    super(`The web path stopped: ${reason}.`);
    this.name = "WebPathError";
    this.reason = reason;
  }
}

interface SentRecord {
  sequence: number;
  message: Uint8Array;
}

interface QueuedPayload {
  text: boolean;
  bytes: Uint8Array;
  offset: number;
  resolve: () => void;
  reject: (error: WebPathError) => void;
}

interface PartialPayload {
  text: boolean;
  parts: Uint8Array[];
  bytes: number;
}

interface Finish {
  promise: Promise<void>;
  resolve: () => void;
  reject: (error: WebPathError) => void;
  sequence: number | null;
}

type Timer = ReturnType<typeof setTimeout>;

abstract class WebPathSession {
  protected readonly options: WebPathSessionOptions;
  protected keys: WebPathKeys | null = null;
  #pipe: WebPathPipe | null = null;
  #failure: WebPathFailure | null = null;
  #sequence = 0;
  #confirmedThrough = 0;
  #receivedThrough = 0;
  #sent: SentRecord[] = [];
  #sentBytes = 0;
  #queues: Record<WebPathChannel, QueuedPayload[]> = { rpc: [], events: [], files: [] };
  #queuedBytes = 0;
  #sinceFiles = 0;
  #sinceEvents = 0;
  #partial = new Map<WebPathChannel, PartialPayload>();
  #unreportedBytes = 0;
  #receiptTimer: Timer | null = null;
  #keepaliveTimer: Timer | null = null;
  #sentAt = 0;
  #heardAt = 0;
  #finish: Finish | null = null;
  #otherEnded = false;

  constructor(options: WebPathSessionOptions) {
    this.options = options;
  }

  get connected(): boolean {
    return this.#pipe !== null;
  }

  get failure(): WebPathFailure | null {
    return this.#failure;
  }

  send(channel: WebPathChannel, data: WebPathData): Promise<void> {
    if (this.#failure) return Promise.reject(new WebPathError(this.#failure));
    if (this.#finish) return Promise.reject(new WebPathError("ended"));
    const text = !(data instanceof Uint8Array);
    const bytes = text ? new TextEncoder().encode(data) : data.slice();
    if (bytes.byteLength > WEB_PATH_PAYLOAD_BYTES_LIMIT) return Promise.reject(new WebPathError("payload_too_large"));
    if (this.#queuedBytes + bytes.byteLength > QUEUE_BYTES_LIMIT) return Promise.reject(new WebPathError("queue_full"));
    this.#queuedBytes += bytes.byteLength;
    return new Promise((resolve, reject) => {
      this.#queues[channel].push({ text, bytes, offset: 0, resolve, reject });
      this.#pump();
    });
  }

  finish(): Promise<void> {
    if (this.#failure) return Promise.reject(new WebPathError(this.#failure));
    if (!this.#finish) {
      this.#finish = newFinish();
      this.#pump();
    }
    return this.#finish.promise;
  }

  receive(pipe: WebPathPipe, message: Uint8Array): void {
    if (this.#failure) return;
    if (!this.expects(pipe)) {
      pipe.close();
      return;
    }
    let frame: WebPathFrame;
    try {
      if (message.byteLength > WEB_PATH_MESSAGE_BYTES_LIMIT) throw new Error("The web path message is too large.");
      frame = decodeWebPathFrame(message);
    } catch {
      this.receiveInvalid(pipe);
      return;
    }
    if (frame.type !== "record") {
      this.receiveGreeting(pipe, frame);
      return;
    }
    if (pipe === this.#pipe) this.#receiveRecord(frame.sequence, frame.sealed);
  }

  pipeClosed(pipe: WebPathPipe): void {
    if (pipe !== this.#pipe) return;
    this.#pipe = null;
    this.#clearTimers();
    this.options.onPipeChanged?.(false);
  }

  close(): void {
    this.#stop("closed");
  }

  protected expects(pipe: WebPathPipe): boolean {
    return pipe === this.#pipe;
  }

  protected receiveInvalid(_pipe: WebPathPipe): void {
    this.fail("invalid_frame");
  }

  protected abstract receiveGreeting(pipe: WebPathPipe, frame: Exclude<WebPathFrame, { type: "record" }>): void;

  protected resumeFrame(linkId: Uint8Array): Uint8Array {
    return encodeWebPathFrame({ type: "resume", linkId, receivedThrough: this.#receivedThrough });
  }

  protected opened(keys: WebPathKeys, pipe: WebPathPipe): void {
    this.keys = keys;
    this.options.onOpen(webPathBinding(keys.handshakeHash));
    this.moveTo(pipe, 0);
  }

  protected moveTo(pipe: WebPathPipe, otherReceivedThrough: number): void {
    if (this.#failure) {
      pipe.close();
      return;
    }
    if (otherReceivedThrough > this.#sequence) {
      pipe.close();
      this.fail("missing_record");
      return;
    }
    const previous = this.#pipe;
    this.#pipe = pipe;
    this.#heardAt = Date.now();
    this.#sentAt = Date.now();
    if (previous && previous !== pipe) previous.close();
    for (const record of this.#sent) if (record.sequence > otherReceivedThrough) this.#write(record.message);
    this.#keepAliveLater();
    this.options.onPipeChanged?.(true);
    this.#pump();
  }

  protected fail(reason: WebPathFailure): void {
    if (this.#failure) return;
    this.#stop(reason);
    this.options.onFailed(reason);
  }

  protected onStopped(): void {}

  #stop(reason: WebPathFailure): void {
    if (this.#failure) return;
    this.#failure = reason;
    this.#clearTimers();
    const pipe = this.#pipe;
    this.#pipe = null;
    pipe?.close();
    this.onStopped();
    for (const channel of WEB_PATH_CHANNELS)
      for (const queued of this.#queues[channel].splice(0)) queued.reject(new WebPathError(reason));
    this.#finish?.reject(new WebPathError(reason));
    this.#queuedBytes = 0;
    this.#sent = [];
    this.#sentBytes = 0;
    this.#partial.clear();
    this.keys?.send.fill(0);
    this.keys?.receive.fill(0);
    this.keys = null;
  }

  #receiveRecord(sequence: number, sealed: Uint8Array): void {
    if (!this.keys || sequence <= this.#receivedThrough) return;
    if (sequence !== this.#receivedThrough + 1) {
      this.fail("missing_record");
      return;
    }
    let plain: Uint8Array;
    try {
      plain = openNoise(this.keys.receive, sequence, webPathRecordHeader(sequence), sealed);
    } catch {
      this.fail("wrong_key");
      return;
    }
    this.#receivedThrough = sequence;
    this.#heardAt = Date.now();
    let record: WebPathRecord;
    try {
      record = decodeWebPathRecord(plain);
      this.#confirm(record.receivedThrough);
    } catch {
      this.fail("invalid_frame");
      return;
    }
    const { fragment, end } = record;
    if (this.#otherEnded && (fragment || end)) {
      this.fail("invalid_frame");
      return;
    }
    if (fragment) {
      this.#reportLater(sealed.byteLength + WEB_PATH_MESSAGE_OVERHEAD_BYTES);
      this.#take(fragment);
    }
    if (end) this.#takeEnd();
    this.#pump();
  }

  #take(fragment: WebPathFragment): void {
    const partial = this.#partial.get(fragment.channel) ?? { text: fragment.text, parts: [], bytes: 0 };
    if (partial.text !== fragment.text) {
      this.fail("invalid_frame");
      return;
    }
    partial.parts.push(fragment.bytes);
    partial.bytes += fragment.bytes.byteLength;
    if (partial.bytes > WEB_PATH_PAYLOAD_BYTES_LIMIT) {
      this.fail("payload_too_large");
      return;
    }
    if (!fragment.last) {
      this.#partial.set(fragment.channel, partial);
      return;
    }
    this.#partial.delete(fragment.channel);
    const bytes = joinParts(partial);
    let data: WebPathData;
    try {
      data = partial.text ? new TextDecoder("utf-8", { fatal: true }).decode(bytes) : bytes;
    } catch {
      this.fail("invalid_frame");
      return;
    }
    this.options.onData(fragment.channel, data);
  }

  #takeEnd(): void {
    if (this.#partial.size > 0) {
      this.fail("invalid_frame");
      return;
    }
    this.#otherEnded = true;
    this.#sendRecord(null);
    this.options.onEnded?.();
  }

  #confirm(through: number): void {
    if (through > this.#sequence) throw new Error("The other side confirmed a record that was not sent.");
    if (through <= this.#confirmedThrough) return;
    this.#confirmedThrough = through;
    let confirmed = 0;
    for (const record of this.#sent) {
      if (record.sequence > through) break;
      confirmed += 1;
      this.#sentBytes -= windowCost(record.message);
    }
    this.#sent.splice(0, confirmed);
    const end = this.#finish?.sequence ?? null;
    if (end !== null && through >= end) this.#finish?.resolve();
  }

  #pump(): void {
    while (this.#pipe && this.keys && this.#sentBytes < WEB_PATH_WINDOW_BYTES) {
      const channel = this.#nextChannel();
      if (!channel) {
        if (this.#finish?.sequence === null) this.#finish.sequence = this.#sendRecord(null, true);
        return;
      }
      const queued = this.#queues[channel][0];
      if (!queued) return;
      const bytes = queued.bytes.subarray(queued.offset, queued.offset + WEB_PATH_FRAGMENT_BYTES);
      queued.offset += bytes.byteLength;
      this.#queuedBytes -= bytes.byteLength;
      const last = queued.offset >= queued.bytes.byteLength;
      if (last) this.#queues[channel].shift();
      this.#sendRecord({ channel, text: queued.text, last, bytes });
      if (last) queued.resolve();
    }
  }

  #nextChannel(): WebPathChannel | null {
    const { rpc, events, files } = this.#queues;
    if (files.length > 0 && ((rpc.length === 0 && events.length === 0) || this.#sinceFiles >= FILES_TURN)) {
      this.#sinceFiles = 0;
      return "files";
    }
    this.#sinceFiles += 1;
    if (events.length > 0 && (rpc.length === 0 || this.#sinceEvents > 0)) {
      this.#sinceEvents = 0;
      return "events";
    }
    this.#sinceEvents += 1;
    return rpc.length > 0 ? "rpc" : null;
  }

  #sendRecord(fragment: WebPathFragment | null, end = false): number | null {
    if (!this.keys || !this.#pipe) return null;
    this.#sequence += 1;
    const sequence = this.#sequence;
    const plain = encodeWebPathRecord({ receivedThrough: this.#receivedThrough, fragment, end });
    const sealed = sealNoise(this.keys.send, sequence, webPathRecordHeader(sequence), plain);
    const message = encodeWebPathFrame({ type: "record", sequence, sealed });
    this.#sent.push({ sequence, message });
    this.#sentBytes += windowCost(message);
    this.#unreportedBytes = 0;
    if (this.#receiptTimer !== null) clearTimeout(this.#receiptTimer);
    this.#receiptTimer = null;
    this.#write(message);
    return sequence;
  }

  #write(message: Uint8Array): void {
    this.#sentAt = Date.now();
    this.#pipe?.send(message);
  }

  #reportLater(bytes: number): void {
    this.#unreportedBytes += bytes;
    if (this.#unreportedBytes >= RECEIPT_BYTES) {
      this.#sendRecord(null);
      return;
    }
    this.#receiptTimer ??= setTimeout(() => {
      this.#receiptTimer = null;
      if (this.#unreportedBytes > 0) this.#sendRecord(null);
    }, RECEIPT_DELAY_MS);
  }

  #keepAliveLater(): void {
    if (this.#keepaliveTimer !== null) clearTimeout(this.#keepaliveTimer);
    const wait = Math.max(0, this.#sentAt + WEB_PATH_KEEPALIVE_MS - Date.now());
    this.#keepaliveTimer = setTimeout(() => {
      const pipe = this.#pipe;
      if (!pipe) return;
      if (Date.now() - this.#heardAt >= WEB_PATH_SILENCE_LIMIT_MS) {
        this.pipeClosed(pipe);
        pipe.close();
        return;
      }
      if (Date.now() - this.#sentAt >= WEB_PATH_KEEPALIVE_MS) this.#sendRecord(null);
      this.#keepAliveLater();
    }, wait);
  }

  #clearTimers(): void {
    if (this.#receiptTimer !== null) clearTimeout(this.#receiptTimer);
    if (this.#keepaliveTimer !== null) clearTimeout(this.#keepaliveTimer);
    this.#receiptTimer = null;
    this.#keepaliveTimer = null;
  }
}

interface PendingLine {
  pipe: WebPathPipe;
  noise: NoiseInitiator | null;
  timer: Timer;
}

export class WebPathClientSession extends WebPathSession {
  readonly #greetingLimitMs: number;
  readonly #onAttachFailed: () => void;
  #linkId: Uint8Array | null = null;
  #pending: PendingLine | null = null;

  constructor(options: WebPathClientOptions) {
    super(options);
    this.#greetingLimitMs = options.greetingLimitMs ?? WEB_PATH_GREETING_LIMIT_MS;
    this.#onAttachFailed = options.onAttachFailed ?? (() => {});
  }

  attach(pipe: WebPathPipe): void {
    if (this.failure) {
      pipe.close();
      return;
    }
    const previous = this.#takePending()?.pipe;
    if (previous && previous !== pipe) previous.close();
    if (this.keys && this.#linkId) {
      this.#waitForAnswer(pipe, null);
      pipe.send(this.resumeFrame(this.#linkId));
      return;
    }
    const linkId = this.options.randomBytes(WEB_PATH_LINK_ID_BYTES);
    const noise = startNoise({
      prologue: webPathPrologue({ hostId: this.options.hostId, sessionId: this.options.sessionId, linkId }),
      ephemeralSecretKey: this.options.randomBytes(EPHEMERAL_KEY_BYTES),
    });
    this.#linkId = linkId;
    this.#waitForAnswer(pipe, noise);
    pipe.send(encodeWebPathFrame({ type: "client-hello", linkId, noise: noise.message }));
  }

  override pipeClosed(pipe: WebPathPipe): void {
    if (this.#pending?.pipe === pipe) {
      this.#takePending();
      this.#onAttachFailed();
    }
    super.pipeClosed(pipe);
  }

  protected override expects(pipe: WebPathPipe): boolean {
    return this.#pending?.pipe === pipe || super.expects(pipe);
  }

  protected override receiveInvalid(pipe: WebPathPipe): void {
    if (this.#pending?.pipe === pipe) this.#dropPending();
    else super.receiveInvalid(pipe);
  }

  #waitForAnswer(pipe: WebPathPipe, noise: NoiseInitiator | null): void {
    const timer = setTimeout(() => {
      if (this.#pending?.timer === timer) this.#dropPending();
    }, this.#greetingLimitMs);
    this.#pending = { pipe, noise, timer };
  }

  #takePending(): PendingLine | null {
    const pending = this.#pending;
    if (pending) clearTimeout(pending.timer);
    this.#pending = null;
    return pending;
  }

  #dropPending(): void {
    this.#takePending()?.pipe.close();
    this.#onAttachFailed();
  }

  protected override receiveGreeting(pipe: WebPathPipe, frame: Exclude<WebPathFrame, { type: "record" }>): void {
    const pending = this.#pending;
    if (pending?.pipe !== pipe || !this.#linkId || !sameBytes(frame.linkId, this.#linkId)) {
      pipe.close();
      this.pipeClosed(pipe);
      return;
    }
    if (frame.type === "resume" && !pending.noise) {
      this.#takePending();
      this.moveTo(pipe, frame.receivedThrough);
      return;
    }
    if (frame.type === "unknown-link" && !pending.noise) {
      this.fail("unknown_link");
      return;
    }
    if (frame.type !== "host-hello" || !pending.noise) {
      this.fail("invalid_frame");
      return;
    }
    this.#takePending();
    let keys: WebPathKeys;
    try {
      ({ keys } = pending.noise.finish(frame.noise));
    } catch {
      pipe.close();
      this.fail("wrong_key");
      return;
    }
    this.opened(keys, pipe);
  }

  protected override onStopped(): void {
    this.#takePending()?.pipe.close();
  }
}

export type WebPathGreeting = Extract<WebPathFrame, { type: "client-hello" | "resume" }>;

export function readWebPathGreeting(message: Uint8Array): WebPathGreeting | null {
  try {
    const frame = decodeWebPathFrame(message);
    return frame.type === "client-hello" || frame.type === "resume" ? frame : null;
  } catch {
    return null;
  }
}

export function refuseWebPathGreeting(pipe: WebPathPipe, { linkId }: WebPathGreeting): void {
  pipe.send(encodeWebPathFrame({ type: "unknown-link", linkId }));
  pipe.close();
}

export class WebPathHostSession extends WebPathSession {
  readonly #linkId: Uint8Array;

  constructor(options: WebPathSessionOptions, linkId: Uint8Array) {
    super(options);
    this.#linkId = linkId;
  }

  attach(pipe: WebPathPipe, greeting: WebPathGreeting): void {
    const known = sameBytes(greeting.linkId, this.#linkId);
    if (this.failure || !known || (greeting.type === "client-hello") !== (this.keys === null)) {
      refuseWebPathGreeting(pipe, greeting);
      return;
    }
    if (greeting.type === "resume") {
      pipe.send(this.resumeFrame(this.#linkId));
      this.moveTo(pipe, greeting.receivedThrough);
      return;
    }
    let answer: ReturnType<typeof answerNoise>;
    try {
      answer = answerNoise(
        {
          prologue: webPathPrologue({
            hostId: this.options.hostId,
            sessionId: this.options.sessionId,
            linkId: this.#linkId,
          }),
          ephemeralSecretKey: this.options.randomBytes(EPHEMERAL_KEY_BYTES),
        },
        greeting.noise,
      );
    } catch {
      pipe.close();
      this.fail("wrong_key");
      return;
    }
    pipe.send(encodeWebPathFrame({ type: "host-hello", linkId: this.#linkId, noise: answer.message }));
    this.opened(answer.keys, pipe);
  }

  protected override receiveGreeting(): void {
    this.fail("invalid_frame");
  }
}

function newFinish(): Finish {
  let resolve = () => {};
  let reject: Finish["reject"] = () => {};
  const promise = new Promise<void>((done, failed) => {
    resolve = done;
    reject = failed;
  });
  return { promise, resolve, reject, sequence: null };
}

function windowCost(message: Uint8Array): number {
  return message.byteLength + WEB_PATH_MESSAGE_OVERHEAD_BYTES;
}

function joinParts(partial: PartialPayload): Uint8Array {
  const bytes = new Uint8Array(partial.bytes);
  let offset = 0;
  for (const part of partial.parts) {
    bytes.set(part, offset);
    offset += part.byteLength;
  }
  return bytes;
}

function sameBytes(left: Uint8Array, right: Uint8Array): boolean {
  return left.byteLength === right.byteLength && left.every((byte, index) => byte === right[index]);
}
