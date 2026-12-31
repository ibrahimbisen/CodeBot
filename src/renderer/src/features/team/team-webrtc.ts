import { isString } from "@codebot/contracts/runtime-values";
import { decodeSignalServerMessage } from "@codebot/contracts/signal-protocol/decode";
import {
  SIGNAL_NO_READY_CLOSE_CODE,
  SIGNAL_PROTOCOL_VERSION,
  SIGNAL_TURN_REFRESH_INTERVAL_MS,
  type SignalClientMessage,
  type SignalServerMessage,
} from "@codebot/contracts/signal-protocol/messages";
import { WEB_PATH_CAPABILITY } from "@codebot/contracts/signal-protocol/web-path";
import { BROWSER_EGRESS_CHANNEL } from "@codebot/contracts/team-protocol/browser-egress-v1";
import { TEAM_PROTOCOL_V2_CHANNELS } from "@codebot/contracts/team-protocol/v2";
import { sourceText } from "@codebot/i18n/source";
import { iceCandidateRoute } from "@codebot/team-client/ice-diagnostics";
import { encodeTeamWebRtcPayload, TeamWebRtcPayloadDecoder } from "./team-webrtc-framing";
import {
  isHomeNetworkPath,
  isPrivateNetworkCandidate,
  isTailscalePath,
  lanHostCandidate,
  privateNetworkSdp,
} from "./team-webrtc-private-network";
import {
  announceRemoteVideoTrack,
  announcesRemoteVideoTrack,
  offerSdpForVideoTrack,
  REMOTE_VIDEO_TRACK_FEEDBACK_LABEL,
  supportsVideoTrack,
  VideoTrackLink,
} from "./team-webrtc-video-track";

type DataChannelKind = "rpc" | "events" | "files" | "desktop" | "input";

export interface BridgeCommand {
  commandId: string;
  type:
    | "connect"
    | "prepare-signal"
    | "disconnect"
    | "disconnect-peer"
    | "release-peer"
    | "close-connection"
    | "send"
    | "restart-ice"
    | "renew-signals"
    | "set-private-network"
    | "open-egress"
    | "close-egress"
    | "send-egress"
    | "close"
    | "ping";
  peerId: string;
  signalUrl?: string;
  token?: string;
  peer?: "host" | "client";
  iceTransportPolicy?: "all" | "relay";
  privateNetwork?: boolean;
  lanAddress?: string;
  waitForHost?: boolean;
  pathId?: string;
  connection?: string;
  channel?: DataChannelKind;
  data?: string | ArrayBuffer;
}

type DropReason =
  | "no-path"
  | "ice-restarts"
  | "signal-replaced"
  | "signal-refused"
  | "signal-protocol"
  | "other-side"
  | "channel-closed"
  | "bad-data"
  | "identity-changed"
  | "private-network"
  | "new-session"
  | "frame-timeout"
  | "connection-closed"
  | "this-side";

interface MainBridgeMessage {
  type: string;
  commandId?: string;
  peerId?: string;
  hostId?: string;
  channel?: DataChannelKind;
  data?: string | ArrayBuffer;
  path?: "p2p" | "relay";
  home?: boolean;
  route?: string;
  side?: "host" | "client";
  url?: string;
  errorCode?: number;
  errorText?: string;
  code?: string;
  message?: string;
  terminal?: boolean;
  connectionId?: string | null;
  sessionId?: string;
  userId?: string;
  membershipId?: string;
  role?: "owner" | "admin" | "member";
  sessionExpiresAt?: number;
  localFingerprint?: string;
  remoteFingerprint?: string;
  iceServers?: RTCIceServer[];
  retryInMs?: number;
  reason?: DropReason;
  pathId?: string;
  token?: string;
  expiresInMs?: number;
  interruptedMs?: number;
  stalledMs?: number;
}

interface PathRepair {
  startedAt: number;
  step: number;
  timer: number;
  dueAt: number;
  stalls: number;
  answers: number;
  answeredAt: number;
}

interface PeerState {
  id: string;
  signalHost: PeerState | null;
  pathId: string | null;
  connectedAs: string;
  clients: Map<string, PeerState>;
  role: "host" | "client";
  signalUrl: string;
  token: string;
  resumeToken: string | null;
  socket: WebSocket | null;
  connectionId: string | null;
  peerConnection: RTCPeerConnection | null;
  iceServers: RTCIceServer[];
  iceTransportPolicy: "all" | "relay";
  privateNetwork: boolean;
  waitForHost: boolean;
  lanAddress: string | undefined;
  reportedPath: string;
  pathChecks: number[];
  hostWaiting: boolean;
  signalUp: boolean;
  channels: Partial<Record<DataChannelKind, RTCDataChannel>>;
  payloadDecoders: Partial<Record<DataChannelKind, TeamWebRtcPayloadDecoder>>;
  /** The other peer answered on the input lane, so it reads that lane. */
  inputReady: boolean;
  videoTrack: VideoTrackLink | null;
  videoTrackOffered: boolean;
  otherSideTakesVideoTrack: boolean;
  desktopBinaries: number;
  egress: RTCDataChannel | null;
  egressChain: Promise<void>;
  reconnectAttempt: number;
  reconnectTimer: number | null;
  turnRefreshTimer: number | null;
  turnRefreshDueAt: number;
  signalReadyTimer: number | null;
  signalProbeTimer: number | null;
  signalStartedAt: number;
  signalHeardAt: number;
  repair: PathRepair | null;
  connectedAt: number;
  partReportedAt: number;
  iceRestartPending: boolean;
  iceRestarting: boolean;
  iceRestarts: number;
  iceRestartsInAll: number;
  iceRestartedAt: number;
  restartIceOnReady: boolean;
  pathLost: boolean;
  interruptedAt: number | null;
  relayFound: boolean;
  signalChain: Promise<void>;
  closed: boolean;
}

const REPAIR_DELAYS_MS = [1_500, 5_000, 8_000, 12_000, 15_000];
const REPAIR_SPREAD = 0.1;
const REPAIR_LIMIT_MS = 60_000;
const FIRST_PATH_LIMIT_MS = 15_000;
const REPAIR_OFFER_GAP_MS = 4_500;
const REPAIR_STALL_MS = 5_000;
const MAXIMUM_REPAIR_STALLS = 3;
const ANSWERED_REPAIRS_LIMIT = 2;
const ANSWERED_REPAIR_WAIT_MS = 6_000;
const SIGNAL_OPEN_PATIENCE_MS = 10_000;
const PART_REPORT_PAUSE_MS = 1_000;
const SIGNAL_READY_DEADLINE_MS = 30_000;
const SIGNAL_PROBE_INTERVAL_MS = 45_000;
const SIGNAL_PROBE_DEADLINE_MS = 15_000;
const SIGNAL_FIRST_RETRY_LIMIT_MS = 10_000;
const SIGNAL_RETRY_LIMIT_MS = 30_000;
const SIGNAL_RENEW_PAUSE_MS = 3_000;
const SIGNAL_REVIVE_SPREAD_MS = 1_000;
const PATH_CHECK_DELAYS_MS = [3_000, 10_000];
const STABLE_PATH_MS = 60_000;
const RELAYED_FRAME_DEADLINE_MS = 30_000;
const SIGNAL_HOLD_SPREAD_MS = 5_000;

const STALL_CHECK_MS = 5_000;
const STALL_REPORT_MS = 60_000;

let signalsRenewedAt = 0;
const peers = new Map<string, PeerState>();
let stallCheckedAt = Date.now();
let lastStall = { at: 0, ms: 0 };

function checkStall(): void {
  const now = Date.now();
  const late = now - stallCheckedAt - STALL_CHECK_MS;
  stallCheckedAt = now;
  if (late >= STALL_CHECK_MS) lastStall = { at: now, ms: late };
}
window.setInterval(checkStall, STALL_CHECK_MS);

