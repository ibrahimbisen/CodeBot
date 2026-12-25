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

declare global {
  interface Window {
    phoneBootstrap(hostId: string, publicKey: string, sessionId: string | null): Promise<string>;
    phone: {
      events: string[];
      states: StateLine[];
      steps: string[];
      sessions: string[];
      spoil: { answerOf: string | null; events: number; pauseMs: number };
      connect(hostId: string, hostPublicKey: string): Promise<RemoteTeamCommandResult>;
      request(method: string, path: string, body: TeamProtocolV2Json): Promise<RemoteTeamCommandResult>;
      setActive(active: boolean): void;
      networkMoved(): void;
      eventsFailed(): void;
    };
  }
}

const events: string[] = [];
const states: StateLine[] = [];
const steps: string[] = [];
const sessions: string[] = [];
const spoil: Window["phone"]["spoil"] = { answerOf: null, events: 0, pauseMs: 0 };
const spoiledRequests = new Set<string>();

function frameOf(data: unknown): DynamicRecord | null {
  if (!isString(data) || !data.startsWith("{")) return null;
  const value = JSON.parse(data);
  return isDynamicRecord(value) ? value : null;
}

const send = RTCDataChannel.prototype.send;
RTCDataChannel.prototype.send = function (this: RTCDataChannel, data: never) {
  const payload = frameOf(data)?.payload;
  const frame = frameOf(data);
  if (spoil.answerOf && isDynamicRecord(payload) && payload.path === spoil.answerOf && isString(frame?.requestId)) {
    spoiledRequests.add(frame.requestId);
    spoil.answerOf = null;
  }
  send.call(this, data);
};

function laterPart(data: unknown): boolean {
  return data instanceof ArrayBuffer && data.byteLength > 17 && new DataView(data).getUint32(12) > 0;
}

function spoiled<T>(data: T): T | string {
  const frame = frameOf(data);
  if (frame?.type === "response" && isString(frame.requestId) && spoiledRequests.delete(frame.requestId))
    return JSON.stringify({ ...frame, result: { status: 200, body: { wrong: true } } });
  if (frame?.type === "event" && spoil.events > 0) {
    spoil.events -= 1;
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
          steps.push("a paused message goes on");
        }
        listen(new MessageEvent("message", { data: spoiled(event.data) }));
      });
    });
  },
});

const actions: RemoteTeamPeerActions = {
  getBootstrap: async (hostId, key, sessionId) => {
    const bootstrap = JSON.parse(await window.phoneBootstrap(hostId, key, sessionId));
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
const commandId = () => crypto.randomUUID();

window.phone = {
  events,
  states,
  steps,
  sessions,
  spoil,
  connect: (hostId, hostPublicKey) => peer.execute({ id: commandId(), type: "connect", hostId, hostPublicKey }),
  request: (method, path, body) => peer.execute({ id: commandId(), type: "request", method, path, body }),
  setActive: (active) => peer.setActive(active),
  networkMoved: () => peer.networkMoved(),
  eventsFailed: () => peer.eventsFailed(),
};
