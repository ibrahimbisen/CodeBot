import { isDynamicRecord, isNumber, isString } from "@codebot/contracts/runtime-values";
import {
  announceRemoteVideoTrack,
  announcesRemoteVideoTrack,
  REMOTE_VIDEO_TRACK_FEEDBACK_LABEL,
  remoteVideoFrameInfo,
  remoteVideoTrackOfferSdp,
} from "@codebot/team-client/remote-video-track";
import type { VideoWorkerCommand, VideoWorkerMessage } from "./team-webrtc-video-worker";

const STREAM_ACTIVE_MS = 3_000;
const CARRIER_PATIENCE_MS = 3_000;
const STATS_PATIENCE_MS = 1_000;
const MAX_BITRATE = 160_000_000;
const MAX_FEEDBACK_QUEUE_BYTES = 64 * 1024;
const MAX_ACK_CHARACTERS = 256;
const STREAM_ID = /^[A-Za-z0-9_-]{1,64}$/u;

type Role = "host" | "client";
type PageTrackGenerator = new (init: { kind: "video" }) => MediaStreamTrack & { writable: WritableStream<VideoFrame> };

declare global {
  var MediaStreamTrackGenerator: PageTrackGenerator | undefined;
}

export interface VideoTrackHooks {
  desktop(data: string | ArrayBuffer): void;
}

export const makeVideoTrackWorker = (): Worker =>
  new Worker(new URL("./team-webrtc-video-worker.ts", import.meta.url), { type: "module" });

export function supportsVideoTrack(): boolean {
  return typeof RTCRtpScriptTransform === "function" && typeof VideoFrame === "function";
}

export {
  announceRemoteVideoTrack,
  announcesRemoteVideoTrack,
  REMOTE_VIDEO_TRACK_FEEDBACK_LABEL,
  remoteVideoTrackOfferSdp as offerSdpForVideoTrack,
};

export class VideoTrackLink {
  readonly role: Role;
  private readonly worker: Worker;
  private readonly hooks: VideoTrackHooks;
  private feedback: RTCDataChannel | null = null;
  private reliable = 0;
  private ready = false;
  private closed = false;
  private kbps = 0;
  private full = false;
  private readonly streams = new Map<string, number>();
  private carrier: ((track: MediaStreamTrack | null) => void) | null = null;
  private generator: (MediaStreamTrack & { writable: WritableStream<VideoFrame> }) | null = null;
  private sendTrack: MediaStreamTrack | null = null;
  private statsWaiter: ((stats: VideoWorkerMessage) => void) | null = null;

  constructor(role: Role, hooks: VideoTrackHooks, worker: Worker = makeVideoTrackWorker()) {
    this.role = role;
    this.hooks = hooks;
    this.worker = worker;
    worker.onmessage = (event: MessageEvent<VideoWorkerMessage>) => this.receiveWorker(event.data);
    worker.onerror = () => this.fail();
  }

  startReliable(count: number): void {
    this.reliable = count;
    if (this.role === "client") this.tell({ type: "reliable", count });
  }

  send(data: string | ArrayBuffer): boolean {
    if (!this.ready || isString(data)) return false;
    const info = remoteVideoFrameInfo(data);
    if (!info) return false;
    const known = this.streams.has(info.streamId);
    const now = performance.now();
    this.streams.set(info.streamId, now);
    for (const [streamId, at] of this.streams) if (now - at > STREAM_ACTIVE_MS) this.streams.delete(streamId);
    if (!known) this.tellStream(info.streamId);
    this.tell({ type: "send", data, after: this.reliable }, [data]);
    return true;
  }

  sendAck(data: string | ArrayBuffer): void {
    if (!isString(data) || data.length > MAX_ACK_CHARACTERS || this.feedback?.readyState !== "open") return;
    if (!ackText(data) || this.feedback.bufferedAmount > MAX_FEEDBACK_QUEUE_BYTES) return;
    this.feedback.send(data);
  }

  bindFeedback(channel: RTCDataChannel): void {
    this.feedback = channel;
    channel.binaryType = "arraybuffer";
    channel.onmessage = (event: MessageEvent<unknown>) => {
      if (this.role !== "host" || this.closed) return;
      if (event.data instanceof ArrayBuffer) this.tell({ type: "feedback", data: event.data }, [event.data]);
      else if (isString(event.data) && event.data.length <= MAX_ACK_CHARACTERS && ackText(event.data))
        this.hooks.desktop(event.data);
    };
  }

  offer(connection: RTCPeerConnection): void {
    this.bindFeedback(
      connection.createDataChannel(REMOTE_VIDEO_TRACK_FEEDBACK_LABEL, { ordered: false, maxRetransmits: 0 }),
    );
    const transceiver = connection.addTransceiver("video", { direction: "recvonly" });
    const codecs = RTCRtpReceiver.getCapabilities("video")?.codecs ?? [];
    transceiver.setCodecPreferences(codecs.filter((codec) => /^video\/(vp8|rtx)$/iu.test(codec.mimeType)));
    this.transform(transceiver.receiver);
  }

