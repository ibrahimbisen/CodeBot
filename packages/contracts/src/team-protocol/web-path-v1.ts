import { WEB_PATH_VERSION } from "../signal-protocol/web-path";

export const WEB_PATH_NOISE_PROTOCOL = "Noise_NN_25519_ChaChaPoly_SHA256";

const WEB_PATH_LABEL = "codebot-web-path-v1";

export const WEB_PATH_LINK_ID_BYTES = 16;

export const WEB_PATH_FRAGMENT_BYTES = 16 * 1024;

export const WEB_PATH_PAYLOAD_BYTES_LIMIT = 4 * 1024 * 1024;

export const WEB_PATH_FILE_BYTES_LIMIT = 25 * 1024 * 1024;

export const WEB_PATH_CHANNELS = ["rpc", "events", "files"] as const;

export type WebPathChannel = (typeof WEB_PATH_CHANNELS)[number];

export type WebPathFrame =
  | { type: "client-hello"; linkId: Uint8Array; noise: Uint8Array }
  | { type: "host-hello"; linkId: Uint8Array; noise: Uint8Array }
  | { type: "resume"; linkId: Uint8Array; receivedThrough: number }
  | { type: "unknown-link"; linkId: Uint8Array }
  | { type: "record"; sequence: number; sealed: Uint8Array };

export interface WebPathFragment {
  channel: WebPathChannel;
  text: boolean;
  last: boolean;
  bytes: Uint8Array;
}

export interface WebPathRecord {
  receivedThrough: number;
  fragment: WebPathFragment | null;
  end: boolean;
}

const FRAME_TYPES = { "client-hello": 1, "host-hello": 2, resume: 3, record: 4, "unknown-link": 5 } as const;
const CHANNEL_NUMBERS = { rpc: 1, events: 2, files: 3 } as const;
const CLIENT_NOISE_BYTES = 32;
const HOST_NOISE_BYTES = 48;
const TAG_BYTES = 16;
const HEADER_BYTES = 2;
const NUMBER_BYTES = 8;
const RECORD_HEADER_BYTES = HEADER_BYTES + NUMBER_BYTES;
const RECORD_FIELDS_BYTES = NUMBER_BYTES + 2;
const LAST_FLAG = 1;
const TEXT_FLAG = 2;

export function encodeWebPathFrame(frame: WebPathFrame): Uint8Array {
  if (frame.type === "record") return joined(webPathRecordHeader(frame.sequence), frame.sealed);
  const header = Uint8Array.of(WEB_PATH_VERSION, FRAME_TYPES[frame.type]);
  if (frame.linkId.byteLength !== WEB_PATH_LINK_ID_BYTES) throw invalid();
  if (frame.type === "unknown-link") return joined(header, frame.linkId);
  return joined(header, frame.linkId, frame.type === "resume" ? numberBytes(frame.receivedThrough) : frame.noise);
}

export function decodeWebPathFrame(bytes: Uint8Array): WebPathFrame {
  if (bytes[0] !== WEB_PATH_VERSION) throw invalid();
  const type = bytes[1];
  if (type === FRAME_TYPES.record) {
    if (bytes.byteLength < RECORD_HEADER_BYTES + RECORD_FIELDS_BYTES + TAG_BYTES) throw invalid();
    const sequence = readNumber(bytes, HEADER_BYTES);
    if (sequence === 0) throw invalid();
    return { type: "record", sequence, sealed: bytes.subarray(RECORD_HEADER_BYTES) };
  }
  const body = HEADER_BYTES + WEB_PATH_LINK_ID_BYTES;
  const linkId = bytes.slice(HEADER_BYTES, body);
  const length = bytes.byteLength - body;
  if (type === FRAME_TYPES["client-hello"] && length === CLIENT_NOISE_BYTES)
    return { type: "client-hello", linkId, noise: bytes.slice(body) };
  if (type === FRAME_TYPES["host-hello"] && length === HOST_NOISE_BYTES)
    return { type: "host-hello", linkId, noise: bytes.slice(body) };
  if (type === FRAME_TYPES.resume && length === NUMBER_BYTES)
    return { type: "resume", linkId, receivedThrough: readNumber(bytes, body) };
  if (type === FRAME_TYPES["unknown-link"] && length === 0) return { type: "unknown-link", linkId };
  throw invalid();
}