function recentStall(): { stalledMs?: number } {
  const now = Date.now();
  const late = now - stallCheckedAt - STALL_CHECK_MS;
  if (late >= STALL_CHECK_MS) return { stalledMs: late };
  return now - lastStall.at < STALL_REPORT_MS ? { stalledMs: lastStall.ms } : {};
}

function postDropped(peerId: string, reason: DropReason): void {
  post({ type: "peer-disconnected", peerId, reason, ...recentStall() });
}
let signalRetryAt = 0;

interface PreparedSignal {
  signalUrl: string;
  socket: WebSocket;
  refused: boolean;
  timer: number;
  listeners: AbortController;
}
const PREPARED_SIGNAL_LIFETIME_MS = 30_000;
const preparedSignals = new Map<string, PreparedSignal>();
/** The channels that must be open before the peer counts as connected. `input` is extra: an older peer lacks it. */
const dataChannelNames = ["rpc", "events", "files", "desktop"] as const;
/** The label of the input lane of the remote screen (mouse, keys), so a large video frame does not delay it. */
const INPUT_CHANNEL_LABEL = "codebot.remote-desktop.input.v1";
/** The first message that a peer with the input lane sends on it. A peer that does not send it has no input lane. */
const INPUT_READY_MARKER = "codebot-input-ready";
const DATA_CHANNEL_QUEUE_BYTES = 256 * 1024;
const DATA_CHANNEL_LOW_BYTES = 64 * 1024;
const EGRESS_QUEUE_BYTES = 4 * 1024 * 1024;
const LOSSES: ReadonlySet<DropReason> = new Set([
  "no-path",
  "ice-restarts",
  "channel-closed",
  "bad-data",
  "identity-changed",
  "frame-timeout",
  "connection-closed",
]);
const maximumIceRestarts = 20;
const maximumIceRestartsInAll = 30;
let mainPort: MessagePort;

const receiveMainPort = (event: MessageEvent): void => {
  if (event.source !== window || event.data !== "codebot-team-webrtc-port") return;
  const port = event.ports[0];
  if (!port) throw new Error("The Team WebRTC message port is missing.");
  window.removeEventListener("message", receiveMainPort);
  mainPort = port;
  mainPort.onmessage = (event: MessageEvent<BridgeCommand>) => void handleCommand(event.data);
  mainPort.start();
  post({ type: "bridge-ready" });
};
window.addEventListener("message", receiveMainPort);

window.addEventListener("online", () => {
  renewSignals();
});

function renewSignals(): void {
  const now = Date.now();
  if (now - signalsRenewedAt < SIGNAL_RENEW_PAUSE_MS) return;
  signalsRenewedAt = now;
  for (const state of peers.values()) {
    if (state.signalHost) continue;
    if (state.repair) restartRepair(state, state.repair);
    else replaceSignal(state);
  }
}

async function handleCommand(command: BridgeCommand): Promise<void> {
  try {
    if (command.type === "connect") {
      if (
        !command.signalUrl ||
        !command.token ||
        !command.peer ||
        (command.iceTransportPolicy !== "all" && command.iceTransportPolicy !== "relay")
      )
        throw new Error("The WebRTC connection command is invalid.");
      const prepared = takePreparedSignal(command.peerId, command.signalUrl);
      disconnect(command.peerId);
      const state: PeerState = {
        id: command.peerId,
        signalHost: null,
        pathId: null,
        connectedAs: "",
        clients: new Map(),
        role: command.peer,
        signalUrl: command.signalUrl,
        token: command.token,
        resumeToken: null,
        socket: null,
        connectionId: null,
        peerConnection: null,
        iceServers: [],
        iceTransportPolicy: command.iceTransportPolicy,
        privateNetwork: command.peer === "host" && command.privateNetwork === true,
        waitForHost: command.peer === "client" && command.waitForHost === true,
        lanAddress: command.lanAddress,
        reportedPath: "",
        pathChecks: [],
        hostWaiting: false,
        signalUp: false,
        channels: {},
        payloadDecoders: {},
        inputReady: false,
        videoTrack: null,
        videoTrackOffered: false,
        otherSideTakesVideoTrack: false,
        desktopBinaries: 0,
        egress: null,
        egressChain: Promise.resolve(),
        reconnectAttempt: 0,
        reconnectTimer: null,
        turnRefreshTimer: null,
        turnRefreshDueAt: 0,
        signalReadyTimer: null,
        signalProbeTimer: null,
        signalStartedAt: 0,
        signalHeardAt: 0,
        repair: null,
        connectedAt: 0,
        partReportedAt: 0,
        iceRestartPending: false,
        iceRestarting: false,
        iceRestarts: 0,
        iceRestartsInAll: 0,
        iceRestartedAt: 0,
        restartIceOnReady: false,
        pathLost: false,
        interruptedAt: null,
        relayFound: false,
        signalChain: Promise.resolve(),
        closed: false,
      };
      peers.set(state.id, state);
      connectSignal(state, prepared);
    } else if (command.type === "prepare-signal") {
      if (!command.signalUrl) throw new Error("The WebRTC connection command is invalid.");
      prepareSignal(command.peerId, command.signalUrl);
    } else if (command.type === "disconnect") {
      disconnect(command.peerId);
    } else if (command.type === "disconnect-peer") {
      const state = requirePeer(command.peerId);
      if (state.signalHost) disconnect(state.id, "this-side");
      else disconnectPeerConnection(state);
    } else if (command.type === "release-peer") {
      releasePeer(command.peerId, command.pathId);
    } else if (command.type === "close-connection") {
      const state = peers.get(command.peerId);
      if (state && isConnectedAs(state, command.connection)) endConnection(state, "this-side");
    } else if (command.type === "send") {
      const state = requirePeer(command.peerId);
      if (!isConnectedAs(state, command.connection)) throw new Error(sourceText("error.remote.channelNotOpen"));
      // Input goes on its own lane when the other peer has one; else on the desktop lane (an older app).
      const lane =
        command.channel === "input" && !(state.inputReady && state.channels.input?.readyState === "open")
          ? "desktop"
          : command.channel;
      const channel = lane ? state.channels[lane] : null;
      if (channel?.readyState !== "open" || command.data === undefined)
        throw new Error(sourceText("error.remote.channelNotOpen"));
      if (lane === "desktop" && sendOnVideoTrack(state, command.data)) {
        post({ type: "command-complete", commandId: command.commandId });
        return;
      }
      await sendChannelPayload(state, channel, command.data);
    } else if (command.type === "open-egress") {
      const state = requirePeer(command.peerId);
      if (state.role !== "client" || !state.peerConnection || state.channels.rpc?.readyState !== "open")
        throw new Error(sourceText("error.remote.channelNotOpen"));
      if (!state.egress || state.egress.readyState === "closing" || state.egress.readyState === "closed")
        bindEgressChannel(state, state.peerConnection.createDataChannel(BROWSER_EGRESS_CHANNEL, { ordered: true }));
    } else if (command.type === "close-egress") {
      const state = peers.get(command.peerId);
      state?.egress?.close();
    } else if (command.type === "send-egress") {
      const state = requirePeer(command.peerId);
      const channel = state.egress;
      const data = command.data;
      if (channel?.readyState !== "open" || data === undefined)
        throw new Error(sourceText("error.remote.channelNotOpen"));
      const sent = state.egressChain.then(async () => {
        await waitForWritableChannel(channel, EGRESS_QUEUE_BYTES);
        if (channel.readyState !== "open") throw new Error(sourceText("error.remote.channelNotOpen"));
        if (isString(data)) channel.send(data);
        else channel.send(data);
      });
      state.egressChain = sent.catch(() => undefined);
      await sent;
    } else if (command.type === "restart-ice") {
      await restartIce(requirePeer(command.peerId));
    } else if (command.type === "renew-signals") {
      renewSignals();
    } else if (command.type === "set-private-network") {
      const host = peers.get(command.peerId);
      if (host) setPrivateNetwork(host, command.privateNetwork === true);
    } else if (command.type === "close") {
      for (const peerId of [...preparedSignals.keys()]) dropPreparedSignal(peerId);
      for (const peerId of [...peers.keys()]) disconnect(peerId);
    }
    post({ type: "command-complete", commandId: command.commandId });
  } catch (error) {
    post({
      type: "command-error",
      commandId: command.commandId,
      message: commandFailureText(error),
    });
  }
}

