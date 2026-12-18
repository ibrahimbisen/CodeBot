import type { DynamicRecord } from "@codebot/contracts/runtime-values";
import type { TeamProtocolV2Json } from "@codebot/contracts/team-protocol/v2";
import {
  createRemoteTeamPeer,
  type RemoteTeamCommandResult,
  type RemoteTeamPeerActions,
} from "@codebot/team-client/remote-peer";

declare global {
  interface Window {
    guestBootstrap(hostId: string, publicKey: string, sessionId: string | null): Promise<string>;
    guest: {
      events: DynamicRecord[];
      states: string[];
      connect(hostId: string, hostPublicKey: string): Promise<unknown>;
      request(method: string, path: string, body: TeamProtocolV2Json): Promise<RemoteTeamCommandResult>;
    };
  }
}

const events: DynamicRecord[] = [];
const states: string[] = [];
const actions: RemoteTeamPeerActions = {
  getBootstrap: async (hostId, key, sessionId) => JSON.parse(await window.guestBootstrap(hostId, key, sessionId)),
  endSession: async () => undefined,
  onConnectionUpdate: async (update) => {
    states.push(`${update.state}${update.message ? `: ${update.message}` : ""}`);
  },
  onTeamEvent: async (_hostId, event) => {
    events.push({ ...event });
  },
};
const peer = createRemoteTeamPeer({ current: actions });
const commandId = () => crypto.randomUUID();

window.guest = {
  events,
  states,
  connect: (hostId, hostPublicKey) => peer.execute({ id: commandId(), type: "connect", hostId, hostPublicKey }),
  request: (method, path, body) => peer.execute({ id: commandId(), type: "request", method, path, body }),
};
