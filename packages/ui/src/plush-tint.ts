import TintWorker from "./plush-tint.worker?worker";

// The patched plush library (patches/@norbert_bodziony%2Fbloub@0.7.0.patch) calls this hook to tint a body. The
// tint runs on 2 worker threads and a tint that nobody wants any more is skipped, so a fast row of colour presses
// does not queue up work for old colours. The finished picture is decoded here, so the first paint does not.
const WORKERS = 2;

interface Job {
  url: string;
  lut: Uint8ClampedArray;
  wanted: () => boolean;
  resolve: (url: string) => void;
  reject: (error: Error) => void;
}

type PlushTintHook = (url: string, lut: Uint8ClampedArray, wanted: () => boolean) => Promise<string>;

declare global {
  var __codebotPlushTint: PlushTintHook | undefined;
}

const queue: Job[] = [];
const idle: Worker[] = [];
const running = new Map<number, { worker: Worker; job: Job }>();
let started = false;
let nextId = 1;

function start(): void {
  started = true;
  for (let count = 0; count < WORKERS; count += 1) {
    const worker = new TintWorker();
    worker.onmessage = (event: MessageEvent<{ id: number; blob?: Blob; error?: string }>) => {
      const entry = running.get(event.data.id);
      if (!entry) return;
      running.delete(event.data.id);
      idle.push(entry.worker);
      if (event.data.blob) void finish(entry.job, event.data.blob);
      else entry.job.reject(new Error(event.data.error ?? "plush tint failed"));
      pump();
    };
    idle.push(worker);
  }
}

async function finish(job: Job, blob: Blob): Promise<void> {
  const url = URL.createObjectURL(blob);
  try {
    const image = new Image();
    image.src = url;
    await image.decode();
  } catch {
    // The picture still shows: the browser decodes it on its first paint instead.
  }
  job.resolve(url);
}

function pump(): void {
  for (;;) {
    const worker = idle.pop();
    if (!worker) return;
    let job = queue.shift();
    while (job && !job.wanted()) {
      job.reject(new Error("plush tint skipped"));
      job = queue.shift();
    }
    if (!job) {
      idle.push(worker);
      return;
    }
    const id = nextId++;
    running.set(id, { worker, job });
    worker.postMessage({ id, url: job.url, lut: job.lut });
  }
}

const tint: PlushTintHook = (url, lut, wanted) => {
  if (!started) start();
  return new Promise<string>((resolve, reject) => {
    queue.push({ url, lut, wanted, resolve, reject });
    pump();
  });
};

export function installPlushTint(): void {
  if (typeof Worker !== "function" || typeof OffscreenCanvas !== "function") return;
  globalThis.__codebotPlushTint ??= tint;
}

installPlushTint();
