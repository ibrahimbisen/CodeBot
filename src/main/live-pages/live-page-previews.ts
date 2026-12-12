import type {
  LivePagePreview,
  LivePagePreviewInput,
  LivePagePreviewProblem,
  LivePagesList,
} from "@codebot/contracts/ipc";
import { createCodeBotLogger } from "@codebot/logging";
import { Effect, Semaphore } from "effect";
import type { CloudSyncService } from "../cloud-sync-service";
import type { CloudSyncRecord } from "../cloud-sync-store";
import { decodeLiveText, emptyStorage, isLiveDoc, isLiveHtml, parseLiveApp } from "./live-app-file";
import { liveDocExcerpt } from "./live-doc-excerpt";
import type { LivePagePreviewCache, LivePagePreviewKey } from "./live-page-preview-cache";
import type { LivePagePreviewFailed, LivePagePreviewRenderer } from "./live-page-preview-renderer";
import type { LivePagesDav, LivePagesError } from "./live-page-types";

const logger = createCodeBotLogger("live-page-previews");
const MAX_PAGE_BYTES = 8 * 1024 * 1024;
const MAX_REFUSED = 500;
const OFFLINE_PAUSE_MS = 15_000;
const FAILED_PAUSE_MS = 10 * 60_000;
const NONE: LivePagePreview = { kind: "none" };
const SIGNED_OUT = unavailable("signed-out");

interface Refusal {
  preview: LivePagePreview;
  until: number;
}

function unavailable(reason: LivePagePreviewProblem): LivePagePreview {
  return { kind: "unavailable", reason };
}

function problemOf(error: LivePagesError | LivePagePreviewFailed): LivePagePreviewProblem {
  if (error._tag === "LivePagePreviewFailed") return "failed";
  switch (error.reason) {
    case "signed-out":
    case "unauthorized":
      return "signed-out";
    case "forbidden":
    case "not-found":
      return "missing";
    case "too-large":
      return "too-large";
    case "unreachable":
      return "offline";
    default:
      return "failed";
  }
}

export interface LivePagePreviewsOptions {
  dav: Pick<LivePagesDav, "get">;
  renderer: Pick<LivePagePreviewRenderer, "draw" | "cancel">;
  cache: LivePagePreviewCache;
  cloudSync: Pick<CloudSyncService, "record" | "onBeforeSignOut" | "onChanged">;
}

interface Request {
  key: LivePagePreviewKey;
  path: string;
  record: CloudSyncRecord;
  epoch: number;
}

function accountOf({ serverUrl, userId }: CloudSyncRecord): string {
  return JSON.stringify([serverUrl, userId]);
}

function refusedKey({ account, file, version }: LivePagePreviewKey): string {
  return JSON.stringify([account, file, version]);
}

export class LivePagePreviews {
  readonly #options: LivePagePreviewsOptions;
  readonly #lock = Semaphore.makeUnsafe(1);
  readonly #refused = new Map<string, Refusal>();
  readonly #stopWatching: (() => void)[];
  #offlineUntil = 0;
  #disposed = false;

