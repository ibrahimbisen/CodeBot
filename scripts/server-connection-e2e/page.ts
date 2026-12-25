// The page of the test client: one or more Team API peers (the code of the phone and web client) in a hidden browser.
// Each peer is one person. The hooks spoil answers and events on purpose, to test how the client handles them.
import { type DynamicRecord, isDynamicRecord, isString } from "@codebot/contracts/runtime-values";
import { TEAM_WEB_CLIENT_PROTOCOL } from "@codebot/contracts/team-protocol/current";
import type { TeamProtocolV2Json } from "@codebot/contracts/team-protocol/v2";
import {
  createRemoteTeamPeer,
  type RemoteTeamCommandResult,
  type RemoteTeamPeerActions,
} from "@codebot/team-client/remote-peer";

interface StateLine {
  at: number;
  state: string;
}

interface PeerRecord {
  peer: ReturnType<typeof createRemoteTeamPeer>;
  events: string[];
  states: StateLine[];
  steps: string[];
  sessions: string[];
}

interface Spoil {
  /** The next answer to this path is replaced by an answer that the client cannot read. */
  answerOf: string | null;
  /** The next answer to this path has an empty body. */
  emptyOf: string | null;
  /** The next answer to this path has the status 200 and no body at all (an empty string). */
  silentOf: string | null;
  /** The next events are replaced by an event that the client does not know. */
  unknownEvents: number;
  /** The next events are replaced by an event with a body that the client cannot read. */
  brokenEvents: number;
  /** The next later part of a large message waits this long. */
  pauseMs: number;
  /** Each answer waits this long (a slow host). */
  slowMs: number;
}

declare global {
  interface Window {
    scBootstrap(name: string, hostId: string, publicKey: string, sessionId: string | null): Promise<string>;
    sc: {
      spoil: Spoil;
      add(name: string): void;
      connect(name: string, hostId: string, hostPublicKey: string): Promise<RemoteTeamCommandResult>;
      disconnect(name: string): Promise<RemoteTeamCommandResult>;
      request(name: string, method: string, path: string, body: TeamProtocolV2Json): Promise<RemoteTeamCommandResult>;
      setActive(name: string, active: boolean): void;
      networkMoved(name: string): void;
      eventsFailed(name: string): void;
      states(name: string): string[];
      events(name: string): string[];
      steps(name: string): string[];
      sessions(name: string): string[];
      clear(name: string): void;
    };
  }
}

const peers = new Map<string, PeerRecord>();
const spoil: Spoil = {
  answerOf: null,
  emptyOf: null,
  silentOf: null,
  unknownEvents: 0,
  brokenEvents: 0,
  pauseMs: 0,
  slowMs: 0,
};
const spoiledRequests = new Map<string, "wrong" | "empty" | "silent">();

function frameOf(data: unknown): DynamicRecord | null {
  if (!isString(data) || !data.startsWith("{")) return null;
  try {
    const value = JSON.parse(data);
    return isDynamicRecord(value) ? value : null;
  } catch {
    return null;
  }
}

const send = RTCDataChannel.prototype.send;
RTCDataChannel.prototype.send = function (this: RTCDataChannel, data: never) {
  const frame = frameOf(data);
  const payload = frame?.payload;
  if (isDynamicRecord(payload) && isString(frame?.requestId) && isString(payload.path)) {
    const path = payload.path.split("?")[0];
    if (spoil.answerOf === path) {
      spoiledRequests.set(frame.requestId, "wrong");
      spoil.answerOf = null;
    } else if (spoil.emptyOf === path) {
      spoiledRequests.set(frame.requestId, "empty");
      spoil.emptyOf = null;
    } else if (spoil.silentOf === path) {
      spoiledRequests.set(frame.requestId, "silent");
      spoil.silentOf = null;
    }
  }
  send.call(this, data);
};

function laterPart(data: unknown): boolean {
  return data instanceof ArrayBuffer && data.byteLength > 17 && new DataView(data).getUint32(12) > 0;
}