function commandFailureText(error: unknown): string {
  return error instanceof Error && error.name === "Error"
    ? error.message
    : sourceText("error.remote.webRtcCommandFailed");
}

function prepareSignal(peerId: string, signalUrl: string): void {
  if (peers.has(peerId)) return;
  dropPreparedSignal(peerId);
  if (Date.now() < signalRetryAt) return;
  const socket = new WebSocket(signalUrl);
  const listeners = new AbortController();
  const prepared: PreparedSignal = {
    signalUrl,
    socket,
    refused: false,
    timer: window.setTimeout(() => dropPreparedSignal(peerId), PREPARED_SIGNAL_LIFETIME_MS),
    listeners,
  };
  const drop = () => {
    if (preparedSignals.get(peerId) === prepared) dropPreparedSignal(peerId);
  };
  socket.addEventListener("open", () => post({ type: "signal-open", peerId }), { signal: listeners.signal });
  let refusal: string | null = null;
  socket.addEventListener(
    "message",
    (event) => {
      prepared.refused = true;
      refusal = signalErrorCode(event.data) ?? refusal;
    },
    { signal: listeners.signal },
  );
  socket.addEventListener(
    "close",
    (event) => {
      holdSignalAfterClose(event.code, refusal);
      drop();
    },
    { signal: listeners.signal },
  );
  socket.addEventListener("error", drop, { signal: listeners.signal });
  preparedSignals.set(peerId, prepared);
}

function takePreparedSignal(peerId: string, signalUrl: string): WebSocket | null {
  const prepared = preparedSignals.get(peerId);
  if (!prepared) return null;
  preparedSignals.delete(peerId);
  clearTimeout(prepared.timer);
  prepared.listeners.abort();
  const usable =
    prepared.signalUrl === signalUrl &&
    !prepared.refused &&
    (prepared.socket.readyState === WebSocket.CONNECTING || prepared.socket.readyState === WebSocket.OPEN);
  if (usable) return prepared.socket;
  prepared.socket.close(1000, "Peer stopped");
  return null;
}

function dropPreparedSignal(peerId: string): void {
  takePreparedSignal(peerId, "")?.close(1000, "Peer stopped");
}

function connectSignal(state: PeerState, prepared: WebSocket | null = null): void {
  if (state.closed || state.socket) {
    prepared?.close(1000, "Peer stopped");
    return;
  }
  if (Date.now() < signalRetryAt) {
    prepared?.close(1000, "Signal retry pending");
    scheduleSignalReconnect(state);
    return;
  }
  const socket = prepared ?? new WebSocket(state.signalUrl);
  state.socket = socket;
  state.signalStartedAt = Date.now();
  if (state.role === "host") state.signalChain = Promise.resolve();
  const sendHello = () => {
    const hello: SignalClientMessage = {
      type: "hello",
      version: SIGNAL_PROTOCOL_VERSION,
      peer: state.role,
      token: state.resumeToken ?? state.token,
      ...(state.role === "host" ? { multiplex: true } : {}),
      ...(state.role === "host" && !state.privateNetwork ? { capabilities: [WEB_PATH_CAPABILITY] } : {}),
      ...(state.waitForHost || keepsLink(state) ? { waitForHost: true } : {}),
    };
    socket.send(JSON.stringify(hello));
    awaitSignalReady(state, socket);
  };
  const open = prepared?.readyState === WebSocket.OPEN;
  if (!open)
    socket.addEventListener("open", () => {
      post({ type: "signal-open", peerId: state.id });
      sendHello();
    });
  let refusal: string | null = null;
  socket.addEventListener("message", (event) => {
    if (!isString(event.data)) return;
    if (state.socket === socket) state.signalHeardAt = Date.now();
    refusal = signalErrorCode(event.data) ?? refusal;
    state.signalChain = state.signalChain
      .then(async () => {
        if (state.closed || state.socket !== socket) return;
        let message: SignalServerMessage | null;
        try {
          message = decodeSignalServerMessage(JSON.parse(event.data));
        } catch {
          return failSignalProtocol(state);
        }
        if (message) await handleSignal(state, message);
      })
      .catch(() => failPeer(state))
      .then(() => {
        if (state.socket === socket) probeSignalLater(state);
      });
  });
  socket.addEventListener("close", (event) => {
    if (state.socket !== socket) return;
    state.socket = null;
    state.signalUp = false;
    clearSignalLiveness(state);
    const lostWait = state.hostWaiting && !keepsLink(state);
    state.hostWaiting = false;
    if ((state.role === "host" || lostWait) && !state.closed)
      post({ type: "signal-closed", peerId: state.id, code: String(event.code), terminal: event.code === 4000 });
    if (event.code === 4000) {
      disconnect(state.id, "signal-replaced");
      postDropped(state.id, "signal-replaced");
      return;
    }
    holdSignalAfterClose(event.code, refusal);
    if (!state.closed) scheduleSignalReconnect(state);
  });
  socket.addEventListener("error", () => socket.close());
  if (open) sendHello();
}

