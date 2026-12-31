import { SIGNAL_PROTOCOL_VERSION, type SignalClientMessage } from "@codebot/contracts/signal-protocol/messages";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { BridgeCommand } from "./team-webrtc";

const CONNECTION = "connection-1";
const PATH_ID = "p".repeat(22);
const TOKEN = "t".repeat(43);
const PAGE_LOAD_LIMIT_MS = 60_000;

interface PageMessage {
  type: string;
  peerId?: string;
  reason?: string;
}

let socket: FakeSocket;
let connections: FakeConnection[] = [];
let posted: PageMessage[] = [];
let page: FakePort;

const sdp = (device: string, ice = device) => `v=0\r\na=ice-ufrag:${ice}\r\na=fingerprint:sha-256 ${device}\r\n`;

class FakeSocket extends EventTarget {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 3;
  readyState = FakeSocket.CONNECTING;
  sent: SignalClientMessage[] = [];

  constructor() {
    super();
    socket = this;
    setTimeout(() => {
      this.readyState = FakeSocket.OPEN;
      this.dispatchEvent(new Event("open"));
    }, 10);
  }

  send(text: string): void {
    this.sent.push(JSON.parse(text));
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

class FakeConnection {
  connectionState = "new";
  signalingState = "stable";
  localDescription: RTCSessionDescriptionInit | null = null;
  remoteDescription: RTCSessionDescriptionInit | null = null;
  onconnectionstatechange: (() => void) | null = null;

  constructor() {
    connections.push(this);
  }

  setConfiguration(): void {}

  async createAnswer(): Promise<RTCSessionDescriptionInit> {
    return { type: "answer", sdp: sdp("AA") };
  }

  async setLocalDescription(description: RTCSessionDescriptionInit): Promise<void> {
    this.localDescription = description;
  }

  async setRemoteDescription(description: RTCSessionDescriptionInit): Promise<void> {
    this.remoteDescription = description;
  }

  stop(): void {
    this.connectionState = "closed";
    this.onconnectionstatechange?.();
  }

  close(): void {
    this.connectionState = "closed";
  }
}

const posts = (type: string) => posted.filter((message) => message.type === type);
const sent = (type: string) => socket.sent.filter((message) => message.type === type);

async function command(input: Partial<BridgeCommand> & Pick<BridgeCommand, "type">): Promise<void> {
  page.onmessage?.(new MessageEvent("message", { data: { commandId: "c", peerId: "host-1", ...input } }));
  await vi.advanceTimersByTimeAsync(20);
}

async function receive(message: Record<string, string | number | boolean>): Promise<void> {
  const data = JSON.stringify({ version: SIGNAL_PROTOCOL_VERSION, ...message });
  socket.dispatchEvent(new MessageEvent("message", { data }));
  await vi.advanceTimersByTimeAsync(20);
}

async function connect(peer: "host" | "client", privateNetwork = false): Promise<void> {
  await command({
    type: "connect",
    signalUrl: "wss://signal.test",
    token: "t",
    peer,
    privateNetwork,
    iceTransportPolicy: "all",
  });
}

async function announceDevice(): Promise<string> {
  await receive({
    type: "peer-ready",
    connectionId: CONNECTION,
    sessionId: "session-1",
    userId: "user-1",
    membershipId: "member-1",
    role: "owner",
    sessionExpiresAt: 4_000_000_000,
    resumed: false,
  });
  return posts("incoming-peer")[0]?.peerId ?? "";
}

async function offerWebPath(): Promise<string> {
  const peerId = await announceDevice();
  await receive({
    type: "web-path-offer",
    connectionId: CONNECTION,
    pathId: PATH_ID,
    token: TOKEN,
    expiresInMs: 30_000,
  });
  return peerId;
}

const offer = (device: string, ice = device) =>
  receive({ type: "offer", connectionId: CONNECTION, channel: "team", sdp: sdp(device, ice) });

describe("the web path of a host", () => {
  beforeEach(async () => {
    vi.useFakeTimers();
    vi.resetModules();
    connections = [];
    posted = [];
    vi.stubGlobal("WebSocket", FakeSocket);
    vi.stubGlobal("RTCPeerConnection", FakeConnection);
    page = new FakePort();
    await import("./team-webrtc");
    const start = new MessageEvent("message", { data: "codebot-team-webrtc-port", source: window });
    Object.defineProperty(start, "ports", { value: [page] });
    window.dispatchEvent(start);
  }, PAGE_LOAD_LIMIT_MS);

  afterEach(async () => {
    await command({ type: "close" });
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("is named by a host that uses all networks", async () => {
    await connect("host");
    expect(sent("hello")).toMatchObject([{ capabilities: ["web-path-v1"] }]);
  });

  it.each([
    ["host", true],
    ["client", false],
  ] as const)("is not named by a %s with the private network route %s", async (peer, privateNetwork) => {
    await connect(peer, privateNetwork);
    expect(sent("hello")).toHaveLength(1);
    expect(sent("hello")[0]).not.toHaveProperty("capabilities");
  });

  it("gives the offer of the server to the app", async () => {
    await connect("host");
    const peerId = await offerWebPath();
    expect(posts("web-path-offer")).toEqual([
      {
        type: "web-path-offer",
        peerId,
        connectionId: CONNECTION,
        pathId: PATH_ID,
        token: TOKEN,
        expiresInMs: 30_000,
      },
    ]);
  });

  it("keeps the device when its WebRTC connection is lost, and takes a new one", async () => {
    await connect("host");
    const peerId = await offerWebPath();
    await offer("BB");
    connections[0]?.stop();
    expect(posts("peer-connection-closed")).toMatchObject([{ peerId, reason: "connection-closed" }]);
    await offer("CC");
    expect(connections).toHaveLength(2);
    expect(sent("answer")).toHaveLength(2);
    expect(sent("disconnect")).toEqual([]);
    expect(posts("peer-disconnected")).toEqual([]);
  });

  it("closes the old WebRTC connection when the device makes another one", async () => {
    await connect("host");
    await offerWebPath();
    await offer("BB");
    await offer("CC");
    expect(posts("peer-connection-closed")).toMatchObject([{ reason: "identity-changed" }]);
    expect(connections).toHaveLength(2);
    expect(sent("disconnect")).toEqual([]);
  });

  it("makes a new WebRTC connection for another identity, also without a web path", async () => {
    await connect("host");
    const peerId = await announceDevice();
    await offer("BB");
    await offer("BB", "restart");
    expect(posts("peer-connection-closed")).toEqual([]);
    expect(connections).toHaveLength(1);
    await offer("CC");
    expect(posts("peer-connection-closed")).toMatchObject([{ peerId, reason: "identity-changed" }]);
    expect(connections).toHaveLength(2);
    expect(sent("answer")).toHaveLength(3);
    expect(sent("disconnect")).toEqual([]);
    expect(posts("peer-disconnected")).toEqual([]);
  });

  it("does nothing for a command that names an earlier WebRTC connection", async () => {
    await connect("host");
    const peerId = await offerWebPath();
    await offer("BB");
    await command({ type: "close-connection", peerId, connection: "AN EARLIER ONE" });
    expect(posts("peer-connection-closed")).toEqual([]);
    await command({ type: "send", peerId, channel: "rpc", data: "{}", connection: "AN EARLIER ONE" });
    expect(posts("command-error")).toHaveLength(1);
    await command({ type: "close-connection", peerId, connection: "" });
    expect(posts("peer-connection-closed")).toMatchObject([{ peerId, reason: "this-side" }]);
  });

  it("ignores an offer of a web path that is not valid", async () => {
    await connect("host");
    await announceDevice();
    await receive({ type: "web-path-offer", connectionId: CONNECTION, pathId: "short" });
    expect(posts("web-path-offer")).toEqual([]);
    expect(posts("peer-error")).toEqual([]);
    expect(posts("peer-disconnected")).toEqual([]);
  });

  it("lets the device go when the web path ended and no WebRTC connection is left", async () => {
    await connect("host");
    const peerId = await offerWebPath();
    await command({ type: "close-connection", peerId });
    expect(posts("peer-disconnected")).toEqual([]);
    await command({ type: "release-peer", peerId, pathId: "an-earlier-path" });
    expect(posts("peer-disconnected")).toEqual([]);
    await command({ type: "release-peer", peerId, pathId: PATH_ID });
    expect(posts("peer-disconnected")).toMatchObject([{ peerId, reason: "no-path" }]);
    expect(sent("disconnect")).toHaveLength(1);
  });
});
