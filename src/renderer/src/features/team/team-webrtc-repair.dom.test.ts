import { SIGNAL_PROTOCOL_VERSION, type SignalClientMessage } from "@codebot/contracts/signal-protocol/messages";
import { TEAM_PROTOCOL_V2_CHANNELS } from "@codebot/contracts/team-protocol/v2";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { BridgeCommand } from "./team-webrtc";
import { encodeTeamWebRtcPayload } from "./team-webrtc-framing";

const CONNECTION = "connection-1";
const FINGERPRINT = `a=fingerprint:sha-256 ${Array.from({ length: 32 }, () => "AB").join(":")}`;

interface SignalReply {
  type: string;
  connectionId?: string;
  resumeToken?: string;
  iceServers?: string[];
  channel?: string;
  sdp?: string;
}

interface PageMessage {
  type: string;
  peerId?: string;
  reason?: string;
  channel?: string;
  data?: string | ArrayBuffer;
}

let networkUp = true;
let hostOnSignal = true;
let hostAnswers = true;
let pathFollowsAnswer = true;
let sockets: FakeSocket[] = [];
let connection: FakeConnection;
let posted: PageMessage[] = [];
let page: FakePort;

const sdp = (generation: number) => `v=0\r\na=ice-ufrag:u${generation}\r\n${FINGERPRINT}\r\n`;

class FakeSocket extends EventTarget {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 3;
  readyState = FakeSocket.CONNECTING;
  sent: SignalClientMessage[] = [];

  constructor(readonly url: string) {
    super();
    sockets.push(this);
    this.open();
  }

  open(): void {
    setTimeout(() => {
      if (this.readyState !== FakeSocket.CONNECTING) return;
      if (!networkUp) {
        this.open();
        return;
      }
      this.readyState = FakeSocket.OPEN;
      this.dispatchEvent(new Event("open"));
    }, 100);
  }

  send(text: string): void {
    const message: SignalClientMessage = JSON.parse(text);
    this.sent.push(message);
    if (!networkUp) return;
    if (message.type === "hello") {
      if (hostOnSignal)
        this.receive({ type: "ready", connectionId: CONNECTION, resumeToken: "resume", iceServers: [] });
      else this.receive({ type: "host-waiting", resumeToken: "resume" });
    }
    if (message.type === "offer" && hostOnSignal && hostAnswers)
      this.receive({ type: "answer", connectionId: CONNECTION, channel: "team", sdp: sdp(100) });
  }

  receive(message: SignalReply): void {
    setTimeout(() => {
      if (this.readyState !== FakeSocket.OPEN) return;
      const data = JSON.stringify({ version: SIGNAL_PROTOCOL_VERSION, ...message });
      this.dispatchEvent(new MessageEvent("message", { data }));
    }, 50);
  }

  close(): void {
    this.readyState = FakeSocket.CLOSED;
  }
}

class FakePort extends EventTarget implements MessagePort {
  onmessage: ((event: MessageEvent) => void) | null = null;
  onmessageerror: ((event: MessageEvent) => void) | null = null;

  start(): void {}
  close(): void {}

  postMessage(message: PageMessage): void {
    posted.push(message);
  }
}

class FakeChannel extends EventTarget {
  readyState = "connecting";
  binaryType = "";
  bufferedAmount = 0;
  bufferedAmountLowThreshold = 0;
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;

  constructor(readonly label: string) {
    super();
  }

  send(): void {}
  close(): void {}
}

class FakeConnection {
  connectionState = "new";
  signalingState = "stable";
  iceGatheringState = "complete";
  localDescription: RTCSessionDescriptionInit | null = null;
  remoteDescription: RTCSessionDescriptionInit | null = null;
  channels: FakeChannel[] = [];
  generation = 1;
  closed = false;
  onconnectionstatechange: (() => void) | null = null;

  constructor() {
    connection = this;
  }

  createDataChannel(label: string): FakeChannel {
    const channel = new FakeChannel(label);
    this.channels.push(channel);
    return channel;
  }

  setConfiguration(): void {}

  restartIce(): void {
    this.generation += 1;
  }

  async createOffer(): Promise<RTCSessionDescriptionInit> {
    return { type: "offer", sdp: sdp(this.generation) };
  }

  async setLocalDescription(description: RTCSessionDescriptionInit): Promise<void> {
    this.localDescription = description;
    this.signalingState = "have-local-offer";
  }

  async setRemoteDescription(description: RTCSessionDescriptionInit): Promise<void> {
    if (this.signalingState !== "have-local-offer") throw new Error("There is no offer to answer.");
    this.remoteDescription = description;
    this.signalingState = "stable";
    if (pathFollowsAnswer && networkUp) setTimeout(() => this.become("connected"), 200);
  }

  async getStats(): Promise<Map<string, unknown>> {
    return new Map();
  }

  become(state: string): void {
    if (this.closed || this.connectionState === state) return;
    this.connectionState = state;
    this.onconnectionstatechange?.();
  }

  close(): void {
    this.closed = true;
  }
}

const posts = (type: string) => posted.filter((message) => message.type === type);
const offers = () => sockets.flatMap((socket) => socket.sent).filter((message) => message.type === "offer").length;
const pass = (seconds: number) => vi.advanceTimersByTimeAsync(seconds * 1000);

function command(input: Partial<BridgeCommand> & Pick<BridgeCommand, "type">): void {
  page.onmessage?.(new MessageEvent("message", { data: { commandId: "c", peerId: "host-1", ...input } }));
}