async function handleSignal(state: PeerState, message: SignalServerMessage): Promise<void> {
  if (
    message.type === "slack-delivery" ||
    message.type === "discord-session" ||
    message.type === "discord-delivery" ||
    message.type === "webhook-ready" ||
    message.type === "webhook-delivery" ||
    message.type === "github-ready" ||
    message.type === "github-delivery" ||
    message.type === "telegram-delivery" ||
    message.type === "telegram-call-result" ||
    message.type === "queued-delivery"
  )
    return;
  if (message.type === "host-waiting") {
    state.hostWaiting = true;
    state.resumeToken = message.resumeToken;
    markSignalUp(state);
    if (!keepsLink(state)) post({ type: "host-waiting", peerId: state.id });
    return;
  }
  if (message.type === "account-profile-changed") {
    post({ type: "account-profile-changed", peerId: state.id });
    return;
  }
  if (message.type === "account-servers-changed") {
    post({ type: "account-servers-changed", peerId: state.id });
    return;
  }
  if (message.type === "error") {
    if (message.code === "rate_limited") {
      signalRetryAt = Date.now() + 60_000;
      state.socket?.close();
    }
    const staleRelay = message.code === "permission_denied" && state.role === "host";
    const terminal =
      message.code === "session_revoked" ||
      message.code === "authentication_required" ||
      (message.code === "permission_denied" && !staleRelay) ||
      message.code === "host_busy";
    post({
      type: "peer-error",
      peerId: state.id,
      code: message.code,
      message: message.message,
      terminal,
    });
    if (terminal) {
      disconnect(state.id, "signal-refused");
      postDropped(state.id, "signal-refused");
    }
    return;
  }
  if (message.type === "ready") {
    markSignalUp(state);
    if (state.hostWaiting && message.connectionId === null) {
      state.resumeToken = message.resumeToken;
      return;
    }
    state.hostWaiting = false;
    const turnRefresh = message.connectionId === null;
    const client = state.role === "client" && state.connectionId ? state.peerConnection : null;
    const shouldRestartIce = Boolean(
      client &&
        (state.restartIceOnReady ||
          client.connectionState !== "connected" ||
          (turnRefresh &&
            (await selectedPath(client).then(
              ({ path }) => path,
              () => "relay",
            )) === "relay")),
    );
    state.restartIceOnReady = false;
    state.resumeToken = message.resumeToken;
    state.connectionId = message.connectionId ?? state.connectionId;
    state.iceServers = message.iceServers;
    for (const client of state.clients.values()) {
      client.iceServers = state.iceServers;
      client.peerConnection?.setConfiguration({
        iceServers: usableIceServers(client),
        bundlePolicy: "max-bundle",
        iceTransportPolicy: client.iceTransportPolicy,
      });
      post({ type: "ice-servers", peerId: client.id, iceServers: usableIceServers(client) });
    }
    if (state.peerConnection)
      state.peerConnection.setConfiguration({
        iceServers: usableIceServers(state),
        bundlePolicy: "max-bundle",
        iceTransportPolicy: state.iceTransportPolicy,
      });
    if (state.role === "client" && state.peerConnection && !shouldRestartIce && !turnRefresh)
      scheduleTurnRefresh(state, Math.max(0, state.turnRefreshDueAt - Date.now()));
    else scheduleTurnRefresh(state);
    post({ type: "ice-servers", peerId: state.id, iceServers: usableIceServers(state) });
    post({ type: "signal-ready", peerId: state.id });
    if (shouldRestartIce) state.iceRestartPending = true;
    if (state.iceRestartPending) await retryPendingIceRestart(state);
    if (state.role === "client" && state.connectionId && !state.peerConnection) {
      const connection = createPeerConnection(state, state.iceServers);
      createDataChannel(state, connection, "rpc");
      createDataChannel(state, connection, "events");
      createDataChannel(state, connection, "files");
      createDataChannel(state, connection, "desktop");
      createDataChannel(state, connection, "input");
      const offer = await connection.createOffer();
      await connection.setLocalDescription(offer);
      sendSignal(state, {
        type: "offer",
        version: SIGNAL_PROTOCOL_VERSION,
        connectionId: state.connectionId,
        channel: "team",
        sdp: requiredDescriptionSdp(offer),
      });
    }
    return;
  }
  if (message.type === "peer-ready" && state.role === "host") {
    let client = state.clients.get(message.sessionId);
    if (client && !message.resumed) {
      disconnect(client.id, "new-session");
      client = undefined;
    }
    if (!client) {
      client = {
        ...state,
        id: crypto.randomUUID(),
        signalHost: state,
        pathId: null,
        connectedAs: "",
        clients: new Map(),
        socket: null,
        connectionId: null,
        peerConnection: null,
        channels: {},
        payloadDecoders: {},
        videoTrack: null,
        videoTrackOffered: false,
        reportedPath: "",
        pathChecks: [],
        desktopBinaries: 0,
        reconnectTimer: null,
        turnRefreshTimer: null,
        turnRefreshDueAt: 0,
        signalReadyTimer: null,
        signalProbeTimer: null,
        repair: null,
        connectedAt: 0,
        partReportedAt: 0,
        pathLost: false,
        interruptedAt: null,
        relayFound: false,
        signalChain: Promise.resolve(),
      };
      state.clients.set(message.sessionId, client);
      peers.set(client.id, client);
    }
    client.connectionId = message.connectionId;
    post({
      type: "incoming-peer",
      peerId: client.id,
      hostId: state.id,
      connectionId: message.connectionId,
      sessionId: message.sessionId,
      userId: message.userId,
      membershipId: message.membershipId,
      role: message.role,
      sessionExpiresAt: message.sessionExpiresAt,
    });
    if (!client.peerConnection) createPeerConnection(client, client.iceServers);
    return;
  }
  if (state.role === "host" && !state.signalHost && message.connectionId) {
    const client = [...state.clients.values()].find((peer) => peer.connectionId === message.connectionId);
    if (client) {
      let deadline = 0;
      try {
        await Promise.race([
          handleSignal(client, message),
          new Promise<never>((_, reject) => {
            deadline = window.setTimeout(() => reject(new Error("Relayed frame timed out")), RELAYED_FRAME_DEADLINE_MS);
          }),
        ]);
      } catch {
        failPeer(client);
        disconnect(client.id, "frame-timeout");
      } finally {
        clearTimeout(deadline);
      }
    }
    return;
  }
  if (message.type === "web-path-offer") {
    if (!state.signalHost || state.privateNetwork) return;
    state.pathId = message.pathId;
    post({
      type: "web-path-offer",
      peerId: state.id,
      connectionId: message.connectionId,
      pathId: message.pathId,
      token: message.token,
      expiresInMs: message.expiresInMs,
    });
    return;
  }
  if (message.type === "disconnect" && message.connectionId === state.connectionId) {
    if (state.signalHost) {
      state.connectionId = null;
      disconnect(state.id, "other-side");
      return;
    }
    endRepair(state);
    state.peerConnection?.close();
    state.peerConnection = null;
    state.connectionId = null;
    state.channels = {};
    state.inputReady = false;
    closeVideoTrack(state);
    for (const decoder of Object.values(state.payloadDecoders)) decoder?.reset();
    state.payloadDecoders = {};
    postDropped(state.id, "other-side");
    return;
  }
  if (
    message.type !== "offer" &&
    message.type !== "answer" &&
    message.type !== "ice-candidate" &&
    message.type !== "ice-restart"
  ) {
    return;
  }
  if (message.channel !== "team" || message.connectionId !== state.connectionId) return;
  if (message.type === "offer") {
    const known = sdpFingerprint(state.peerConnection?.remoteDescription?.sdp);
    const offered = sdpFingerprint(message.sdp);
    if (state.signalHost && known && offered && known !== offered) endConnection(state, "identity-changed");
    const connection = state.peerConnection ?? createPeerConnection(state, state.iceServers);
    if (restartsIce(connection, message.sdp) && !countIceRestart(state, connection)) {
      dropConnection(state, "ice-restarts");
      return;
    }
    const offersVideo = supportsVideoTrack() && /^m=video /mu.test(message.sdp);
    const offerSdp = state.privateNetwork ? privateNetworkSdp(message.sdp) : message.sdp;
    await connection.setRemoteDescription({
      type: "offer",
      sdp: offersVideo ? offerSdpForVideoTrack(offerSdp) : offerSdp,
    });
    const videoTrack = offersVideo ? openVideoTrack(state) : null;
    await videoTrack?.answer(connection).catch(() => undefined);
    const answer = await connection.createAnswer();
    await connection.setLocalDescription(answer);
    await videoTrack?.raiseLimit(connection).catch(() => undefined);
    if (state.closed) return;
    const answerSdp = state.privateNetwork
      ? privateNetworkSdp(requiredDescriptionSdp(answer))
      : requiredDescriptionSdp(answer);
    sendSignal(state, {
      type: "answer",
      version: SIGNAL_PROTOCOL_VERSION,
      connectionId: message.connectionId,
      channel: "team",
      sdp: supportsVideoTrack() ? announceRemoteVideoTrack(answerSdp) : answerSdp,
    });
  } else if (message.type === "answer") {
    const previousFingerprint = sdpFingerprint(state.peerConnection?.remoteDescription?.sdp);
    if (previousFingerprint && sdpFingerprint(message.sdp) !== previousFingerprint) {
      dropConnection(state, "identity-changed");
      return;
    }
    state.otherSideTakesVideoTrack = announcesRemoteVideoTrack(message.sdp);
    post({ type: "peer-answered", peerId: state.id });
    if (state.peerConnection?.signalingState !== "have-local-offer") return;
    if (state.repair) {
      state.repair.answers += 1;
      state.repair.answeredAt = Date.now();
    }
    await state.peerConnection?.setRemoteDescription({ type: "answer", sdp: message.sdp });
  } else if (message.type === "ice-candidate") {
    if (state.privateNetwork && !isPrivateNetworkCandidate(message.candidate)) return;
    await state.peerConnection?.addIceCandidate({
      candidate: message.candidate,
      sdpMid: message.sdpMid,
      sdpMLineIndex: message.sdpMLineIndex,
    });
  } else {
    await restartIce(state);
  }
}

