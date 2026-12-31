import { createHash, generateKeyPairSync, sign, verify } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { decodeSignalServerMessage } from "../packages/contracts/src/signal-protocol/decode";
import {
  WEB_PATH_CAPABILITY,
  WEB_PATH_GREETING_LIMIT_MS,
  WEB_PATH_MESSAGE_BYTES_LIMIT,
  WEB_PATH_MESSAGE_BYTES_MINIMUM,
  WEB_PATH_MESSAGE_OVERHEAD_BYTES,
  WEB_PATH_WINDOW_BYTES,
} from "../packages/contracts/src/signal-protocol/web-path";
import {
  decodeWebPathFrame,
  decodeWebPathRecord,
  encodeWebPathFrame,
  encodeWebPathRecord,
  WEB_PATH_FRAGMENT_BYTES,
  WEB_PATH_LINK_ID_BYTES,
  WEB_PATH_PAYLOAD_BYTES_LIMIT,
  type WebPathChannel,
  type WebPathRecord,
  webPathBinding,
  webPathPrologue,
  webPathRecordHeader,
} from "../packages/contracts/src/team-protocol/web-path-v1";
import { teamProtocolV2AuthenticationTranscript } from "../packages/contracts/src/team-protocol/webrtc-framing";
import { answerNoise, openNoise, sealNoise, startNoise } from "../packages/team-client/src/web-path-noise";
import {
  readWebPathGreeting,
  refuseWebPathGreeting,
  type WebPathClientOptions,
  WebPathClientSession,
  type WebPathData,
  WebPathHostSession,
  type WebPathPipe,
  type WebPathSessionOptions,
} from "../packages/team-client/src/web-path-session";

const ROOT = resolve(import.meta.dirname, "..");
const OUT = join(ROOT, ".codebot-build/web-path-protocol-e2e");
const VECTORS = join(ROOT, "packages/contracts/test-vectors/web-path-v1.json");
const WAIT_MS = 5_000;
const HOST_ID = "host-web-path";
const SESSION_ID = "session-web-path";

const NOISE_VECTOR = {
  prologue: "4a6f686e2047616c74",
  clientKey: "893e28b9dc6ca8d611ab664754b8ceb7bac5117349a4439a6b0569da977c464a",
  hostKey: "bbdb4cdbd309f1a1f2e1456967fe288cadd6f712d65dc7b7793d5e63da6b375b",
  handshakeHash: "9223fec1b892ec9d0dc2fb3bbeb261f170d1ea679f9c44ccf34aa131b4f5d97e",
  messages: [
    [
      "4c756477696720766f6e204d69736573",
      "ca35def5ae56cec33dc2036731ab14896bc4c75dbb07a61f879f8e3afa4c79444c756477696720766f6e204d69736573",
    ],
    [
      "4d757272617920526f746862617264",
      "95ebc60d2b1fa672c1f46a8aa265ef51bfe38e7ccb39ec5be34069f144808843a0ff96bdf86b579ef7dbf94e812a7470b903c20a85a87e3a1fe863264ae547",
    ],
    ["462e20412e20486179656b", "eb1a3e3d80c1792b1bb9cb0e1382f8d8322bfb1ca7c4c8517bb686"],
    ["4361726c204d656e676572", "c781b198d2a974eb1da2c7d518c000cf6396de87ca540963c03713"],
    ["4a65616e2d426170746973746520536179", "c77048eb6919fdfe8fe45842bfc5b8d1ff50d1e20c717453ccdfe6176d805b996d"],
    [
      "457567656e2042f6686d20766f6e2042617765726b",
      "61834d7069dcfb7a1adf8d5ac910f83fa04c73a67789895c6f5f995c5db2ce88e49b124178",
    ],
  ],
} as const;

interface Check {
  name: string;
  passed: boolean;
  evidence: string;
}

const checks: Check[] = [];

async function check(name: string, run: () => Promise<string> | string) {
  let result: Check;
  try {
    result = { name, passed: true, evidence: await run() };
  } catch (error) {
    result = { name, passed: false, evidence: error instanceof Error ? error.message : String(error) };
  }
  checks.push(result);
  process.stdout.write(`${result.passed ? "PASS" : "FAIL"} ${name}: ${result.evidence}\n`);
}