async function connect(): Promise<void> {
  command({ type: "connect", signalUrl: "wss://signal.test", token: "t", peer: "client", iceTransportPolicy: "all" });
  await pass(1);
  for (const channel of connection.channels) {
    channel.readyState = "open";
    channel.onopen?.();
  }
  await pass(1);
  expect(posts("peer-connected").length).toBeGreaterThan(0);
  expect(connection.connectionState).toBe("connected");
}

async function breakNetwork(seconds: number): Promise<void> {
  networkUp = false;
  connection.become("disconnected");
  await pass(seconds);
  networkUp = true;
}

describe("a connection to another computer on a weak network", () => {
  beforeEach(async () => {
    vi.useFakeTimers();
    vi.resetModules();
    vi.spyOn(Math, "random").mockReturnValue(0.5);
    networkUp = true;
    hostOnSignal = true;
    hostAnswers = true;
    pathFollowsAnswer = true;
    sockets = [];
    posted = [];
    vi.stubGlobal("WebSocket", FakeSocket);
    vi.stubGlobal("RTCPeerConnection", FakeConnection);
    page = new FakePort();
    await import("./team-webrtc");
    const start = new MessageEvent("message", { data: "codebot-team-webrtc-port", source: window });
    Object.defineProperty(start, "ports", { value: [page] });
    window.dispatchEvent(start);
    await connect();
    return () => {
      command({ type: "close" });
      vi.useRealTimers();
      vi.unstubAllGlobals();
    };
  });

  it.each([5, 10, 20, 40])("keeps its connection over a break of %i s", async (seconds) => {
    const first = connection;
    await breakNetwork(seconds);
    expect(posts("peer-disconnected")).toEqual([]);
    expect(posts("peer-path-lost")).toHaveLength(1);
    await pass(16);
    expect(posts("peer-path-restored")).toHaveLength(1);
    expect(connection).toBe(first);
    expect(first.closed).toBe(false);
    expect(first.connectionState).toBe("connected");
  });

  it("starts the first repair within 2 s", async () => {
    const before = offers();
    connection.become("disconnected");
    await pass(1);
    expect(offers()).toBe(before);
    await pass(1);
    expect(offers()).toBe(before + 1);
    expect(connection.connectionState).toBe("connected");
  });

  it("gives up on a computer that is off after 60 s, with few messages to Signal", async () => {
    const opened = sockets.length;
    hostOnSignal = false;
    connection.become("disconnected");
    await pass(59);
    expect(posts("peer-disconnected")).toEqual([]);
    await pass(2);
    expect(posts("peer-disconnected")).toMatchObject([{ peerId: "host-1", reason: "no-path" }]);
    expect(sockets.length - opened).toBeLessThanOrEqual(2);
    expect(sockets.slice(opened).flatMap((socket) => socket.sent).length).toBeLessThanOrEqual(6);
  });

  it("makes a new connection when the computer answers and the path stays dead", async () => {
    pathFollowsAnswer = false;
    connection.become("disconnected");
    await pass(13);
    expect(posts("peer-disconnected")).toEqual([]);
    await pass(3);
    expect(posts("peer-disconnected")).toMatchObject([{ reason: "no-path" }]);
  });

  it("starts the time again after a wake", async () => {
    networkUp = false;
    connection.become("disconnected");
    await pass(50);
    command({ type: "renew-signals" });
    await pass(20);
    expect(posts("peer-disconnected")).toEqual([]);
    networkUp = true;
    await pass(16);
    expect(connection.connectionState).toBe("connected");
  });

  it("starts the time again when the computer slept during the break", async () => {
    networkUp = false;
    connection.become("disconnected");
    await pass(5);
    vi.setSystemTime(Date.now() + 10 * 60_000);
    await pass(10);
    expect(posts("peer-disconnected")).toEqual([]);
    networkUp = true;
    await pass(16);
    expect(connection.connectionState).toBe("connected");
  });

  it("stays connected on a network that breaks every 2 minutes for an hour", async () => {
    const first = connection;
    for (let flap = 0; flap < 25; flap += 1) {
      connection.become("disconnected");
      await pass(5);
      expect(connection.connectionState).toBe("connected");
      await pass(115);
    }
    expect(posts("peer-disconnected")).toEqual([]);
    expect(connection).toBe(first);
  });

  it("ends a connection that needs a repair again and again without a stable minute", async () => {
    for (let flap = 0; flap < 25 && posts("peer-disconnected").length === 0; flap += 1) {
      connection.become("disconnected");
      await pass(10);
    }
    expect(posts("peer-disconnected")).toMatchObject([{ reason: "ice-restarts" }]);
  });

  it("reports the parts of a slow large answer as a sign of life", async () => {
    const rpc = connection.channels.find((channel) => channel.label === TEAM_PROTOCOL_V2_CHANNELS.rpc);
    const answer = "agent ".repeat(200_000);
    const frames = [...encodeTeamWebRtcPayload(answer, 64 * 1024)];
    expect(frames.length).toBeGreaterThan(5);
    for (const [index, frame] of frames.entries()) {
      await pass(4);
      rpc?.onmessage?.({ data: frame });
      expect(posts("data")).toHaveLength(index === frames.length - 1 ? 1 : 0);
    }
    expect(posts("peer-heard")).toHaveLength(frames.length - 1);
    expect(posts("data")[0]).toMatchObject({ channel: "rpc", data: answer });
  });
});