function createPeerConnection(state: PeerState, iceServers: RTCIceServer[]): RTCPeerConnection {
  const connection = new RTCPeerConnection({
    iceServers: state.privateNetwork ? [] : iceServers,
    bundlePolicy: "max-bundle",
    iceTransportPolicy: state.iceTransportPolicy,
  });
  state.peerConnection = connection;
  state.iceRestarts = 0;
  state.iceRestartsInAll = 0;
  state.iceRestartedAt = 0;
  state.connectedAt = 0;
  state.interruptedAt = null;
  state.relayFound = false;
  connection.onicegatheringstatechange = () => {
    if (state.peerConnection !== connection || connection.iceGatheringState !== "complete") return;
    if (state.role === "client" && !state.relayFound && usableIceServers(state).some(isRelayServer))
      post({ type: "path-blocked", peerId: state.id });
  };
  connection.onicecandidate = (event) => {
    if (event.candidate && /\styp relay\b/u.test(event.candidate.candidate)) state.relayFound = true;
    if (!event.candidate?.candidate || !state.connectionId) return;
    if (state.privateNetwork && !isPrivateNetworkCandidate(event.candidate.candidate)) return;
    const lan = state.lanAddress ? lanHostCandidate(event.candidate.candidate, state.lanAddress) : null;
    for (const candidate of lan ? [event.candidate.candidate, lan] : [event.candidate.candidate])
      sendSignal(state, {
        type: "ice-candidate",
        version: SIGNAL_PROTOCOL_VERSION,
        connectionId: state.connectionId,
        channel: "team",
        candidate,
        sdpMid: event.candidate.sdpMid,
        sdpMLineIndex: event.candidate.sdpMLineIndex,
      });
  };
  const candidateErrors = new Set<string>();
  connection.onicecandidateerror = (event) => {
    if (state.peerConnection !== connection) return;
    const key = `${event.url} ${event.errorCode}`;
    if (candidateErrors.has(key)) return;
    candidateErrors.add(key);
    post({
      type: "ice-candidate-error",
      peerId: state.id,
      side: state.role,
      url: event.url,
      errorCode: event.errorCode,
      errorText: event.errorText,
    });
  };
  connection.ondatachannel = (event) => {
    if (event.channel.label === BROWSER_EGRESS_CHANNEL && state.role === "host") {
      bindEgressChannel(state, event.channel);
      return;
    }
    if (event.channel.label === REMOTE_VIDEO_TRACK_FEEDBACK_LABEL) {
      if (state.role === "host" && supportsVideoTrack()) openVideoTrack(state).bindFeedback(event.channel);
      return;
    }
    const channel = channelKind(event.channel.label);
    if (channel) bindDataChannel(state, channel, event.channel);
  };
  connection.onconnectionstatechange = () => {
    if (state.peerConnection !== connection) return;
    if (connection.connectionState === "connected") {
      endRepair(state);
      state.connectedAt = Date.now();
      void reportSelectedPath(state, connection).catch(() => undefined);
      recheckSelectedPath(state, connection);
      if (state.pathLost) {
        state.pathLost = false;
        post({ type: "peer-path-restored", peerId: state.id });
      }
    }
    if (connection.connectionState === "disconnected" || connection.connectionState === "failed") {
      forgetSettledIceRestarts(state);
      state.interruptedAt ??= Date.now();
      repairPath(state, connection);
    }
    if (connection.connectionState === "failed" && state.signalHost && !state.pathLost) {
      state.pathLost = true;
      post({ type: "peer-path-lost", peerId: state.id });
    }
    if (connection.connectionState !== "closed") return;
    if (state.pathId) endConnection(state, "connection-closed");
    else postDropped(state.id, "connection-closed");
  };
  return connection;
}

function createDataChannel(state: PeerState, connection: RTCPeerConnection, channel: DataChannelKind): void {
  if (channel === "input") {
    // Reliable and ordered: a lost key-up would leave a key pressed. It is a lane of its own, so video does not delay it.
    bindDataChannel(state, channel, connection.createDataChannel(INPUT_CHANNEL_LABEL, { ordered: true }));
    return;
  }
  const label = channel === "desktop" ? "codebot.remote-desktop.signal.v1" : TEAM_PROTOCOL_V2_CHANNELS[channel];
  bindDataChannel(state, channel, connection.createDataChannel(label, { ordered: true }));
}

function bindDataChannel(state: PeerState, kind: DataChannelKind, channel: RTCDataChannel): void {
  channel.binaryType = "arraybuffer";
  channel.bufferedAmountLowThreshold = DATA_CHANNEL_LOW_BYTES;
  state.channels[kind] = channel;
  state.payloadDecoders[kind]?.reset();
  const decoder = new TeamWebRtcPayloadDecoder();
  state.payloadDecoders[kind] = decoder;
  if (kind === "input") state.inputReady = false;
  const announceInputLane = () => {
    if (kind !== "input" || state.role !== "host" || state.channels.input !== channel) return;
    void sendChannelPayload(state, channel, INPUT_READY_MARKER).catch(() => undefined);
    post({ type: "peer-input-lane", peerId: state.id });
  };
  channel.onopen = () => {
    announceInputLane();
    if (dataChannelNames.every((name) => state.channels[name]?.readyState === "open")) {
      try {
        const localFingerprint = descriptionFingerprint(state.peerConnection?.localDescription ?? null);
        const remoteFingerprint = descriptionFingerprint(state.peerConnection?.remoteDescription ?? null);
        state.connectedAs = remoteFingerprint;
        post({
          type: "peer-connected",
          peerId: state.id,
          connectionId: state.connectionId,
          localFingerprint,
          remoteFingerprint,
        });
      } catch {
        failPeer(state);
      }
    }
  };
  if (channel.readyState === "open") announceInputLane();
  channel.onmessage = (event) => {
    if (state.channels[kind] !== channel) return;
    try {
      const data = decoder.push(event.data);
      if (data === undefined) reportPart(state);
      if (kind === "input" && state.role === "client" && data === INPUT_READY_MARKER) {
        state.inputReady = true;
        return;
      }
      if (kind === "desktop" && data instanceof ArrayBuffer) noteDesktopBinary(state);
      if (data !== undefined) post({ type: "data", peerId: state.id, channel: kind, data });
    } catch {
      failPeer(state);
      if (state.pathId) return endConnection(state, "bad-data");
      disconnectPeerConnection(state);
      postDropped(state.id, "bad-data");
    }
  };
  channel.onerror = () => {
    if (kind === "input" || state.closed || state.channels[kind] !== channel) return;
    post({
      type: "peer-error",
      peerId: state.id,
      code: "data_channel_error",
      message: sourceText("error.remote.dataChannelFailed", { kind }),
    });
  };
  channel.onclose = () => {
    if (kind === "input") {
      // Losing the input lane does not end the connection: input goes on the desktop lane again.
      if (state.channels.input === channel) state.inputReady = false;
      return;
    }
    if (state.closed || state.channels[kind] !== channel) return;
    dropConnection(state, "channel-closed");
  };
}

function reportPart(state: PeerState): void {
  const now = Date.now();
  if (state.role !== "client" || now - state.partReportedAt < PART_REPORT_PAUSE_MS) return;
  state.partReportedAt = now;
  post({ type: "peer-heard", peerId: state.id });
}

function openVideoTrack(state: PeerState): VideoTrackLink {
  if (state.videoTrack) return state.videoTrack;
  const link = new VideoTrackLink(state.role, {
    desktop: (data) => {
      if (state.videoTrack === link) post({ type: "data", peerId: state.id, channel: "desktop", data });
    },
  });
  link.startReliable(state.desktopBinaries);
  state.videoTrack = link;
  return link;
}

function closeVideoTrack(state: PeerState): void {
  state.videoTrack?.close();
  state.videoTrack = null;
  state.videoTrackOffered = false;
  state.otherSideTakesVideoTrack = false;
  state.desktopBinaries = 0;
}