function spoiled<T>(data: T): T | string {
  const frame = frameOf(data);
  if (frame?.type === "response" && isString(frame.requestId)) {
    const kind = spoiledRequests.get(frame.requestId);
    spoiledRequests.delete(frame.requestId);
    if (kind === "wrong") return JSON.stringify({ ...frame, result: { status: 200, body: { wrong: true } } });
    if (kind === "empty") return JSON.stringify({ ...frame, result: { status: 200, body: null } });
    if (kind === "silent") return JSON.stringify({ ...frame, result: { status: 204 } });
  }
  if (frame?.type === "event" && spoil.unknownEvents > 0) {
    spoil.unknownEvents -= 1;
    return JSON.stringify({ ...frame, payload: { type: "team-event-from-the-future", value: 1 } });
  }
  if (frame?.type === "event" && spoil.brokenEvents > 0) {
    spoil.brokenEvents -= 1;
    return JSON.stringify({ ...frame, payload: { type: "team-presence", snapshot: 7 } });
  }
  return data;
}

const handler = Object.getOwnPropertyDescriptor(RTCDataChannel.prototype, "onmessage");
Object.defineProperty(RTCDataChannel.prototype, "onmessage", {
  configurable: true,
  ...(handler?.get ? { get: handler.get } : {}),
  set(this: RTCDataChannel, listen: (event: MessageEvent) => void) {
    let order = Promise.resolve();
    handler?.set?.call(this, (event: MessageEvent) => {
      order = order.then(async () => {
        if (spoil.pauseMs > 0 && laterPart(event.data)) {
          const pause = spoil.pauseMs;
          spoil.pauseMs = 0;
          await new Promise((resume) => setTimeout(resume, pause));
        }
        if (spoil.slowMs > 0 && frameOf(event.data)?.type === "response")
          await new Promise((resume) => setTimeout(resume, spoil.slowMs));
        listen(new MessageEvent("message", { data: spoiled(event.data) }));
      });
    });
  },
});

function record(name: string): PeerRecord {
  const found = peers.get(name);
  if (!found) throw new Error(`no peer ${name}`);
  return found;
}

const commandId = () => crypto.randomUUID();

window.sc = {
  spoil,
  add(name) {
    const events: string[] = [];
    const states: StateLine[] = [];
    const steps: string[] = [];
    const sessions: string[] = [];
    const actions: RemoteTeamPeerActions = {
      getBootstrap: async (hostId, key, sessionId) => {
        const bootstrap = JSON.parse(await window.scBootstrap(name, hostId, key, sessionId));
        sessions.push(bootstrap.sessionId);
        return bootstrap;
      },
      endSession: async () => undefined,
      onConnectionUpdate: async (update) => {
        const resync = update.resync ? " resync" : "";
        const reference = update.reference ? ` [${update.reference}]` : "";
        states.push({ at: Date.now(), state: `${update.state}${resync}${reference}` });
      },
      onTeamEvent: async (_hostId, event) => {
        events.push(event.type);
      },
      onDiagnostic: async ({ step, detail }) => {
        steps.push(`${new Date().toISOString().slice(11, 23)} ${step}${detail ? `: ${detail}` : ""}`);
      },
    };
    const peer = createRemoteTeamPeer({ current: actions }, { clientProtocol: TEAM_WEB_CLIENT_PROTOCOL });
    peers.set(name, { peer, events, states, steps, sessions });
  },
  connect: (name, hostId, hostPublicKey) =>
    record(name).peer.execute({ id: commandId(), type: "connect", hostId, hostPublicKey }),
  disconnect: (name) => record(name).peer.execute({ id: commandId(), type: "disconnect" }),
  request: (name, method, path, body) =>
    record(name).peer.execute({ id: commandId(), type: "request", method, path, body }),
  setActive: (name, active) => record(name).peer.setActive(active),
  networkMoved: (name) => record(name).peer.networkMoved(),
  eventsFailed: (name) => record(name).peer.eventsFailed(),
  states: (name) => record(name).states.map((line) => line.state),
  events: (name) => record(name).events,
  steps: (name) => record(name).steps,
  sessions: (name) => record(name).sessions,
  clear: (name) => {
    const item = record(name);
    item.events.length = 0;
  },
};
