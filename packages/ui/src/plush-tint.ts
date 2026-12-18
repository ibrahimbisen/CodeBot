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
let broken = false;
let nextId = 1;

// Fallback: tint on the main thread (the old way of the plush library). It runs when the workers cannot start or
// fail, so a character never stays without its colour.
async function tintOnMainThread(url: string, lut: Uint8ClampedArray): Promise<string> {
  const image = new Image();
  image.crossOrigin = "anonymous";
  image.src = url;
  await image.decode();
  const canvas = document.createElement("canvas");
  canvas.width = image.naturalWidth;
  canvas.height = image.naturalHeight;
  const context = canvas.getContext("2d", { willReadFrequently: true });
  if (!context) throw new Error("plush tint: no 2d context");
  context.drawImage(image, 0, 0);
  const picture = context.getImageData(0, 0, canvas.width, canvas.height);
  const data = picture.data;
  for (let index = 0; index < data.length; index += 4) {
    const at = (data[index] ?? 0) * 3;
    data[index] = lut[at] ?? 0;
    data[index + 1] = lut[at + 1] ?? 0;
    data[index + 2] = lut[at + 2] ?? 0;
  }
  context.putImageData(picture, 0, 0);
  const blob = await new Promise<Blob | null>((done) => canvas.toBlob(done, "image/webp", 0.92));
  if (!blob) throw new Error("plush tint: no picture");
  return URL.createObjectURL(blob);
}

function fallBack(job: Job): void {
  if (!job.wanted()) {
    job.reject(new Error("plush tint skipped"));
    return;
  }
  tintOnMainThread(job.url, job.lut).then(job.resolve, job.reject);
}

// A worker that cannot start, or that raises an error event (for example a blocked script): stop all workers and
// give every waiting and running job to the main thread. Later tints go to the main thread at once.
function breakWorkers(): void {
  if (broken) return;
  broken = true;
  for (const worker of idle.splice(0)) worker.terminate();
  const jobs = [...running.values()];
  running.clear();
  for (const entry of jobs) {
    entry.worker.terminate();
    fallBack(entry.job);
  }
  for (const job of queue.splice(0)) fallBack(job);
}

function start(): void {
  started = true;
  try {
    for (let count = 0; count < WORKERS; count += 1) startWorker();
  } catch {
    breakWorkers();
  }
}

function startWorker(): void {
  const worker = new TintWorker();
  worker.onerror = () => breakWorkers();
  worker.onmessageerror = () => breakWorkers();
  worker.onmessage = (event: MessageEvent<{ id: number; blob?: Blob; error?: string }>) => {
    const entry = running.get(event.data.id);
    if (!entry) return;
    running.delete(event.data.id);
    idle.push(entry.worker);
    if (event.data.blob) void finish(entry.job, event.data.blob);
    else fallBack(entry.job);
    pump();
  };
  idle.push(worker);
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
    const job = { url, lut, wanted, resolve, reject };
    if (broken) {
      fallBack(job);
      return;
    }
    queue.push(job);
    pump();
  });
};

export function installPlushTint(): void {
  if (typeof Worker !== "function" || typeof OffscreenCanvas !== "function") return;
  globalThis.__codebotPlushTint ??= tint;
}

installPlushTint();