function noteDesktopBinary(state: PeerState): void {
  state.desktopBinaries += 1;
  state.videoTrack?.startReliable(state.desktopBinaries);
}

function sendOnVideoTrack(state: PeerState, data: string | ArrayBuffer): boolean {
  if (state.role === "client") {
    state.videoTrack?.sendAck(data);
    void offerVideoTrack(state).catch(() => closeVideoTrack(state));
    return false;
  }
  if (state.videoTrack?.send(data)) return true;
  if (data instanceof ArrayBuffer) noteDesktopBinary(state);
  return false;
}

async function offerVideoTrack(state: PeerState): Promise<void> {
  const connection = state.peerConnection;
  if (state.videoTrackOffered || !state.otherSideTakesVideoTrack || !supportsVideoTrack()) return;
  if (!connection || !state.connectionId || state.socket?.readyState !== WebSocket.OPEN) return;
  if (connection.connectionState !== "connected" || connection.signalingState !== "stable") return;
  state.videoTrackOffered = true;
  openVideoTrack(state).offer(connection);
  const offer = await connection.createOffer();
  if (state.peerConnection !== connection) return;
  await connection.setLocalDescription(offer);
  sendSignal(state, {
    type: "offer",
    version: SIGNAL_PROTOCOL_VERSION,
    connectionId: state.connectionId,
    channel: "team",
    sdp: requiredDescriptionSdp(offer),
  });
}

function bindEgressChannel(state: PeerState, channel: RTCDataChannel): void {
  const previous = state.egress;
  state.egress = channel;
  previous?.close();
  channel.binaryType = "arraybuffer";
  channel.bufferedAmountLowThreshold = 1024 * 1024;
  const current = () => !state.closed && state.egress === channel;
  channel.onopen = () => {
    if (current()) post({ type: "egress-open", peerId: state.id });
  };
  channel.onmessage = (event) => {
    if (!current()) return;
    const data = egressFrame(event.data);
    if (data !== null) post({ type: "egress-data", peerId: state.id, data });
    else channel.close();
  };
  channel.onclose = () => {
    if (state.egress !== channel) return;
    state.egress = null;
    if (!state.closed) post({ type: "egress-closed", peerId: state.id });
  };
}

function descriptionFingerprint(description: RTCSessionDescription | null): string {
  const fingerprint = sdpFingerprint(description?.sdp);
  if (!fingerprint) throw new Error("The WebRTC DTLS fingerprint is unavailable.");
  return fingerprint;
}

function sdpFingerprint(sdp: string | undefined): string | undefined {
  return sdp
    ?.match(/^a=fingerprint:sha-256\s+([^\r\n]+)$/imu)?.[1]
    ?.trim()
    .toUpperCase();
}

async function sendChannelPayload(
  state: PeerState,
  channel: RTCDataChannel,
  data: string | ArrayBuffer,
): Promise<void> {
  const maximumMessageSize = state.peerConnection?.sctp?.maxMessageSize ?? Number.POSITIVE_INFINITY;
  for (const frame of encodeTeamWebRtcPayload(data, maximumMessageSize)) {
    await waitForWritableChannel(channel, DATA_CHANNEL_QUEUE_BYTES);
    if (isString(frame)) channel.send(frame);
    else channel.send(frame);
  }
}

async function waitForWritableChannel(channel: RTCDataChannel, queueBytes: number): Promise<void> {
  while (channel.bufferedAmount > queueBytes) await waitForLowBuffer(channel);
}

function waitForLowBuffer(channel: RTCDataChannel): Promise<void> {
  return new Promise((resolve, reject) => {
    let settled = false;
    const timer = window.setTimeout(() => {
      if (settled) return;
      settled = true;
      channel.removeEventListener("bufferedamountlow", onLow);
      reject(new Error(sourceText("error.remote.channelBackpressure")));
    }, 60_000);
    const onLow = () => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      channel.removeEventListener("bufferedamountlow", onLow);
      resolve();
    };
    channel.addEventListener("bufferedamountlow", onLow);
    if (channel.bufferedAmount <= channel.bufferedAmountLowThreshold) onLow();
  });
}

async function restartIce(state: PeerState): Promise<void> {
  const connection = state.peerConnection;
  if (!connection || !state.connectionId || state.role !== "client") return;
  if (!countIceRestart(state, connection)) return dropConnection(state, "ice-restarts");
  connection.restartIce();
  const offer = await connection.createOffer({ iceRestart: true });
  await connection.setLocalDescription(offer);
  sendSignal(state, {
    type: "offer",
    version: SIGNAL_PROTOCOL_VERSION,
    connectionId: state.connectionId,
    channel: "team",
    sdp: requiredDescriptionSdp(offer),
  });
}

async function retryPendingIceRestart(state: PeerState): Promise<void> {
  if (
    !state.iceRestartPending ||
    state.iceRestarting ||
    state.closed ||
    state.role !== "client" ||
    !state.peerConnection ||
    !state.connectionId ||
    state.socket?.readyState !== WebSocket.OPEN
  )
    return;
  state.iceRestarting = true;
  state.iceRestartPending = false;
  try {
    await restartIce(state);
  } catch {
    state.iceRestartPending = true;
  } finally {
    state.iceRestarting = false;
  }
}

function forgetSettledIceRestarts(state: PeerState): void {
  if (state.interruptedAt !== null || state.connectedAt === 0) return;
  if (Date.now() - Math.max(state.connectedAt, state.iceRestartedAt) >= STABLE_PATH_MS) state.iceRestarts = 0;
}

function countIceRestart(state: PeerState, connection: RTCPeerConnection): boolean {
  forgetSettledIceRestarts(state);
  state.iceRestartedAt = Date.now();
  state.iceRestarts += 1;
  state.iceRestartsInAll += 1;
  const worn = state.iceRestartsInAll > maximumIceRestartsInAll && connection.connectionState !== "connected";
  return state.iceRestarts <= maximumIceRestarts && !worn;
}

function restartsIce(connection: RTCPeerConnection, offer: string): boolean {
  const current = connection.remoteDescription?.sdp;
  return current !== undefined && iceUfrag(current) !== iceUfrag(offer);
}

function iceUfrag(sdp: string): string | undefined {
  return sdp.match(/^a=ice-ufrag:(\S+)$/mu)?.[1];
}

function usableIceServers(state: PeerState): RTCIceServer[] {
  return state.privateNetwork ? [] : state.iceServers;
}

function setPrivateNetwork(host: PeerState, privateNetwork: boolean): void {
  if (host.role !== "host" || host.signalHost || host.privateNetwork === privateNetwork) return;
  host.privateNetwork = privateNetwork;
  for (const client of [...host.clients.values()]) {
    client.privateNetwork = privateNetwork;
    if (privateNetwork) dropConnection(client, "private-network");
  }
  post({ type: "ice-servers", peerId: host.id, iceServers: usableIceServers(host) });
}

function isRelayServer(server: RTCIceServer): boolean {
  return [server.urls].flat().some((url) => /^turns?:/u.test(url));
}

function dropConnection(state: PeerState, reason: DropReason): void {
  if (state.signalHost) {
    disconnect(state.id, reason);
    return;
  }
  disconnectPeerConnection(state);
  postDropped(state.id, reason);
}

function repairPath(state: PeerState, connection: RTCPeerConnection): void {
  if (state.role !== "client" || state.closed) return;
  if (!state.repair) {
    state.repair = {
      startedAt: Date.now(),
      step: 0,
      timer: 0,
      dueAt: 0,
      stalls: 0,
      answers: 0,
      answeredAt: 0,
    };
    reportPathLost(state);
    armRepair(state, state.repair);
    return;
  }
  if (connection.connectionState !== "failed" || Date.now() - state.iceRestartedAt < REPAIR_OFFER_GAP_MS) return;
  clearTimeout(state.repair.timer);
  state.repair.dueAt = Date.now();
  runRepair(state, state.repair);
}

