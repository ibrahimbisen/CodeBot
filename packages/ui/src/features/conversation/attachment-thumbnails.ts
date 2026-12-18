// Small thumbnails of pasted pictures for the composer row. A Retina screenshot is 3000 px wide or more, so an <img>
// that shows it in a 56 px chip made the web view decode the full picture on the main thread, once for the pending
// chip and once for the attachment. A thumbnail is made once per file, off the main thread (`createImageBitmap` with
// a resize), at most `THUMBNAIL_CONCURRENCY` at a time. The viewer still opens the full picture.

import { createSignal } from "solid-js";

/** The width of a thumbnail in pixels: 3 times the chip, for a sharp picture on a Retina screen. */
export const THUMBNAIL_WIDTH = 192;
const THUMBNAIL_CONCURRENCY = 2;
/** Thumbnails kept at the same time; the oldest object URL is released first. */
const THUMBNAIL_LIMIT = 96;

const jobs = new WeakMap<Blob, Promise<string | null>>();
const queue: Array<() => void> = [];
let running = 0;

function schedule<T>(job: () => Promise<T>): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const start = () => {
      running += 1;
      job()
        .then(resolve, reject)
        .finally(() => {
          running -= 1;
          queue.shift()?.();
        });
    };
    if (running < THUMBNAIL_CONCURRENCY) start();
    else queue.push(start);
  });
}

async function render(file: Blob): Promise<string | null> {
  if (typeof createImageBitmap !== "function" || typeof OffscreenCanvas !== "function") return null;
  const bitmap = await createImageBitmap(file, { resizeWidth: THUMBNAIL_WIDTH, resizeQuality: "medium" });
  try {
    const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
    const context = canvas.getContext("2d");
    if (!context) return null;
    context.drawImage(bitmap, 0, 0);
    return URL.createObjectURL(await canvas.convertToBlob({ type: "image/png" }));
  } finally {
    bitmap.close();
  }
}

/** The object URL of a small picture of `file`, made once; `null` when the file cannot be decoded here. */
export function thumbnailOf(file: Blob): Promise<string | null> {
  const known = jobs.get(file);
  if (known) return known;
  const job = schedule(() => render(file)).catch(() => null);
  jobs.set(file, job);
  return job;
}

/** "" in the map: the thumbnail is being made. Absent: there is none, so show the full picture. */
const [thumbnails, setThumbnails] = createSignal<Readonly<Record<string, string>>>({});
const order: string[] = [];
const waiting = new Map<string, Promise<string | null>>();

/** The thumbnail URL of a draft attachment: `undefined` when none exists, "" while it is made. Reactive. */
export function attachmentThumbnail(id: string): string | undefined {
  return thumbnails()[id];
}

/** The job of a thumbnail that is being made, for code that is not reactive (the chip in the text). */
export function thumbnailJob(id: string): Promise<string | null> | undefined {
  return waiting.get(id);
}

/** Links the thumbnail of each file to its attachment id. One state update when it starts, one when all are ready. */
export function registerThumbnails(entries: ReadonlyArray<readonly [id: string, file: Blob]>): void {
  if (entries.length === 0) return;
  const released: string[] = [];
  for (const [id, file] of entries) {
    order.push(id);
    waiting.set(id, thumbnailOf(file));
  }
  while (order.length > THUMBNAIL_LIMIT) {
    const old = order.shift();
    if (old !== undefined) {
      released.push(old);
      waiting.delete(old);
    }
  }
  const drop = (map: Record<string, string>) => {
    for (const id of released) {
      const url = map[id];
      if (url) URL.revokeObjectURL(url);
      delete map[id];
    }
  };
  setThumbnails((current) => {
    const next = { ...current, ...Object.fromEntries(entries.map(([id]) => [id, ""])) };
    drop(next);
    return next;
  });
  void Promise.all(entries.map(async ([id]) => [id, await (waiting.get(id) ?? Promise.resolve(null))] as const)).then(
    (ready) => {
      setThumbnails((current) => {
        const next = { ...current };
        for (const [id, url] of ready) {
          if (!(id in next)) continue;
          if (url) next[id] = url;
          else delete next[id];
        }
        return next;
      });
    },
  );
}
