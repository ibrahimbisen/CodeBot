import {
  REMOTE_VIDEO_LANE_LABEL,
  REMOTE_VIDEO_LANE_QUEUE_BYTES,
  REMOTE_VIDEO_LANE_REPAIR_LABEL,
  REMOTE_VIDEO_LANE_TICK_MS,
  RemoteVideoLaneReceiver,
  RemoteVideoLaneSender,
  remoteVideoLaneAckOfText,
  remoteVideoLaneAckText,
  remoteVideoLaneFrame,
} from "@codebot/team-client/remote-video-lane";

export { REMOTE_VIDEO_LANE_LABEL, REMOTE_VIDEO_LANE_REPAIR_LABEL };

const UNRELIABLE: RTCDataChannelInit = { ordered: false, maxRetransmits: 0 };

export interface VideoLane {
  channel: RTCDataChannel;
  repair: RTCDataChannel | null;
  setRepair(channel: RTCDataChannel): void;
  sender: RemoteVideoLaneSender | null;
  receiver: RemoteVideoLaneReceiver | null;
  close(): void;
}

export interface VideoLaneHooks {
  desktopText(text: string): void;
  desktopBinary(data: ArrayBuffer): void;
}

export function createVideoLaneChannels(connection: RTCPeerConnection): [RTCDataChannel, RTCDataChannel] {
  return [
    connection.createDataChannel(REMOTE_VIDEO_LANE_LABEL, UNRELIABLE),
    connection.createDataChannel(REMOTE_VIDEO_LANE_REPAIR_LABEL, UNRELIABLE),
  ];
}

export function openVideoLane(channel: RTCDataChannel, role: "host" | "client", hooks: VideoLaneHooks): VideoLane {
  channel.binaryType = "arraybuffer";
  const send = (packet: ArrayBuffer) => {
    if (channel.readyState !== "open") return;
    try {
      channel.send(packet);
    } catch {}
  };
  const now = () => performance.now();
  const repair = (packet: ArrayBuffer) => {
    const other = lane.repair;
    if (other?.readyState !== "open") return send(packet);
    try {
      other.send(packet);
    } catch {}
  };
  const sender =
    role === "host"
      ? new RemoteVideoLaneSender({ send, repair, now, ack: (ack) => hooks.desktopText(remoteVideoLaneAckText(ack)) })
      : null;
  const receiver =
    role === "client"
      ? new RemoteVideoLaneReceiver({
          send,
          now,
          deliver: (data) => {
            if (remoteVideoLaneFrame(data)) hooks.desktopBinary(data);
          },
        })
      : null;
  const receive = (event: MessageEvent) => {
    if (!(event.data instanceof ArrayBuffer)) return;
    sender?.receive(event.data);
    receiver?.receive(event.data);
  };
  channel.onmessage = receive;
  const timer = window.setInterval(() => {
    if (channel.readyState !== "open") return;
    sender?.tick();
    receiver?.tick();
  }, REMOTE_VIDEO_LANE_TICK_MS);
  const lane: VideoLane = {
    channel,
    repair: null,
    setRepair: (other) => {
      other.binaryType = "arraybuffer";
      other.onmessage = receive;
      lane.repair = other;
    },
    sender,
    receiver,
    close: () => {
      clearInterval(timer);
      channel.onmessage = null;
      if (lane.repair) lane.repair.onmessage = null;
    },
  };
  channel.onclose = () => lane.close();
  return lane;
}

export function sendVideoOnLane(lane: VideoLane | null, data: string | ArrayBuffer): boolean {
  if (!lane?.sender || typeof data === "string" || lane.channel.readyState !== "open") return false;
  if (!lane.sender.ready() || lane.channel.bufferedAmount > REMOTE_VIDEO_LANE_QUEUE_BYTES) return false;
  const frame = remoteVideoLaneFrame(data);
  if (!frame) return false;
  lane.sender.sendMessage(data, frame.key);
  return true;
}

export function ackOnVideoLane(lane: VideoLane | null, data: string | ArrayBuffer): void {
  if (!lane?.receiver || typeof data !== "string" || lane.channel.readyState !== "open") return;
  const ack = remoteVideoLaneAckOfText(data);
  if (ack) lane.receiver.ack(ack);
}