function reportPathLost(state: PeerState): void {
  if (state.connectedAt === 0) return;
  state.pathLost = true;
  post({ type: "peer-path-lost", peerId: state.id });
}

function restartRepair(state: PeerState, repair: PathRepair): void {
  repair.startedAt = Date.now();
  repair.step = 1;
  repair.answers = 0;
  reportPathLost(state);
  replaceSignal(state);
  armRepair(state, repair);
}

function repairLimit(state: PeerState) {
  return state.connectedAt === 0 ? FIRST_PATH_LIMIT_MS : REPAIR_LIMIT_MS;
}

function armRepair(state: PeerState, repair: PathRepair, wait = repairDelay(repair)): void {
  clearTimeout(repair.timer);
  const now = Date.now();
  const delay = Math.max(0, Math.min(wait, repair.startedAt + repairLimit(state) - now));
  repair.dueAt = now + delay;
  repair.timer = window.setTimeout(() => runRepair(state, repair), delay);
}

function repairDelay(repair: PathRepair): number {
  const delay = REPAIR_DELAYS_MS[repair.step] ?? REPAIR_LIMIT_MS;
  return delay * (1 - REPAIR_SPREAD + Math.random() * 2 * REPAIR_SPREAD);
}

function runRepair(state: PeerState, repair: PathRepair): void {
  if (state.closed || state.repair !== repair) return;
  const now = Date.now();
  if (now - repair.dueAt >= REPAIR_STALL_MS && repair.stalls < MAXIMUM_REPAIR_STALLS) {
    repair.stalls += 1;
    restartRepair(state, repair);
    return;
  }
  const unhelpful = repair.answers >= ANSWERED_REPAIRS_LIMIT && now - repair.answeredAt >= ANSWERED_REPAIR_WAIT_MS;
  if (unhelpful || now - repair.startedAt >= repairLimit(state)) {
    disconnect(state.id, "no-path");
    postDropped(state.id, "no-path");
    return;
  }
  const offerAge = now - state.iceRestartedAt;
  if (offerAge < REPAIR_OFFER_GAP_MS) {
    armRepair(state, repair, REPAIR_OFFER_GAP_MS - offerAge);
    return;
  }
  repair.step += 1;
  armRepair(state, repair);
  tryRepair(state, repair, now);
}

function tryRepair(state: PeerState, repair: PathRepair, now: number): void {
  if (now < signalRetryAt || (state.hostWaiting && state.signalUp)) return;
  if (state.socket && !state.signalUp && now - state.signalStartedAt < SIGNAL_OPEN_PATIENCE_MS) return;
  const signalAnswers = repair.step === 1 || state.signalHeardAt > state.iceRestartedAt;
  if (!state.signalUp || state.socket?.readyState !== WebSocket.OPEN || !signalAnswers) {
    replaceSignal(state);
    return;
  }
  state.iceRestartPending = true;
  void retryPendingIceRestart(state);
}

function endRepair(state: PeerState): void {
  if (state.repair) clearTimeout(state.repair.timer);
  state.repair = null;
}

function requiredDescriptionSdp(description: RTCSessionDescriptionInit): string {
  if (!isString(description.sdp)) throw new Error("WebRTC did not create a session description.");
  return description.sdp;
}

async function reportSelectedPath(state: PeerState, connection: RTCPeerConnection): Promise<void> {
  const interruption =
    state.interruptedAt === null ? {} : { interruptedMs: Date.now() - state.interruptedAt, ...recentStall() };
  state.interruptedAt = null;
  const selected = await selectedPath(connection);
  notePath(state, selected);
  post({
    type: "ice-path",
    peerId: state.id,
    side: state.role,
    ...interruption,
    ...selected,
  });
}

function recheckSelectedPath(state: PeerState, connection: RTCPeerConnection): void {
  for (const timer of state.pathChecks) clearTimeout(timer);
  state.pathChecks = PATH_CHECK_DELAYS_MS.map((delay) =>
    window.setTimeout(() => {
      if (state.closed || state.peerConnection !== connection || connection.connectionState !== "connected") return;
      void selectedPath(connection)
        .then((selected) => {
          if (pathKey(selected) === state.reportedPath) return;
          notePath(state, selected);
          post({ type: "ice-path", peerId: state.id, side: state.role, ...selected });
        })
        .catch(() => undefined);
    }, delay),
  );
}

interface SelectedPath {
  path: "relay" | "p2p";
  route: string;
  home: boolean;
  tailscale: boolean;
}

function pathKey(selected: SelectedPath): string {
  return `${selected.path} ${selected.route} ${selected.home} ${selected.tailscale}`;
}

function notePath(state: PeerState, selected: SelectedPath): void {
  state.reportedPath = pathKey(selected);
}

async function selectedPath(connection: RTCPeerConnection): Promise<SelectedPath> {
  const stats = await connection.getStats();
  const transport = [...stats.values()].find((report) => report.type === "transport" && report.selectedCandidatePairId);
  const selectedPair = transport ? stats.get(transport.selectedCandidatePairId) : null;
  const pair =
    selectedPair ??
    [...stats.values()].find(
      (report) => report.type === "candidate-pair" && report.state === "succeeded" && report.nominated,
    ) ??
    [...stats.values()].find((report) => report.type === "candidate-pair" && report.state === "succeeded");
  const local = pair ? stats.get(pair.localCandidateId) : null;
  const remote = pair ? stats.get(pair.remoteCandidateId) : null;
  const path = local?.candidateType === "relay" || remote?.candidateType === "relay" ? "relay" : "p2p";
  return {
    path,
    route: iceCandidateRoute(local, remote),
    home: isHomeNetworkPath(local, remote, pair?.currentRoundTripTime),
    tailscale: path === "p2p" && isTailscalePath(local, remote),
  };
}

function sendSignal(state: PeerState, message: SignalClientMessage): void {
  const socket = (state.signalHost ?? state).socket;
  if (!socket || socket.readyState !== WebSocket.OPEN) throw new Error(sourceText("error.remote.signalNotConnected"));
  socket.send(JSON.stringify(message));
}

function replaceSignal(state: PeerState): void {
  if (state.closed) return;
  if (state.reconnectTimer !== null) clearTimeout(state.reconnectTimer);
  state.reconnectTimer = null;
  state.restartIceOnReady = true;
  // A new network or a wake starts the retries from the short delay, not from the long delay of the old outage.
  state.reconnectAttempt = 0;
  clearSignalLiveness(state);
  const socket = state.socket;
  state.socket = null;
  state.signalUp = false;
  socket?.close(1000, "Network changed");
  connectSignal(state);
}

function keepsLink(state: PeerState): boolean {
  return state.role === "client" && state.peerConnection !== null;
}

function sharesDownSignal(state: PeerState, other: PeerState): boolean {
  return !other.signalHost && !other.closed && !other.signalUp && other.signalUrl === state.signalUrl;
}

function signalRetryLimit(state: PeerState) {
  const first = [...peers.values()].find((other) => sharesDownSignal(state, other));
  return first === state ? SIGNAL_FIRST_RETRY_LIMIT_MS : SIGNAL_RETRY_LIMIT_MS;
}

function markSignalUp(state: PeerState): void {
  state.reconnectAttempt = 0;
  if (state.signalUp) return;
  state.signalUp = true;
  for (const other of peers.values()) {
    if (!sharesDownSignal(state, other) || other.reconnectTimer === null || Date.now() < signalRetryAt) continue;
    clearTimeout(other.reconnectTimer);
    other.reconnectAttempt = 0;
    other.reconnectTimer = window.setTimeout(() => {
      other.reconnectTimer = null;
      connectSignal(other);
    }, Math.random() * SIGNAL_REVIVE_SPREAD_MS);
  }
}