export function webPathRecordHeader(sequence: number): Uint8Array {
  return joined(Uint8Array.of(WEB_PATH_VERSION, FRAME_TYPES.record), numberBytes(sequence));
}

export function encodeWebPathRecord(record: WebPathRecord): Uint8Array {
  const { fragment } = record;
  if (!fragment) return joined(numberBytes(record.receivedThrough), Uint8Array.of(0, record.end ? LAST_FLAG : 0));
  if (record.end || !fragmentFits(fragment.bytes.byteLength, fragment.last)) throw invalid();
  const flags = (fragment.last ? LAST_FLAG : 0) | (fragment.text ? TEXT_FLAG : 0);
  return joined(
    numberBytes(record.receivedThrough),
    Uint8Array.of(CHANNEL_NUMBERS[fragment.channel], flags),
    fragment.bytes,
  );
}

export function decodeWebPathRecord(bytes: Uint8Array): WebPathRecord {
  if (bytes.byteLength < RECORD_FIELDS_BYTES) throw invalid();
  const receivedThrough = readNumber(bytes, 0);
  const number = bytes[NUMBER_BYTES];
  const flags = bytes[NUMBER_BYTES + 1] ?? 0;
  const body = bytes.subarray(RECORD_FIELDS_BYTES);
  if (number === 0 && flags <= LAST_FLAG && body.byteLength === 0)
    return { receivedThrough, fragment: null, end: flags === LAST_FLAG };
  const channel = WEB_PATH_CHANNELS.find((name) => CHANNEL_NUMBERS[name] === number);
  const last = (flags & LAST_FLAG) !== 0;
  if (!channel || flags > (LAST_FLAG | TEXT_FLAG) || !fragmentFits(body.byteLength, last)) throw invalid();
  return {
    receivedThrough,
    fragment: { channel, last, text: (flags & TEXT_FLAG) !== 0, bytes: body },
    end: false,
  };
}

function fragmentFits(byteLength: number, last: boolean): boolean {
  return last ? byteLength <= WEB_PATH_FRAGMENT_BYTES : byteLength === WEB_PATH_FRAGMENT_BYTES;
}

export function webPathPrologue(input: { hostId: string; sessionId: string; linkId: Uint8Array }): Uint8Array {
  return new TextEncoder().encode(JSON.stringify([WEB_PATH_LABEL, input.hostId, input.sessionId, hex(input.linkId)]));
}

export function webPathBinding(handshakeHash: Uint8Array): string {
  return `${WEB_PATH_LABEL} ${hex(handshakeHash)}`;
}

function hex(bytes: Uint8Array): string {
  return [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}

function joined(...parts: Uint8Array[]): Uint8Array {
  const output = new Uint8Array(parts.reduce((total, part) => total + part.byteLength, 0));
  let offset = 0;
  for (const part of parts) {
    output.set(part, offset);
    offset += part.byteLength;
  }
  return output;
}

function numberBytes(value: number): Uint8Array {
  if (!Number.isSafeInteger(value) || value < 0) throw invalid();
  const bytes = new Uint8Array(NUMBER_BYTES);
  new DataView(bytes.buffer).setBigUint64(0, BigInt(value));
  return bytes;
}

function readNumber(bytes: Uint8Array, offset: number): number {
  const value = Number(new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getBigUint64(offset));
  if (!Number.isSafeInteger(value)) throw invalid();
  return value;
}

function invalid(): Error {
  return new Error("Invalid web path frame.");
}