  async answer(connection: RTCPeerConnection): Promise<void> {
    const transceiver = connection.getTransceivers().find((item) => item.receiver.track.kind === "video");
    if (!transceiver || transceiver.sender.track || this.closed) return;
    const track = await this.openCarrier();
    if (!track || this.closed) return;
    transceiver.direction = "sendonly";
    await transceiver.sender.replaceTrack(track);
    this.transform(transceiver.sender);
  }

  async raiseLimit(connection: RTCPeerConnection): Promise<void> {
    const sender = connection.getSenders().find((item) => item.track?.kind === "video");
    if (!sender) return;
    const parameters = sender.getParameters();
    if (parameters.encodings.length === 0) return;
    for (const encoding of parameters.encodings) {
      encoding.maxBitrate = MAX_BITRATE;
      encoding.priority = "high";
      encoding.networkPriority = "high";
    }
    await sender.setParameters(parameters);
  }

  stats(): Promise<VideoWorkerMessage | null> {
    return new Promise((resolve) => {
      this.statsWaiter = resolve;
      window.setTimeout(() => resolve(null), STATS_PATIENCE_MS);
      this.tell({ type: "stats" });
    });
  }

  close(): void {
    this.closed = true;
    this.ready = false;
    this.carrier?.(null);
    this.sendTrack?.stop();
    this.worker.terminate();
  }

  private transform(end: RTCRtpSender | RTCRtpReceiver): void {
    end.transform = new RTCRtpScriptTransform(this.worker, { role: this.role });
  }

  private openCarrier(): Promise<MediaStreamTrack | null> {
    return new Promise((resolve) => {
      const timer = window.setTimeout(() => this.carrier?.(null), CARRIER_PATIENCE_MS);
      this.carrier = (track) => {
        clearTimeout(timer);
        this.carrier = null;
        this.sendTrack = track;
        resolve(track);
      };
      if (globalThis.MediaStreamTrackGenerator) {
        this.generator = new globalThis.MediaStreamTrackGenerator({ kind: "video" });
        const { writable } = this.generator;
        this.tell({ type: "carrier", writable }, [writable]);
      } else this.tell({ type: "carrier" });
    });
  }

  private receiveWorker(message: VideoWorkerMessage): void {
    if (this.closed) return;
    if (message.type === "deliver") this.hooks.desktop(message.data);
    else if (message.type === "feedback") {
      if (this.feedback?.readyState === "open" && this.feedback.bufferedAmount <= MAX_FEEDBACK_QUEUE_BYTES)
        this.feedback.send(message.data);
    } else if (message.type === "rate") {
      this.kbps = message.kbps;
      this.tellStreams();
    } else if (message.type === "full") {
      this.full = message.full;
      this.tellStreams();
    } else if (message.type === "restart") {
      for (const streamId of this.streams.keys()) this.tellGateway(streamId, { type: "keyframe" });
    } else if (message.type === "ready") this.setReady(message.ready);
    else if (message.type === "track") this.carrier?.(message.track ?? this.generator);
    else if (message.type === "failed") this.fail();
    else if (message.type === "stats") this.statsWaiter?.(message);
  }

  private setReady(ready: boolean): void {
    this.ready = ready;
    this.full = false;
    if (ready) return;
    for (const streamId of this.streams.keys()) {
      this.tellGateway(streamId, { type: "lane", lane: "reliable" });
      this.tellGateway(streamId, { type: "keyframe" });
    }
    this.streams.clear();
  }

  private fail(): void {
    this.carrier?.(null);
    if (this.ready) this.setReady(false);
  }

  private tellStreams(): void {
    for (const streamId of this.streams.keys()) this.tellStream(streamId);
  }

  private tellStream(streamId: string): void {
    this.tellGateway(streamId, {
      type: "lane",
      lane: "track",
      kbps: Math.round(this.kbps / Math.max(1, this.streams.size)),
      full: this.full,
    });
  }

  private tellGateway(streamId: string, message: Record<string, string | number | boolean>): void {
    this.hooks.desktop(JSON.stringify({ type: "text", streamId, data: JSON.stringify(message) }));
  }

  private tell(command: VideoWorkerCommand, transfer: Transferable[] = []): void {
    if (!this.closed) this.worker.postMessage(command, transfer);
  }
}

function ackText(text: string): boolean {
  try {
    const message = JSON.parse(text);
    if (!isDynamicRecord(message) || message.type !== "text" || !isString(message.streamId)) return false;
    if (!STREAM_ID.test(message.streamId) || !isString(message.data)) return false;
    const ack = JSON.parse(message.data);
    return isDynamicRecord(ack) && ack.type === "ack" && isNumber(ack.sequence);
  } catch {
    return false;
  }
}