function scheduleSignalReconnect(state: PeerState): void {
  if (state.reconnectTimer !== null) return;
  const attempt = state.reconnectAttempt++;
  const holdMs = signalRetryAt - Date.now();
  const delay = Math.max(
    holdMs > 0 ? holdMs + Math.random() * SIGNAL_HOLD_SPREAD_MS : 0,
    attempt === 0
      ? 500 + Math.random() * 3_500
      : Math.min(signalRetryLimit(state), 500 * 2 ** attempt) * (0.5 + Math.random() / 2),
  );
  if (holdMs > 0) post({ type: "signal-held", peerId: state.id, retryInMs: Math.ceil(delay) });
  state.reconnectTimer = window.setTimeout(() => {
    state.reconnectTimer = null;
    connectSignal(state);
  }, delay);
}

function watchesSignal(state: PeerState): boolean {
  return state.role === "host" || state.hostWaiting;
}

function awaitSignalReady(state: PeerState, socket: WebSocket, deadline = SIGNAL_READY_DEADLINE_MS): void {
  if (!watchesSignal(state)) return;
  clearSignalLiveness(state);
  state.signalReadyTimer = window.setTimeout(() => {
    state.signalReadyTimer = null;
    if (state.closed || state.socket !== socket) return;
    state.socket = null;
    state.signalUp = false;
    state.hostWaiting = false;
    socket.close(1000, "No ready");
    post({ type: "signal-closed", peerId: state.id, code: SIGNAL_NO_READY_CLOSE_CODE, terminal: false });
    scheduleSignalReconnect(state);
  }, deadline);
}

function probeSignalLater(state: PeerState): void {
  if (!watchesSignal(state)) return;
  clearSignalLiveness(state);
  const socket = state.socket;
  state.signalProbeTimer = window.setTimeout(() => {
    state.signalProbeTimer = null;
    if (state.closed || !socket || state.socket !== socket || socket.readyState !== WebSocket.OPEN) return;
    sendSignal(state, { type: "turn-refresh", version: SIGNAL_PROTOCOL_VERSION, connectionId: null });
    awaitSignalReady(state, socket, SIGNAL_PROBE_DEADLINE_MS);
  }, SIGNAL_PROBE_INTERVAL_MS);
}

function clearSignalLiveness(state: PeerState): void {
  if (state.signalReadyTimer !== null) clearTimeout(state.signalReadyTimer);
  if (state.signalProbeTimer !== null) clearTimeout(state.signalProbeTimer);
  state.signalReadyTimer = null;
  state.signalProbeTimer = null;
}

function scheduleTurnRefresh(state: PeerState, delay = SIGNAL_TURN_REFRESH_INTERVAL_MS): void {
  state.turnRefreshDueAt = Date.now() + delay;
  armTurnRefresh(state, delay);
}

function armTurnRefresh(state: PeerState, delay: number): void {
  if (state.turnRefreshTimer !== null) clearTimeout(state.turnRefreshTimer);
  state.turnRefreshTimer = window.setTimeout(() => {
    state.turnRefreshTimer = null;
    if (!state.socket || state.socket.readyState !== WebSocket.OPEN)
      return armTurnRefresh(state, SIGNAL_TURN_REFRESH_INTERVAL_MS);
    try {
      sendSignal(state, { type: "turn-refresh", version: SIGNAL_PROTOCOL_VERSION, connectionId: null });
    } catch {
      armTurnRefresh(state, SIGNAL_TURN_REFRESH_INTERVAL_MS);
    }
  }, delay);
}

function disconnect(peerId: string, reason: DropReason = "this-side"): void {
  dropPreparedSignal(peerId);
  const state = peers.get(peerId);
  if (!state) return;
  if (state.pathId && LOSSES.has(reason)) {
    endConnection(state, reason);
    return;
  }
  state.closed = true;
  for (const child of [...state.clients.values()]) disconnect(child.id, reason);
  if (state.signalHost) {
    for (const [sessionId, child] of state.signalHost.clients) {
      if (child === state) state.signalHost.clients.delete(sessionId);
    }
  }
  if (state.reconnectTimer !== null) clearTimeout(state.reconnectTimer);
  if (state.turnRefreshTimer !== null) clearTimeout(state.turnRefreshTimer);
  clearSignalLiveness(state);
  disconnectPeerConnection(state);
  state.socket?.close(1000, "Peer stopped");
  peers.delete(peerId);
  if (state.signalHost) postDropped(peerId, reason);
}

function isConnectedAs(state: PeerState, connection: string | undefined): boolean {
  return connection === undefined || connection === state.connectedAs;
}

function releasePeer(peerId: string, pathId: string | undefined): void {
  const state = peers.get(peerId);
  if (!state?.pathId || state.pathId !== pathId) return;
  state.pathId = null;
  if (!state.peerConnection) disconnect(peerId, "no-path");
}

function endConnection(state: PeerState, reason: DropReason): void {
  if (!state.peerConnection) return;
  state.pathLost = false;
  closePeerConnection(state);
  post({ type: "peer-connection-closed", peerId: state.id, reason, ...recentStall() });
}

function disconnectPeerConnection(state: PeerState): void {
  const socket = (state.signalHost ?? state).socket;
  if (state.connectionId && socket?.readyState === WebSocket.OPEN) {
    const message: SignalClientMessage = {
      type: "disconnect",
      version: SIGNAL_PROTOCOL_VERSION,
      connectionId: state.connectionId,
    };
    socket.send(JSON.stringify(message));
  }
  closePeerConnection(state);
  state.connectionId = null;
}

function closePeerConnection(state: PeerState): void {
  endRepair(state);
  const egress = state.egress;
  state.egress = null;
  egress?.close();
  if (egress && !state.closed) post({ type: "egress-closed", peerId: state.id });
  state.peerConnection?.close();
  state.peerConnection = null;
  state.connectedAs = "";
  state.channels = {};
  state.inputReady = false;
  closeVideoTrack(state);
  for (const decoder of Object.values(state.payloadDecoders)) decoder?.reset();
  state.payloadDecoders = {};
}

function failSignalProtocol(state: PeerState): void {
  post({
    type: "peer-error",
    peerId: state.id,
    code: "protocol_error",
    message: sourceText("error.remote.signalFrameUnreadable"),
    terminal: true,
  });
  disconnect(state.id, "signal-protocol");
  postDropped(state.id, "signal-protocol");
}

function failPeer(state: PeerState): void {
  post({
    type: "peer-error",
    peerId: state.id,
    code: "webrtc_error",
    message: sourceText("error.remote.webRtcFailed"),
  });
}

function holdSignalAfterClose(code: number, refusal: string | null): void {
  if (code === 1008 && (refusal === null || refusal === "rate_limited")) signalRetryAt = Date.now() + 60_000;
}

function signalErrorCode(data: unknown): string | null {
  if (!isString(data)) return null;
  try {
    const message = decodeSignalServerMessage(JSON.parse(data));
    return message?.type === "error" ? message.code : null;
  } catch {
    return null;
  }
}

function requirePeer(peerId: string): PeerState {
  const state = peers.get(peerId);
  if (!state) throw new Error("The WebRTC peer does not exist.");
  return state;
}

function channelKind(label: string): DataChannelKind | null {
  if (label === TEAM_PROTOCOL_V2_CHANNELS.rpc) return "rpc";
  if (label === TEAM_PROTOCOL_V2_CHANNELS.events) return "events";
  if (label === TEAM_PROTOCOL_V2_CHANNELS.files) return "files";
  if (label === "codebot.remote-desktop.signal.v1") return "desktop";
  if (label === INPUT_CHANNEL_LABEL) return "input";
  return null;
}

function post(message: MainBridgeMessage): void {
  mainPort.postMessage(message);
}

function egressFrame(data: unknown): string | ArrayBuffer | null {
  return isString(data) || data instanceof ArrayBuffer ? data : null;
}
