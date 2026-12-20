import {
  packRemoteVideoTrackFrame,
  REMOTE_VIDEO_TRACK_TICK_MS,
  RemoteVideoTrackReceiver,
  RemoteVideoTrackSender,
  unpackRemoteVideoTrackFrame,
} from "@codebot/team-client/remote-video-track";

export type VideoWorkerCommand =
  | { type: "carrier"; writable?: WritableStream<VideoFrame> }
  | { type: "send"; data: ArrayBuffer; after: number }
  | { type: "feedback"; data: ArrayBuffer }
  | { type: "reliable"; count: number }
  | { type: "stats" };

export type VideoWorkerMessage =
  | { type: "track"; track: MediaStreamTrack | null }
  | { type: "failed" }
  | { type: "ready"; ready: boolean }
  | { type: "rate"; kbps: number }
  | { type: "full"; full: boolean }
  | { type: "restart" }
  | { type: "deliver"; data: ArrayBuffer }
  | { type: "feedback"; data: ArrayBuffer }
  | { type: "stats"; sender: object; receiver: object };

interface EncodedFrame {
  data: ArrayBuffer;
}

interface TransformEvent {
  transformer: {
    readable: ReadableStream<EncodedFrame>;
    writable: WritableStream<EncodedFrame>;
    options: { role: "host" | "client" };
    generateKeyFrame?: () => Promise<unknown>;
  };
}

interface TrackGenerator {
  track: MediaStreamTrack;
  writable: WritableStream<VideoFrame>;
}

declare global {
  var VideoTrackGenerator: (new () => TrackGenerator) | undefined;
  var onrtctransform: ((event: TransformEvent) => void) | null;
}

const CARRIER_SIZE = 16;
const CARRIER_PIXELS = new Uint8Array((CARRIER_SIZE * CARRIER_SIZE * 3) / 2).fill(128);

const tell = (message: VideoWorkerMessage, transfer: Transferable[] = []) =>
  globalThis.postMessage(message, { transfer });
const now = () => performance.now();
let carrier: WritableStreamDefaultWriter<VideoFrame> | null = null;
let carrierTime = 0;
let renewCarrier: (() => void) | null = null;

function poke(): void {
  if (!carrier) return;
  carrierTime = Math.max(carrierTime + 1_000, Math.round(now() * 1_000));
  const frame = new VideoFrame(CARRIER_PIXELS, {
    format: "I420",
    codedWidth: CARRIER_SIZE,
    codedHeight: CARRIER_SIZE,
    timestamp: carrierTime,
  });
  carrier.write(frame).catch(() => frame.close());
}

const sender = new RemoteVideoTrackSender({
  now,
  poke,
  rate: (kbps) => tell({ type: "rate", kbps }),
  ready: (ready) => tell({ type: "ready", ready }),
  full: (full) => tell({ type: "full", full }),
  restart: () => {
    renewCarrier?.();
    tell({ type: "restart" });
  },
});

const receiver = new RemoteVideoTrackReceiver({
  now,
  deliver: (data) => tell({ type: "deliver", data }, [data]),
  feedback: (data) => tell({ type: "feedback", data }, [data]),
});

function openCarrier(given: WritableStream<VideoFrame> | undefined): void {
  if (given) {
    carrier = given.getWriter();
    tell({ type: "track", track: null });
    return;
  }
  if (!globalThis.VideoTrackGenerator) {
    tell({ type: "failed" });
    return;
  }
  const generator = new globalThis.VideoTrackGenerator();
  carrier = generator.writable.getWriter();
  tell({ type: "track", track: generator.track }, [generator.track]);
}

globalThis.onmessage = ({ data: command }: MessageEvent<VideoWorkerCommand>) => {
  if (command.type === "send") sender.push(command.data, command.after);
  else if (command.type === "feedback") sender.feedback(command.data);
  else if (command.type === "reliable") receiver.reliableCount(command.count);
  else if (command.type === "stats") tell({ type: "stats", sender: sender.stats, receiver: receiver.stats });
  else
    try {
      openCarrier(command.writable);
    } catch {
      tell({ type: "failed" });
    }
};

function carry(frame: EncodedFrame, output: TransformStreamDefaultController<EncodedFrame>): void {
  frame.data = packRemoteVideoTrackFrame(new Uint8Array(frame.data), sender.take());
  output.enqueue(frame);
  if (sender.wantsMore()) poke();
}

function unload(frame: EncodedFrame, output: TransformStreamDefaultController<EncodedFrame>): void {
  const content = unpackRemoteVideoTrackFrame(frame.data);
  if (content) {
    receiver.receive(content.chunks);
    frame.data = content.carrier;
  }
  output.enqueue(frame);
}

globalThis.onrtctransform = ({ transformer }) => {
  const host = transformer.options.role === "host";
  if (host) renewCarrier = () => void transformer.generateKeyFrame?.().catch(() => undefined);
  setInterval(() => (host ? sender.tick() : receiver.tick()), REMOTE_VIDEO_TRACK_TICK_MS);
  transformer.readable
    .pipeThrough(new TransformStream<EncodedFrame, EncodedFrame>({ transform: host ? carry : unload }))
    .pipeTo(transformer.writable)
    .catch(() => tell({ type: "failed" }));
};