function expect(condition: boolean, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

async function until(done: () => boolean, message: string) {
  const deadline = Date.now() + WAIT_MS;
  while (!done()) {
    if (Date.now() > deadline) throw new Error(message);
    await new Promise((next) => setTimeout(next, 1));
  }
}

const near = (milliseconds: number): Delays => ({ toHost: milliseconds, toClient: milliseconds });
const settle = (milliseconds = 30) => new Promise((next) => setTimeout(next, milliseconds));
const hex = (bytes: Uint8Array) => Buffer.from(bytes).toString("hex");
const fromHex = (text: string) => new Uint8Array(Buffer.from(text, "hex"));
const randomBytes = (size: number) => crypto.getRandomValues(new Uint8Array(size));

type Direction = "to-host" | "to-client";
type Change = (direction: Direction, message: Uint8Array, count: number) => Uint8Array[];

interface Delays {
  toHost: number;
  toClient: number;
}

const NO_DELAY: Delays = { toHost: 0, toClient: 0 };

class Line {
  readonly seen: { direction: Direction; message: Uint8Array }[] = [];
  readonly client: WebPathPipe;
  readonly host: WebPathPipe;
  open = true;
  #cut = false;
  readonly #delays: Record<Direction, number>;
  readonly #receivers: Record<Direction, (message: Uint8Array) => void> = {
    "to-host": () => {},
    "to-client": () => {},
  };
  readonly #closed: Record<Direction, () => void> = { "to-host": () => {}, "to-client": () => {} };
  readonly #counts: Record<Direction, number> = { "to-host": 0, "to-client": 0 };

  constructor(change: Change = (_direction, message) => [message], delays = NO_DELAY) {
    this.#delays = { "to-host": delays.toHost, "to-client": delays.toClient };
    const pipe = (direction: Direction): WebPathPipe => ({
      send: (message) => {
        if (!this.open) return;
        this.seen.push({ direction, message });
        this.#counts[direction] += 1;
        for (const part of change(direction, message, this.#counts[direction]))
          setTimeout(() => {
            if (!this.#cut) this.#receivers[direction](part);
          }, this.#delays[direction]);
      },
      close: () => this.#close(),
    });
    this.client = pipe("to-host");
    this.host = pipe("to-client");
  }

  listen(direction: Direction, receive: (message: Uint8Array) => void, closed: () => void) {
    this.#receivers[direction] = receive;
    this.#closed[direction] = closed;
  }

  cut() {
    this.#cut = true;
    this.#close();
  }

  #close() {
    if (!this.open) return;
    this.open = false;
    for (const direction of ["to-host", "to-client"] as const)
      setTimeout(() => this.#closed[direction](), this.#cut ? 0 : this.#delays[direction]);
  }

  cost(direction: Direction): number {
    return this.seen
      .filter((entry) => entry.direction === direction)
      .reduce((total, entry) => total + entry.message.byteLength + WEB_PATH_MESSAGE_OVERHEAD_BYTES, 0);
  }
}

interface Received {
  channel: WebPathChannel;
  data: WebPathData;
}

interface Side {
  received: Received[];
  bindings: string[];
  failures: string[];
  attachFailures: number;
  ended: number;
}

const newSide = (): Side => ({ received: [], bindings: [], failures: [], attachFailures: 0, ended: 0 });

class World {
  readonly clientSide = newSide();
  readonly hostSide = newSide();
  readonly client: WebPathClientSession;
  readonly hosts = new Map<string, WebPathHostSession>();
  readonly #hostOptions: WebPathSessionOptions;

  constructor(input: { client?: Partial<WebPathClientOptions>; host?: Partial<WebPathSessionOptions> } = {}) {
    this.client = new WebPathClientSession({ ...options(this.clientSide), ...input.client });
    this.#hostOptions = { ...options(this.hostSide), ...input.host };
  }

  get host(): WebPathHostSession {
    const session = [...this.hosts.values()].at(-1);
    expect(session !== undefined, "The host has no session.");
    return session;
  }

  connect(change?: Change, delays?: Delays): Line {
    const line = new Line(change, delays);
    let session: WebPathHostSession | null = null;
    line.listen(
      "to-host",
      (message) => {
        if (session) {
          session.receive(line.host, message);
          return;
        }
        const greeting = readWebPathGreeting(message);
        if (!greeting) {
          line.cut();
          return;
        }
        const linkId = hex(greeting.linkId);
        session = this.hosts.get(linkId) ?? null;
        if (!session && greeting.type === "resume") {
          refuseLater(line, greeting);
          return;
        }
        session ??= new WebPathHostSession(this.#hostOptions, greeting.linkId);
        this.hosts.set(linkId, session);
        session.attach(line.host, greeting);
      },
      () => session?.pipeClosed(line.host),
    );
    line.listen(
      "to-client",
      (message) => this.client.receive(line.client, message),
      () => this.client.pipeClosed(line.client),
    );
    this.client.attach(line.client);
    return line;
  }

  async opened(change?: Change, delays?: Delays): Promise<Line> {
    const line = this.connect(change, delays);
    await until(() => this.clientSide.bindings.length > 0, "The link did not open.");
    return line;
  }

  close() {
    this.client.close();
    for (const host of this.hosts.values()) host.close();
  }
}

function refuseLater(line: Line, greeting: Parameters<typeof refuseWebPathGreeting>[1]) {
  refuseWebPathGreeting(
    { send: (message) => line.host.send(message), close: () => setTimeout(() => line.cut(), 5) },
    greeting,
  );
}

function options(side: Side): WebPathClientOptions {
  return {
    hostId: HOST_ID,
    sessionId: SESSION_ID,
    randomBytes,
    onOpen: (binding) => side.bindings.push(binding),
    onData: (channel, data) => side.received.push({ channel, data }),
    onFailed: (reason) => side.failures.push(reason),
    onEnded: () => {
      side.ended += 1;
    },
    onAttachFailed: () => {
      side.attachFailures += 1;
    },
  };
}

function flipped(message: Uint8Array, index = message.byteLength - 1): Uint8Array {
  const changed = message.slice();
  changed[index] = (changed[index] ?? 0) ^ 1;
  return changed;
}

const isRecord = (message: Uint8Array) => decodeWebPathFrame(message).type === "record";
const texts = (side: Side, channel?: WebPathChannel) =>
  side.received.filter((entry) => !channel || entry.channel === channel).map((entry) => entry.data);

const sha256 = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");
const text = (value: string) => new TextEncoder().encode(value);
const VECTOR_LINK = {
  hostId: "host-1",
  sessionId: "session-1",
  linkId: Uint8Array.from({ length: WEB_PATH_LINK_ID_BYTES }, (_, index) => index),
};

function vectorHandshake() {
  const prologue = webPathPrologue(VECTOR_LINK);
  const start = startNoise({ prologue, ephemeralSecretKey: fromHex(NOISE_VECTOR.clientKey) });
  const answer = answerNoise({ prologue, ephemeralSecretKey: fromHex(NOISE_VECTOR.hostKey) }, start.message);
  return { prologue, start, answer, keys: start.finish(answer.message).keys };
}

type VectorKind = "frame" | "record-content" | "client-to-host-record" | "client-hello" | "host-hello";

interface RefusedVector {
  name: string;
  kind: VectorKind;
  bytes: string;
}

function refusedVectors(): RefusedVector[] {
  const { start, answer, keys } = vectorHandshake();
  const { linkId } = VECTOR_LINK;
  const clientHello = encodeWebPathFrame({ type: "client-hello", linkId, noise: start.message });
  const hostHello = encodeWebPathFrame({ type: "host-hello", linkId, noise: answer.message });
  const zeroKey = new Uint8Array(32);
  const content = (channel: number, flags: number, body: Uint8Array, through = "0000000000000000") =>
    Buffer.concat([fromHex(through), Uint8Array.of(channel, flags), body]);
  const sealed = (sequence: number, header: Uint8Array, nonce: number) =>
    Buffer.concat([webPathRecordHeader(sequence), sealNoise(keys.send, nonce, header, content(1, 3, text("{}")))]);
  const good = sealed(1, webPathRecordHeader(1), 1);
  const link = hex(linkId);
  const entry = (kind: VectorKind, name: string, bytes: Uint8Array | string): RefusedVector => ({
    name,
    kind,
    bytes: bytes instanceof Uint8Array ? hex(bytes) : bytes,
  });
  return [
    entry("frame", "no bytes", ""),
    entry("frame", "another version", `02${hex(clientHello).slice(2)}`),
    entry("frame", "frame type 0", `0100${link}`),
    entry("frame", "frame type 6", `0106${link}`),
    entry("frame", "client-hello, one byte short", clientHello.subarray(0, -1)),
    entry("frame", "client-hello, one byte long", `${hex(clientHello)}00`),
    entry("frame", "host-hello, one byte short", hostHello.subarray(0, -1)),
    entry("frame", "resume, one byte short", `0103${link}00000000000001`),
    entry("frame", "resume with the number 2^53", `0103${link}0020000000000000`),
    entry("frame", "unknown-link, one byte long", `0105${link}00`),
    entry("frame", "record with the sequence 0", `01040000000000000000${"00".repeat(26)}`),
    entry("frame", "record with the sequence 2^53", `01040020000000000000${"00".repeat(26)}`),
    entry("frame", "record below 36 bytes", `01040000000000000001${"00".repeat(25)}`),
    entry("record-content", "content below 10 bytes", content(1, 1, new Uint8Array(0)).subarray(0, -1)),
    entry("record-content", "received through 2^53", content(0, 0, new Uint8Array(0), "0020000000000000")),
    entry("record-content", "channel 4", content(4, 1, text("a"))),
    entry("record-content", "flag 4", content(1, 5, text("a"))),
    entry("record-content", "confirmation with data", content(0, 0, text("a"))),
    entry("record-content", "end with data", content(0, 1, text("a"))),
    entry("record-content", "confirmation with the text flag", content(0, 2, new Uint8Array(0))),
    entry("record-content", "empty part that is not the last", content(1, 2, new Uint8Array(0))),
    entry("record-content", "short part that is not the last", content(1, 2, text("a"))),
    entry("client-to-host-record", "changed tag", flipped(good)),
    entry("client-to-host-record", "changed content", flipped(good, 12)),
    entry("client-to-host-record", "no associated data", sealed(1, new Uint8Array(0), 1)),
    entry("client-to-host-record", "nonce 0 for the sequence 1", sealed(1, webPathRecordHeader(1), 0)),
    entry("client-to-host-record", "header of another sequence", sealed(1, webPathRecordHeader(2), 1)),
    entry("client-hello", "public key 0", encodeWebPathFrame({ type: "client-hello", linkId, noise: zeroKey })),
    entry(
      "host-hello",
      "public key 0",
      encodeWebPathFrame({ type: "host-hello", linkId, noise: Buffer.concat([zeroKey, answer.message.subarray(32)]) }),
    ),
    entry("host-hello", "changed tag", flipped(hostHello)),
  ];
}

function acceptsVector({ kind, bytes }: RefusedVector): boolean {
  const { prologue, start, keys } = vectorHandshake();
  const input = fromHex(bytes);
  try {
    if (kind === "record-content") {
      decodeWebPathRecord(input);
      return true;
    }
    const frame = decodeWebPathFrame(input);
    if (kind === "client-to-host-record" && frame.type === "record")
      openNoise(keys.send, frame.sequence, webPathRecordHeader(frame.sequence), frame.sealed);
    if (kind === "client-hello" && frame.type === "client-hello")
      answerNoise({ prologue, ephemeralSecretKey: fromHex(NOISE_VECTOR.hostKey) }, frame.noise);
    if (kind === "host-hello" && frame.type === "host-hello") start.finish(frame.noise);
    return true;
  } catch {
    return false;
  }
}

function vectors() {
  const { prologue, start, answer, keys } = vectorHandshake();
  const record = (from: "client" | "host", sequence: number, content: WebPathRecord) => {
    const plain = encodeWebPathRecord(content);
    const key = from === "client" ? keys.send : keys.receive;
    const message = encodeWebPathFrame({
      type: "record",
      sequence,
      sealed: sealNoise(key, sequence, webPathRecordHeader(sequence), plain),
    });
    return { plain, message };
  };
  const small = (
    from: "client" | "host",
    sequence: number,
    receivedThrough: number,
    fragment: WebPathRecord["fragment"],
    end = false,
  ) => {
    const { plain, message } = record(from, sequence, { receivedThrough, fragment, end });
    return {
      from,
      sequence,
      receivedThrough,
      channel: fragment?.channel ?? null,
      text: fragment?.text ?? false,
      last: fragment?.last ?? false,
      end,
      bytes: fragment ? hex(fragment.bytes) : "",
      plain: hex(plain),
      message: hex(message),
    };
  };
  const { linkId } = VECTOR_LINK;
  const splitText = `${"a".repeat(WEB_PATH_FRAGMENT_BYTES - 1)}é`;
  const splitBytes = text(splitText);
  const parts = [splitBytes.subarray(0, WEB_PATH_FRAGMENT_BYTES), splitBytes.subarray(WEB_PATH_FRAGMENT_BYTES)];
  return {
    hostId: VECTOR_LINK.hostId,
    sessionId: VECTOR_LINK.sessionId,
    linkId: hex(linkId),
    clientEphemeralSecretKey: NOISE_VECTOR.clientKey,
    hostEphemeralSecretKey: NOISE_VECTOR.hostKey,
    prologueText: new TextDecoder().decode(prologue),
    prologue: hex(prologue),
    clientHello: hex(encodeWebPathFrame({ type: "client-hello", linkId, noise: start.message })),
    hostHello: hex(encodeWebPathFrame({ type: "host-hello", linkId, noise: answer.message })),
    resume: {
      receivedThrough: 258,
      message: hex(encodeWebPathFrame({ type: "resume", linkId, receivedThrough: 258 })),
    },
    unknownLink: hex(encodeWebPathFrame({ type: "unknown-link", linkId })),
    clientToHostKey: hex(keys.send),
    hostToClientKey: hex(keys.receive),
    binding: webPathBinding(keys.handshakeHash),
    records: [
      small("client", 1, 0, { channel: "rpc", text: true, last: true, bytes: text("{}") }),
      small("host", 1, 1, null),
      small("client", 2, 3, { channel: "files", text: false, last: true, bytes: Uint8Array.of(0, 255) }),
      small("client", 258, 3, null, true),
    ],
    splitMessage: {
      from: "host",
      channel: "events",
      text: `the letter a ${WEB_PATH_FRAGMENT_BYTES - 1} times, then é`,
      parts: parts.map((bytes, index) => {
        const last = index === parts.length - 1;
        const fragment = { channel: "events", text: true, last, bytes } as const;
        const { plain, message } = record("host", index + 2, { receivedThrough: 1, fragment, end: false });
        return {
          sequence: index + 2,
          receivedThrough: 1,
          last,
          byteLength: bytes.byteLength,
          plainSha256: sha256(plain),
          messageSha256: sha256(message),
        };
      }),
    },
    refused: refusedVectors(),
  };
}

await check("the handshake gives the bytes of the public Noise test vector", () => {
  const prologue = fromHex(NOISE_VECTOR.prologue);
  const [first, second, ...transport] = NOISE_VECTOR.messages;
  const start = startNoise({
    prologue,
    ephemeralSecretKey: fromHex(NOISE_VECTOR.clientKey),
    payload: fromHex(first[0]),
  });
  expect(hex(start.message) === first[1], "The first message is different.");
  const answer = answerNoise(
    { prologue, ephemeralSecretKey: fromHex(NOISE_VECTOR.hostKey), payload: fromHex(second[0]) },
    start.message,
  );
  expect(hex(answer.payload) === first[0], "The host read a different payload.");
  expect(hex(answer.message) === second[1], "The second message is different.");
  const finished = start.finish(answer.message);
  expect(hex(finished.payload) === second[0], "The client read a different payload.");
  for (const keys of [finished.keys, answer.keys])
    expect(hex(keys.handshakeHash) === NOISE_VECTOR.handshakeHash, "The handshake hash is different.");
  const empty = new Uint8Array(0);
  for (const [index, [plain, sealed]] of transport.entries()) {
    const [from, to] = index % 2 === 0 ? [finished.keys, answer.keys] : [answer.keys, finished.keys];
    const counter = Math.floor(index / 2);
    expect(hex(sealNoise(from.send, counter, empty, fromHex(plain))) === sealed, `Message ${index + 3} is different.`);
    expect(hex(openNoise(to.receive, counter, empty, fromHex(sealed))) === plain, `Message ${index + 3} did not open.`);
  }
  return `${NOISE_VECTOR.messages.length} messages and the handshake hash match`;
});

await check("the test vectors for the Rust part match this code", () => {
  const current = `${JSON.stringify(vectors(), null, 2)}\n`;
  if (process.argv.includes("--write-vectors")) writeFileSync(VECTORS, current);
  expect(existsSync(VECTORS), "The vector file is missing. Run with --write-vectors.");
  expect(
    JSON.stringify(JSON.parse(readFileSync(VECTORS, "utf8"))) === JSON.stringify(JSON.parse(current)),
    "The protocol bytes changed. A change needs a new protocol version.",
  );
  return "packages/contracts/test-vectors/web-path-v1.json is current";
});

await check("input that must be refused is refused", () => {
  const accepted = refusedVectors().filter(acceptsVector);
  expect(accepted.length === 0, `Accepted: ${accepted.map(({ name }) => name).join(", ")}.`);
  const shortest = encodeWebPathFrame({ type: "unknown-link", linkId: VECTOR_LINK.linkId }).byteLength;
  expect(shortest === WEB_PATH_MESSAGE_BYTES_MINIMUM, `The shortest frame has ${shortest} bytes.`);
  return `${refusedVectors().length} inputs, the same list as in the vector file`;
});

await check("text and bytes arrive in order on each channel, large messages included", async () => {
  const world = new World();
  const line = await world.opened();
  const large = randomBytes(1_500_000);
  const sends = [
    world.client.send("rpc", "first"),
    world.client.send("files", large),
    world.client.send("events", "é ✓"),
    world.client.send("rpc", ""),
    world.client.send("rpc", "last"),
    world.host?.send("events", "from the host"),
  ];
  await Promise.all(sends);
  await until(() => world.hostSide.received.length === 5 && world.clientSide.received.length === 1, "Data is missing.");
  expect(JSON.stringify(texts(world.hostSide, "rpc")) === JSON.stringify(["first", "", "last"]), "Wrong rpc order.");
  expect(texts(world.hostSide, "events")[0] === "é ✓", "The text changed.");
  const file = texts(world.hostSide, "files")[0];
  expect(file instanceof Uint8Array && Buffer.compare(file, large) === 0, "The file changed.");
  expect(
    line.seen.every(({ message }) => message.byteLength <= WEB_PATH_MESSAGE_BYTES_LIMIT),
    "A message is larger than the server limit.",
  );
  world.close();
  return `1.5 MB file with chat, ${line.seen.length} messages, each at most ${WEB_PATH_MESSAGE_BYTES_LIMIT} bytes`;
});

await check("a chat message passes a file that is being sent", async () => {
  const world = new World();
  await world.opened();
  const file = world.client.send("files", new Uint8Array(3_000_000));
  await until(() => world.hostSide.received.length === 0 && world.client.connected, "Not connected.");
  await world.client.send("rpc", "quick");
  await file;
  await until(() => world.hostSide.received.length === 2, "Data is missing.");
  expect(world.hostSide.received[0]?.data === "quick", "The chat message waited for the file.");
  world.close();
  return "the chat message arrived first";
});

await check("a cut line continues on a new line without loss or repeats", async () => {
  const world = new World();
  let line = await world.opened();
  const sent: string[] = [];
  const answers: string[] = [];
  let cuts = 0;
  for (let index = 0; index < 300; index += 1) {
    sent.push(`message ${index} ${"x".repeat(index * 20)}`);
    answers.push(`answer ${index}`);
    void world.client.send(index % 3 === 0 ? "rpc" : "events", sent[index] ?? "");
    void world.host.send("events", answers[index] ?? "");
    if (index % 40 === 39) {
      await settle(2);
      line.cut();
      await settle(3);
      line = world.connect();
      cuts += 1;
    }
  }
  await until(
    () => world.hostSide.received.length >= sent.length && world.clientSide.received.length >= answers.length,
    "Messages are missing after the cuts.",
  );
  await settle();
  expect(world.hostSide.received.length === sent.length, "A message arrived twice.");
  for (const channel of ["rpc", "events"] as const) {
    const expected = sent.filter((_, index) => (index % 3 === 0) === (channel === "rpc"));
    expect(
      JSON.stringify(texts(world.hostSide, channel)) === JSON.stringify(expected),
      `The ${channel} order changed.`,
    );
  }
  expect(JSON.stringify(texts(world.clientSide)) === JSON.stringify(answers), "The answers changed.");
  expect(world.clientSide.bindings.length === 1 && world.hosts.size === 1, "The session started again.");
  world.close();
  return `${sent.length + answers.length} messages, ${cuts} cuts, one sign-in binding`;
});

await check("the session moves to a second line while the first one works", async () => {
  const world = new World();
  const first = await world.opened();
  for (let index = 0; index < 50; index += 1) void world.client.send("rpc", `before ${index}`);
  const file = world.host.send("files", new Uint8Array(1_000_000));
  const second = world.connect();
  for (let index = 0; index < 50; index += 1) void world.client.send("rpc", `after ${index}`);
  await file;
  await until(
    () => texts(world.hostSide, "rpc").length === 100 && texts(world.clientSide, "files").length === 1,
    "Data is missing after the move.",
  );
  expect(!first.open && second.open, "The first line stayed open.");
  expect(texts(world.hostSide, "rpc")[99] === "after 49", "The order changed.");
  world.close();
  return "100 chat messages and a 1 MB file arrived over the move";
});

const MOVES: { name: string; first: Delays; second: Delays }[] = [
  ...[0, 20, 80, 200, 250].map((delay) => ({ name: `1 to ${delay} ms`, first: near(1), second: near(delay) })),
  { name: "100 to 1 ms", first: near(100), second: near(1) },
  { name: "slow to the host", first: near(1), second: { toHost: 200, toClient: 5 } },
  { name: "slow to the device", first: near(1), second: { toHost: 5, toClient: 200 } },
  { name: "slow old line to the host", first: { toHost: 150, toClient: 1 }, second: near(10) },
];

async function moveBetween({ name, first, second }: (typeof MOVES)[number]): Promise<string> {
  const world = new World();
  await world.opened(undefined, first);
  const sent: Record<"client" | "host", Received[]> = { client: [], host: [] };
  const file = randomBytes(400_000);
  const send = (side: "client" | "host", channel: WebPathChannel, data: WebPathData) => {
    sent[side].push({ channel, data });
    void world[side].send(channel, data).catch(() => undefined);
  };
  let index = 0;
  const stream = setInterval(() => {
    index += 1;
    send("client", index % 3 === 0 ? "rpc" : "events", `request ${index} ${"x".repeat((index % 50) * 100)}`);
    send("host", index % 3 === 0 ? "rpc" : "events", `event ${index} ${"y".repeat((index % 50) * 400)}`);
    if (index % 100 === 50) for (const side of ["client", "host"] as const) send(side, "files", file);
  }, 2);
  await settle(120);
  const line = world.connect(undefined, second);
  await settle(700);
  clearInterval(stream);
  const failures = () => [...world.clientSide.failures, ...world.hostSide.failures].join(", ");
  const arrived = () =>
    world.hostSide.received.length >= sent.client.length && world.clientSide.received.length >= sent.host.length;
  await until(() => arrived() || failures() !== "", `${name}: messages are missing.`);
  await settle(300);
  expect(failures() === "", `${name}: ${failures()}`);
  for (const [side, received] of [
    ["client", world.hostSide],
    ["host", world.clientSide],
  ] as const) {
    expect(received.received.length === sent[side].length, `${name}: wrong count from the ${side}.`);
    for (const channel of ["rpc", "events", "files"] as const) {
      const expected = sent[side].filter((entry) => entry.channel === channel).map(({ data }) => data);
      const same = texts(received, channel).every((data, at) =>
        data instanceof Uint8Array ? Buffer.compare(data, file) === 0 : data === expected[at],
      );
      expect(same, `${name}: the ${channel} content from the ${side} changed.`);
    }
  }
  expect(line.open && world.clientSide.bindings.length === 1, `${name}: the new line is not in use.`);
  world.close();
  return name;
}

await check("a move between lines of different speed loses, doubles and reorders nothing", async () => {
  const names = await Promise.all(MOVES.map(moveBetween));
  return `${names.length} moves with traffic both ways: ${names.join("; ")}`;
});

for (const lost of ["resume", "host-hello"] as const)
  await check(`a lost ${lost} answer ends the waiting line, and the next line works`, async () => {
    const world = new World({ client: { greetingLimitMs: 50 } });
    if (lost === "resume") (await world.opened()).cut();
    await settle(5);
    const line = world.connect((_direction, message) => (decodeWebPathFrame(message).type === lost ? [] : [message]));
    void world.client.send("rpc", "waits");
    await until(() => world.clientSide.attachFailures === 1, "The device waits for ever.");
    expect(!line.open, "The waiting line stayed open.");
    expect(world.clientSide.failures.length === 0, "The link ended.");
    world.connect();
    await until(() => texts(world.hostSide).includes("waits"), "The message did not arrive on the next line.");
    await settle(80);
    expect(world.clientSide.attachFailures === 1 && world.client.connected, "The good line was closed too.");
    world.close();
    return `closed after the limit (${WEB_PATH_GREETING_LIMIT_MS} ms in the apps), the message arrived on the next line`;
  });

await check("bytes from an old line do not end the link", async () => {
  const world = new World();
  const first = await world.opened();
  await world.client.send("rpc", "one");
  const old = first.seen.find(({ message }) => isRecord(message))?.message ?? new Uint8Array(0);
  world.connect();
  await until(() => !first.open, "The move did not occur.");
  await settle();
  const resume = encodeWebPathFrame({ type: "resume", linkId: VECTOR_LINK.linkId, receivedThrough: 0 });
  for (const bytes of [Uint8Array.of(9), new Uint8Array(0), new Uint8Array(30_000), old, flipped(old), resume]) {
    world.host.receive(first.host, bytes);
    world.client.receive(first.client, bytes);
  }
  void world.client.send("rpc", "two");
  void world.host.send("events", "three");
  await until(
    () => world.hostSide.received.length === 2 && world.clientSide.received.length === 1,
    `The link ended: ${[...world.hostSide.failures, ...world.clientSide.failures].join(", ")}.`,
  );
  world.close();
  return "6 kinds of bytes on both sides, the link continues";
});

await check("a resume number that is too high but valid ends the link and hides no loss", async () => {
  const world = new World();
  const line = await world.opened((direction, message) =>
    direction === "to-client" && isRecord(message) ? [] : [message],
  );
  for (let index = 0; index < 5; index += 1) await world.host.send("events", `lost ${index}`);
  line.cut();
  await settle(5);
  world.connect((direction, message) => {
    const frame = decodeWebPathFrame(message);
    return [
      direction === "to-host" && frame.type === "resume"
        ? encodeWebPathFrame({ ...frame, receivedThrough: 5 })
        : message,
    ];
  });
  await settle(5);
  void world.host.send("events", "after").catch(() => undefined);
  await until(() => world.clientSide.failures.length > 0, "The device did not see the gap.");
  expect(world.clientSide.failures[0] === "missing_record", `The reason is ${world.clientSide.failures[0]}.`);
  expect(world.clientSide.received.length === 0, "A later message arrived without the earlier ones.");
  world.close();
  return "the device stopped with missing_record before it used a later message";
});

await check("a resume from somebody without the keys gives no access", async () => {
  const world = new World();
  const line = await world.opened();
  await world.client.send("rpc", "one");
  await until(() => world.hostSide.received.length === 1, "The message is missing.");
  const hello = decodeWebPathFrame(line.seen[0]?.message ?? new Uint8Array(0));
  expect(hello.type === "client-hello", "The first frame is not client-hello.");
  const answers: Uint8Array[] = [];
  const attacker: WebPathPipe = { send: (message) => answers.push(message), close: () => {} };
  world.host.attach(attacker, { type: "resume", linkId: hello.linkId, receivedThrough: 0 });
  void world.host.send("events", "a secret").catch(() => undefined);
  const plain = encodeWebPathRecord({
    receivedThrough: 0,
    fragment: { channel: "rpc", text: true, last: true, bytes: text("attack") },
    end: false,
  });
  world.host.receive(
    attacker,
    encodeWebPathFrame({ type: "record", sequence: 2, sealed: Buffer.concat([plain, new Uint8Array(16)]) }),
  );
  await settle();
  expect(world.hostSide.received.length === 1, "The host used data of the attacker.");
  expect(world.hostSide.bindings.length === 1, "The resume looked like a new sign-in.");
  expect(!Buffer.concat(answers).includes("a secret"), "The attacker read content.");
  world.close();
  return `${answers.length} encrypted answers, no data used, stopped with ${world.hostSide.failures[0]}`;
});

await check("both sides finish the link with nothing lost before the normal channels start", async () => {
  const world = new World();
  let line = await world.opened(undefined, near(5));
  const order: string[] = [];
  for (let index = 0; index < 200; index += 1) {
    void world.client.send("rpc", `request ${index}`);
    void world.host.send("events", `event ${index}`);
  }
  void world.host.send("files", new Uint8Array(500_000));
  const finished = [
    world.client.finish().then(() => order.push(`device ${world.hostSide.received.length}`)),
    world.host.finish().then(() => order.push(`host ${world.clientSide.received.length}`)),
  ];
  const late = await world.client.send("rpc", "late").then(
    () => "sent",
    (error: Error) => error.message,
  );
  await settle(8);
  line.cut();
  await settle(5);
  line = world.connect(undefined, near(5));
  await Promise.all(finished);
  expect(late.includes("ended"), `A message after the end: ${late}.`);
  expect(order.includes("device 200") && order.includes("host 201"), `Too early: ${order.join(", ")}.`);
  expect(world.clientSide.ended === 1 && world.hostSide.ended === 1, "A side did not hear the end.");
  world.close();
  return "401 messages arrived before both ends were confirmed, with a cut line between";
});

await check("a link that is closed or refused at the start leaves no open line", async () => {
  const results: string[] = [];
  for (const side of ["client", "host"] as const) {
    const world: World = new World({ [side]: { onOpen: () => world[side].close() } });
    const line = world.connect();
    await until(() => !line.open, `The line stayed open after close() in onOpen of the ${side}.`);
    results.push(`${side} closed`);
    world.close();
  }
  for (const [direction, type, bytes] of [
    ["to-host", "client-hello", 32],
    ["to-client", "host-hello", 48],
  ] as const) {
    const world = new World();
    const line = world.connect((to, message) => {
      const frame = decodeWebPathFrame(message);
      return [
        to === direction && frame.type === type
          ? encodeWebPathFrame({ ...frame, noise: new Uint8Array(bytes) })
          : message,
      ];
    });
    await until(() => !line.open, `The line stayed open after a bad ${type}.`);
    results.push(`bad ${type} refused`);
    world.close();
  }
  return results.join(", ");
});

await check("many tiny messages use the window by their real cost", async () => {
  const world = new World();
  const line = await world.opened((direction, message) =>
    direction === "to-client" && isRecord(message) ? [] : [message],
  );
  for (let index = 0; index < 5_000; index += 1) void world.client.send("rpc", "").catch(() => undefined);
  await settle(100);
  const cost = line.cost("to-host");
  expect(cost <= WEB_PATH_WINDOW_BYTES + 2 * WEB_PATH_MESSAGE_BYTES_LIMIT, `${cost} counted bytes were sent.`);
  world.close();
  return `${line.seen.length} messages of 36 bytes before the window was full`;
});

await check("a host that lost the session tells the client to start again", async () => {
  const world = new World();
  const line = await world.opened();
  line.cut();
  await settle(5);
  world.hosts.clear();
  world.connect();
  await until(() => world.clientSide.failures.length > 0, "The client waits for ever.");
  expect(world.clientSide.failures[0] === "unknown_link", `The reason is ${world.clientSide.failures[0]}.`);
  return "the client stopped with unknown_link";
});

await check("an unconfirmed sender stops at the window limit", async () => {
  const world = new World();
  const line = await world.opened((direction, message) =>
    direction === "to-client" && isRecord(message) ? [] : [message],
  );
  void world.client.send("files", new Uint8Array(3_000_000)).catch(() => undefined);
  await settle(300);
  const bytes = line.cost("to-host");
  expect(bytes >= WEB_PATH_WINDOW_BYTES, "The sender stopped too early.");
  expect(bytes <= WEB_PATH_WINDOW_BYTES + 2 * WEB_PATH_MESSAGE_BYTES_LIMIT, `The sender sent ${bytes} bytes.`);
  world.close();
  return `${bytes} counted bytes sent for a window of ${WEB_PATH_WINDOW_BYTES}`;
});

await check("too much waiting data and a too large message are refused", async () => {
  const world = new World();
  const tooLarge = await world.client.send("rpc", new Uint8Array(WEB_PATH_PAYLOAD_BYTES_LIMIT + 1)).then(
    () => "sent",
    (error: Error) => error.message,
  );
  void world.client.send("files", new Uint8Array(WEB_PATH_PAYLOAD_BYTES_LIMIT)).catch(() => undefined);
  void world.client.send("files", new Uint8Array(WEB_PATH_PAYLOAD_BYTES_LIMIT)).catch(() => undefined);
  const full = await world.client.send("rpc", "x").then(
    () => "sent",
    (error: Error) => error.message,
  );
  expect(tooLarge.includes("payload_too_large") && full.includes("queue_full"), `${tooLarge} ${full}`);
  world.close();
  return "payload_too_large and queue_full";
});

const attacks: { name: string; change: Change; reason: string }[] = [
  {
    name: "changed content",
    change: (direction, message, count) => [direction === "to-host" && count === 3 ? flipped(message) : message],
    reason: "wrong_key",
  },
  {
    name: "a changed sequence number",
    change: (direction, message, count) => [direction === "to-host" && count === 3 ? flipped(message, 9) : message],
    reason: "missing_record",
  },
  {
    name: "a removed message",
    change: (direction, message, count) => (direction === "to-host" && count === 3 ? [] : [message]),
    reason: "missing_record",
  },
];
for (const { name, change, reason } of attacks)
  await check(`the host stops on ${name}`, async () => {
    const world = new World();
    await world.opened(change);
    for (let index = 0; index < 5; index += 1) void world.client.send("rpc", `m${index}`).catch(() => undefined);
    await until(() => world.hostSide.failures.length > 0, "The host accepted it.");
    expect(world.hostSide.failures[0] === reason, `The reason is ${world.hostSide.failures[0]}.`);
    expect(world.hostSide.received.length < 5, "All messages arrived.");
    world.close();
    return `${reason}, ${world.hostSide.received.length} good messages arrived before it`;
  });

await check("a repeated message is used one time", async () => {
  const world = new World();
  await world.opened((direction, message) =>
    direction === "to-host" && isRecord(message) ? [message, message, message] : [message],
  );
  for (let index = 0; index < 20; index += 1) void world.client.send("rpc", `m${index}`);
  await until(() => world.hostSide.received.length >= 20, "Messages are missing.");
  await settle();
  expect(world.hostSide.received.length === 20, `${world.hostSide.received.length} messages arrived.`);
  world.close();
  return "20 messages sent three times each, 20 arrived";
});

await check("messages of one session do not open in another session", async () => {
  const first = new World();
  const firstLine = await first.opened();
  await first.client.send("rpc", "secret");
  const recorded = firstLine.seen.find(({ direction, message }) => direction === "to-host" && isRecord(message));
  expect(recorded !== undefined, "Nothing was recorded.");
  const second = new World();
  await second.opened((direction, message) => [
    direction === "to-host" && isRecord(message) ? recorded.message : message,
  ]);
  void second.client.send("rpc", "other").catch(() => undefined);
  await until(() => second.hostSide.failures.length > 0, "The replay was accepted.");
  expect(second.hostSide.received.length === 0, "The replayed message arrived.");
  first.close();
  second.close();
  return `stopped with ${second.hostSide.failures[0]}`;
});

await check("another host or session ID gives no connection", async () => {
  for (const change of [{ hostId: "host-other" }, { sessionId: "session-other" }]) {
    const world = new World({ host: change });
    world.connect();
    await until(() => world.clientSide.failures.length > 0, "The link opened.");
    expect(world.clientSide.bindings.length === 0, "The client accepted the link.");
    world.close();
  }
  return "both stopped in the handshake";
});

await check("a wrong confirmation in a resume stops the session and removes nothing silently", async () => {
  const world = new World();
  const line = await world.opened();
  await world.client.send("rpc", "one");
  await until(() => world.hostSide.received.length === 1, "The message is missing.");
  line.cut();
  await settle(5);
  world.connect((direction, message) => {
    const frame = decodeWebPathFrame(message);
    return [
      direction === "to-client" && frame.type === "resume"
        ? encodeWebPathFrame({ ...frame, receivedThrough: 1_000 })
        : message,
    ];
  });
  await until(() => world.clientSide.failures.length > 0, "The client accepted it.");
  expect(world.clientSide.failures[0] === "missing_record", `The reason is ${world.clientSide.failures[0]}.`);
  world.close();
  return "the client stopped with missing_record";
});

await check("a server in the middle that opens the encryption fails the host key check", async () => {
  const host = generateKeyPairSync("ed25519");
  const client = new World();
  const middleToHost = new World();
  await client.opened();
  await middleToHost.opened();
  const transcript = (binding: string) =>
    Buffer.from(
      teamProtocolV2AuthenticationTranscript({
        hostId: HOST_ID,
        sessionId: SESSION_ID,
        ticket: "ticket",
        clientPublicKey: "client-key",
        clientNonce: "client-nonce",
        hostNonce: "host-nonce",
        clientFingerprint: binding,
        hostFingerprint: binding,
      }),
    );
  const [clientBinding] = client.clientSide.bindings;
  const [honestBinding] = client.hostSide.bindings;
  const [hostBinding] = middleToHost.hostSide.bindings;
  expect(Boolean(clientBinding && honestBinding && hostBinding), "A binding is missing.");
  const honest = sign(null, transcript(honestBinding ?? ""), host.privateKey);
  const forwarded = sign(null, transcript(hostBinding ?? ""), host.privateKey);
  expect(verify(null, transcript(clientBinding ?? ""), host.publicKey, honest), "The real host was refused.");
  expect(!verify(null, transcript(clientBinding ?? ""), host.publicKey, forwarded), "The middle was accepted.");
  client.close();
  middleToHost.close();
  return "the real host passes; a signature from a second encrypted link does not";
});

await check("the line shows no content", async () => {
  const world = new World();
  const line = await world.opened();
  const secret = "the secret words of this chat";
  await world.client.send("rpc", secret);
  await world.host.send("files", new TextEncoder().encode(secret));
  await until(() => world.hostSide.received.length + world.clientSide.received.length === 2, "Data is missing.");
  const all = Buffer.concat(line.seen.map(({ message }) => message));
  expect(!all.includes(secret) && !all.includes("secret"), "The content is readable.");
  world.close();
  return `${all.byteLength} bytes on the line, no content in them`;
});

await check("an older app ignores what it does not know", () => {
  const ready = {
    type: "ready",
    version: 1,
    connectionId: "connection-1",
    resumeToken: "resume-1",
    iceServers: [{ urls: ["stun:stun.example.test:3478"] }],
  };
  const old = decodeSignalServerMessage(ready);
  const current = decodeSignalServerMessage({ ...ready, capabilities: [WEB_PATH_CAPABILITY] });
  expect(old?.type === "ready" && current?.type === "ready", "The ready message was refused.");
  expect(old.capabilities === undefined, "A missing capability was read as present.");
  expect(current.capabilities?.includes(WEB_PATH_CAPABILITY) === true, "The capability is missing.");
  const offer = {
    type: "web-path-offer",
    version: 1,
    connectionId: "connection-1",
    pathId: "p".repeat(22),
    token: "t".repeat(43),
    expiresInMs: 30_000,
  };
  expect(decodeSignalServerMessage(offer)?.type === "web-path-offer", "The offer was refused.");
  expect(decodeSignalServerMessage({ ...offer, type: "web-path-later" }) === null, "An unknown type is not ignored.");
  return "missing, present and unknown values work";
});

mkdirSync(OUT, { recursive: true });
const failed = checks.filter(({ passed }) => !passed).length;
writeFileSync(
  join(OUT, "report.json"),
  `${JSON.stringify({ passed: checks.length - failed, failed, checks }, null, 2)}\n`,
);
process.stdout.write(`${checks.length - failed} passed, ${failed} failed\n`);
process.exit(failed > 0 ? 1 : 0);