  constructor(options: LivePagePreviewsOptions) {
    this.#options = options;
    this.#stopWatching = [
      options.cloudSync.onBeforeSignOut(() => this.#forget()),
      options.cloudSync.onChanged(({ state }) => {
        if (state === "signed-out") Effect.runFork(this.#forget());
      }),
    ];
    if (options.cloudSync.record() === null) Effect.runFork(this.#forget());
  }

  readonly preview = Effect.fn("LivePages.preview")(function* (
    this: LivePagePreviews,
    { path, fileId, version }: LivePagePreviewInput,
  ): Effect.fn.Return<LivePagePreview> {
    const record = this.#options.cloudSync.record();
    if (!record || this.#disposed) return SIGNED_OUT;
    const key = { account: accountOf(record), file: fileId || path, version };
    const request = { key, path, record, epoch: this.#options.cache.epoch() };
    const cached = yield* this.#options.cache.read(key);
    if (!this.#isCurrent(request)) return SIGNED_OUT;
    return cached ?? (yield* this.#lock.withPermit(this.#create(request)));
  }).bind(this);

  listed({ pages, complete }: LivePagesList): void {
    const record = this.#options.cloudSync.record();
    this.#offlineUntil = 0;
    if (!record || !complete || this.#disposed) return;
    const files = pages.map(({ fileId, path }) => fileId || path);
    Effect.runFork(this.#options.cache.retain(accountOf(record), files, this.#options.cache.epoch()));
  }

  async dispose(): Promise<void> {
    this.#disposed = true;
    for (const stop of this.#stopWatching) stop();
    this.#options.renderer.cancel();
  }

  #isCurrent({ record, epoch }: Request): boolean {
    return !this.#disposed && this.#options.cloudSync.record() === record && this.#options.cache.epoch() === epoch;
  }

  #create(request: Request): Effect.Effect<LivePagePreview> {
    return Effect.gen({ self: this }, function* () {
      const { key, path, epoch } = request;
      if (!this.#isCurrent(request)) return SIGNED_OUT;
      const refused = this.#refusal(key);
      if (refused) return refused;
      const cached = yield* this.#options.cache.read(key);
      if (cached) return cached;
      if (Date.now() < this.#offlineUntil) return unavailable("offline");
      const file = yield* this.#options.dav.get(path, MAX_PAGE_BYTES);
      if (!this.#isCurrent(request)) return SIGNED_OUT;
      const preview = yield* this.#draw(decodeLiveText(file.bytes));
      if (!this.#isCurrent(request)) return SIGNED_OUT;
      if (preview.kind === "none") this.#refuse(key, preview, Number.POSITIVE_INFINITY);
      else yield* this.#options.cache.write(key, preview, epoch);
      return preview;
    }).pipe(
      Effect.catch((error) =>
        Effect.sync(() => {
          if (!this.#isCurrent(request)) return SIGNED_OUT;
          return this.#note(request, error);
        }),
      ),
    );
  }

  #draw(text: string): Effect.Effect<LivePagePreview, LivePagePreviewFailed> {
    return Effect.gen({ self: this }, function* () {
      const parsed = parseLiveApp(text);
      const contents =
        parsed.kind === "page" && isLiveHtml(text)
          ? ({ kind: "app", html: text, storage: emptyStorage() } as const)
          : parsed;
      if (contents.kind === "app") {
        const url = yield* this.#options.renderer.draw(contents.html, contents.storage);
        return url === null ? NONE : ({ kind: "image", url } as const);
      }
      const lines = contents.kind === "page" && isLiveDoc(text) ? liveDocExcerpt(text) : [];
      return lines.length === 0 ? NONE : ({ kind: "text", lines } as const);
    });
  }

  #note({ key }: Request, error: LivePagesError | LivePagePreviewFailed): LivePagePreview {
    const reason = problemOf(error);
    const preview = unavailable(reason);
    if (reason === "offline") this.#offlineUntil = Date.now() + OFFLINE_PAUSE_MS;
    if (reason === "failed") this.#refuse(key, preview, Date.now() + FAILED_PAUSE_MS);
    if (reason === "too-large") this.#refuse(key, preview, Number.POSITIVE_INFINITY);
    logger.info("A live page preview is not available.", { reason: error.reason });
    return preview;
  }

  #refusal(key: LivePagePreviewKey): LivePagePreview | null {
    const refusal = this.#refused.get(refusedKey(key));
    return refusal && Date.now() < refusal.until ? refusal.preview : null;
  }

  #refuse(key: LivePagePreviewKey, preview: LivePagePreview, until: number): void {
    if (this.#refused.size >= MAX_REFUSED) this.#refused.clear();
    this.#refused.set(refusedKey(key), { preview, until });
  }

  #forget(): Effect.Effect<void> {
    return Effect.suspend(() => {
      this.#refused.clear();
      const cleared = this.#options.cache.clear();
      this.#options.renderer.cancel();
      return cleared;
    });
  }
}
