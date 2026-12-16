import { LIVE_PAGE_FOLDERS_MAX_BYTES, type LivePage, type LivePagePhase } from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { Effect } from "effect";
import { type CloudSyncFetch, cloudSyncAuthorization } from "../cloud-sync-login";
import type { CloudSyncRecord } from "../cloud-sync-store";
import { DAV_NAMESPACE, type DavEntry, OWNCLOUD_NAMESPACE, parseMultistatus } from "./dav-multistatus";
import { type LiveFile, type LiveFileHead, type LivePagesDav, LivePagesError } from "./live-page-types";

const CLIENT_NAME = "CodeBot";
const HEAD_TIMEOUT_MS = 15_000;
const REQUEST_TIMEOUT_MS = 30_000;
const REFUSED_RETRY_MS = 5 * 60_000;
const MAX_FILE_BYTES = 64 * 1024 * 1024;
const MAX_HEAD_BYTES = 256 * 1024;
const LIVE_PAGE_FOLDERS_PATH = "/.codebot-live-page-folders.json";
const MAX_SEARCH_BYTES = 32 * 1024 * 1024;
const SEARCH_PAGE_SIZE = 500;
const MAX_SEARCH_PAGES = 40;
const EXTENSION = ".live";
const LONE_SURROGATE = /\p{Surrogate}/u;

type Reason = LivePagesError["reason"];

interface DavAnswer {
  headers: Headers;
  bytes: Uint8Array;
}

interface DavRequest {
  method: string;
  path: string;
  headers?: Record<string, string>;
  body?: Uint8Array;
  accept: readonly number[];
  timeoutMs: number;
  maxBytes: number;
}

interface SearchPage {
  entries: DavEntry[];
  bytes: number;
}

export interface LivePagesDavOptions {
  fetch: CloudSyncFetch;
  record: () => CloudSyncRecord | null;
  onUnauthorized: () => void;
}

const PROPFIND_BODY = new TextEncoder().encode(
  '<?xml version="1.0" encoding="UTF-8"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop>' +
    "<d:getetag/><d:resourcetype/><oc:permissions/></d:prop></d:propfind>",
);

export function livePhaseOfFailure(reason: Reason, unsaved: boolean): LivePagePhase {
  switch (reason) {
    case "signed-out":
    case "unauthorized":
      return "signed-out";
    case "forbidden":
      return "read-only";
    case "not-found":
      return "missing";
    case "too-large":
      return "too-large";
    default:
      return unsaved ? "offline-changes" : "offline";
  }
}

function failure(reason: Reason, cause: Error): LivePagesError {
  return new LivePagesError({ reason, cause });
}

function unreachable(): LivePagesError {
  return failure("unreachable", new Error(sourceText("error.cloudSync.unreachable")));
}

function unexpected(): LivePagesError {
  return failure("unexpected", new Error(sourceText("error.cloudSync.unexpectedAnswer")));
}

function statusFailure(status: number): LivePagesError {
  return failure(statusReason(status), new Error(`HTTP ${status}`));
}

function statusReason(status: number): Reason {
  switch (status) {
    case 401:
      return "unauthorized";
    case 403:
      return "forbidden";
    case 404:
      return "not-found";
    case 412:
      return "precondition";
    case 413:
      return "too-large";
    case 423:
    case 429:
    case 502:
    case 503:
    case 504:
      return "unreachable";
    default:
      return "unexpected";
  }
}

function isPlainSegment(segment: string): boolean {
  return (
    segment !== "" &&
    segment !== "." &&
    segment !== ".." &&
    !segment.includes("/") &&
    !segment.includes("\0") &&
    !LONE_SURROGATE.test(segment)
  );
}

function isLivePath(path: string): boolean {
  return (
    path.startsWith("/") &&
    path.slice(1).split("/").every(isPlainSegment) &&
    path.toLowerCase().endsWith(EXTENSION) &&
    !path.toLowerCase().endsWith(`/${EXTENSION}`)
  );
}

function encodeSegment(segment: string): string {
  return encodeURIComponent(segment).replace(
    /[!'()*]/gu,
    (character) => `%${character.charCodeAt(0).toString(16).toUpperCase()}`,
  );
}

function filePath(record: CloudSyncRecord, path: string): string {
  return ["/remote.php/dav/files", encodeSegment(record.userId), ...path.slice(1).split("/").map(encodeSegment)].join(
    "/",
  );
}

function normalizeEtag(value: string | null): string {
  const etag = (value ?? "")
    .trim()
    .replace(/^W\//u, "")
    .replace(/^"+|"+$/gu, "");
  return /^[\x21\x23-\x7e]*$/u.test(etag) ? etag : "";
}

function etagOf(headers: Headers): string {
  return normalizeEtag(headers.get("OC-ETag") ?? headers.get("ETag"));
}

function canWrite(entry: DavEntry): boolean {
  const permissions = entry.prop(OWNCLOUD_NAMESPACE, "permissions");
  return permissions === "" || permissions.includes("W");
}

function sameAccount(left: CloudSyncRecord, right: CloudSyncRecord): boolean {
  return (
    left.serverUrl === right.serverUrl && left.loginName === right.loginName && left.appPassword === right.appPassword
  );
}

async function discardBody(response: Response): Promise<void> {
  await response.body?.cancel().catch(() => undefined);
}

async function readBody(response: Response, maxBytes: number): Promise<Uint8Array> {
  const declared = response.headers.get("Content-Length");
  const expected = declared === null || response.headers.get("Content-Encoding") ? null : Number(declared);
  if (expected !== null && expected > maxBytes) {
    await discardBody(response);
    throw failure("too-large", new Error("The server answer is too large."));
  }
  const chunks: Uint8Array[] = [];
  let total = 0;
  if (response.body) {
    const reader = response.body.getReader();
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      total += value.byteLength;
      if (total > maxBytes) {
        await reader.cancel().catch(() => undefined);
        throw failure("too-large", new Error("The server answer is too large."));
      }
      chunks.push(value);
    }
  }
  if (expected !== null && total !== expected) throw unreachable();
  return new Uint8Array(Buffer.concat(chunks, total));
}

function xmlText(value: string): string {
  return value.replace(/&/gu, "&amp;").replace(/</gu, "&lt;").replace(/>/gu, "&gt;");
}

function searchBody(userId: string, first: number): Uint8Array {
  return new TextEncoder().encode(
    '<?xml version="1.0" encoding="UTF-8"?><d:searchrequest xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" ' +
      'xmlns:s="https://github.com/icewind1991/SearchDAV/ns"><d:basicsearch><d:select><d:prop><oc:fileid/>' +
      "<d:getlastmodified/><d:getetag/><oc:owner-id/><oc:owner-display-name/><oc:permissions/><d:resourcetype/></d:prop></d:select>" +
      `<d:from><d:scope><d:href>/files/${xmlText(userId)}</d:href><d:depth>infinity</d:depth></d:scope></d:from>` +
      `<d:where><d:like><d:prop><d:displayname/></d:prop><d:literal>%${EXTENSION}</d:literal></d:like></d:where>` +
      "<d:orderby><d:order><d:prop><d:displayname/></d:prop><d:ascending/></d:order>" +
      "<d:order><d:prop><d:getlastmodified/></d:prop><d:ascending/></d:order></d:orderby>" +
      `<d:limit><d:nresults>${SEARCH_PAGE_SIZE}</d:nresults><s:firstresult>${first}</s:firstresult></d:limit>` +
      "</d:basicsearch></d:searchrequest>",
  );
}

function pathOfHref(record: CloudSyncRecord, href: string): string | null {
  try {
    const base = new URL(record.serverUrl);
    const root = `${base.pathname.replace(/\/+$/u, "")}/remote.php/dav/files/`;
    const pathname = /^https?:\/\//iu.test(href) ? new URL(href).pathname : href;
    const decodedRoot = root.split("/").map(decodeURIComponent);
    const segments = pathname.split("/").map(decodeURIComponent);
    const owner = decodedRoot.length - 1;
    if (decodedRoot.slice(0, owner).some((segment, index) => segments[index] !== segment)) return null;
    if (segments[owner] !== record.userId) return null;
    const path = segments.slice(owner + 1);
    return path.length > 0 && path.every(isPlainSegment) ? `/${path.join("/")}` : null;
  } catch {
    return null;
  }
}

function livePageOf(record: CloudSyncRecord, entry: DavEntry): LivePage | null {
  const listed = !entry.collection && (entry.status === null || entry.status < 400);
  const path = listed ? pathOfHref(record, entry.href) : null;
  if (path === null || !isLivePath(path)) return null;
  const ownerId = entry.prop(OWNCLOUD_NAMESPACE, "owner-id");
  const modifiedAt = Date.parse(entry.prop(DAV_NAMESPACE, "getlastmodified"));
  return {
    path,
    fileId: entry.prop(OWNCLOUD_NAMESPACE, "fileid"),
    name: path.slice(path.lastIndexOf("/") + 1, -EXTENSION.length),
    ownerId,
    ownerName: entry.prop(OWNCLOUD_NAMESPACE, "owner-display-name"),
    mine: ownerId === "" || ownerId.toLowerCase() === record.userId.toLowerCase(),
    canEdit: canWrite(entry),
    modifiedAt: Number.isFinite(modifiedAt) ? modifiedAt : 0,
    version:
      normalizeEtag(entry.prop(DAV_NAMESPACE, "getetag")) || `time-${Number.isFinite(modifiedAt) ? modifiedAt : 0}`,
  };
}

const parseEntries = (bytes: Uint8Array): Effect.Effect<DavEntry[], LivePagesError> =>
  Effect.try({ try: () => parseMultistatus(bytes), catch: unexpected });

const requireLivePath = (path: string): Effect.Effect<void, LivePagesError> =>
  isLivePath(path) ? Effect.void : Effect.fail(failure("unexpected", new Error("The path is not a live page.")));

class LivePagesDavClient implements LivePagesDav {
  readonly #options: LivePagesDavOptions;
  #refused: { record: CloudSyncRecord; at: number } | null = null;

  constructor(options: LivePagesDavOptions) {
    this.#options = options;
  }

  readonly search = Effect.fn("LivePages.search")(function* (
    this: LivePagesDavClient,
  ): Effect.fn.Return<{ pages: LivePage[]; complete: boolean }, LivePagesError> {
    const record = yield* this.#record();
    const pages: LivePage[] = [];
    const seen = new Set<string>();
    const paths = new Set<string>();
    let received = 0;
    let bytes = 0;
    for (let index = 0; index < MAX_SEARCH_PAGES; index++) {
      const page: SearchPage | null = yield* this.#searchPage(record, received, MAX_SEARCH_BYTES - bytes).pipe(
        Effect.catchIf(
          (error) => error.reason === "too-large" && index > 0,
          () => Effect.succeed(null),
        ),
      );
      if (page === null) return { pages, complete: false };
      bytes += page.bytes;
      received += page.entries.length;
      let fresh = false;
      for (const entry of page.entries) {
        const key = entry.prop(OWNCLOUD_NAMESPACE, "fileid") || entry.href;
        if (seen.has(key)) continue;
        seen.add(key);
        fresh = true;
        const found = livePageOf(record, entry);
        if (!found || paths.has(found.path)) continue;
        paths.add(found.path);
        pages.push(found);
      }
      if (page.entries.length < SEARCH_PAGE_SIZE) return { pages, complete: true };
      if (!fresh) return { pages, complete: false };
      if (page.entries.length > SEARCH_PAGE_SIZE) return { pages, complete: true };
    }
    return { pages, complete: false };
  }).bind(this);

  readonly get = Effect.fn("LivePages.get")(function* (
    this: LivePagesDavClient,
    path: string,
    maxBytes = MAX_FILE_BYTES,
  ): Effect.fn.Return<LiveFile, LivePagesError> {
    yield* requireLivePath(path);
    const record = yield* this.#record();
    const first = yield* this.#read(record, path, maxBytes);
    if (first.etag !== "") return first;
    const { etag } = yield* this.#stat(record, path);
    const second = yield* this.#read(record, path, maxBytes);
    return second.etag === "" ? { bytes: second.bytes, etag } : second;
  }).bind(this);

  readonly head = Effect.fn("LivePages.head")(function* (
    this: LivePagesDavClient,
    path: string,
  ): Effect.fn.Return<LiveFileHead, LivePagesError> {
    yield* requireLivePath(path);
    return yield* this.#stat(yield* this.#record(), path);
  }).bind(this);

  readonly put = Effect.fn("LivePages.put")(function* (
    this: LivePagesDavClient,
    path: string,
    text: string,
    ifMatch: string | null,
  ): Effect.fn.Return<string, LivePagesError> {
    yield* requireLivePath(path);
    const record = yield* this.#record();
    const body = new TextEncoder().encode(text);
    if (body.byteLength > MAX_FILE_BYTES)
      return yield* failure("too-large", new Error("The page is too large to save."));
    const etag = normalizeEtag(ifMatch);
    const answer = yield* this.#send(record, {
      method: "PUT",
      path: filePath(record, path),
      headers: {
        "Content-Type": "text/html; charset=utf-8",
        ...(etag === "" ? { "If-None-Match": "*" } : { "If-Match": `"${etag}"` }),
      },
      body,
      accept: [200, 201, 204],
      timeoutMs: REQUEST_TIMEOUT_MS,
      maxBytes: MAX_HEAD_BYTES,
    });
    return etagOf(answer.headers);
  }).bind(this);

  readonly readFolders = Effect.fn("LivePages.readFolders")(function* (
    this: LivePagesDavClient,
  ): Effect.fn.Return<LiveFile | null, LivePagesError> {
    const record = yield* this.#record();
    return yield* this.#read(record, LIVE_PAGE_FOLDERS_PATH, LIVE_PAGE_FOLDERS_MAX_BYTES).pipe(
      Effect.catchIf(
        (error) => error.reason === "not-found",
        () => Effect.succeed(null),
      ),
    );
  }).bind(this);

  readonly writeFolders = Effect.fn("LivePages.writeFolders")(function* (
    this: LivePagesDavClient,
    text: string,
    ifMatch: string | null,
  ): Effect.fn.Return<string, LivePagesError> {
    const record = yield* this.#record();
    const body = new TextEncoder().encode(text);
    if (body.byteLength > LIVE_PAGE_FOLDERS_MAX_BYTES)
      return yield* failure("too-large", new Error("The folders are too large to save."));
    const etag = normalizeEtag(ifMatch);
    const answer = yield* this.#send(record, {
      method: "PUT",
      path: filePath(record, LIVE_PAGE_FOLDERS_PATH),
      headers: {
        "Content-Type": "application/json; charset=utf-8",
        ...(etag === "" ? { "If-None-Match": "*" } : { "If-Match": `"${etag}"` }),
      },
      body,
      accept: [200, 201, 204],
      timeoutMs: REQUEST_TIMEOUT_MS,
      maxBytes: MAX_HEAD_BYTES,
    });
    return etagOf(answer.headers);
  }).bind(this);

  #record(): Effect.Effect<CloudSyncRecord, LivePagesError> {
    return Effect.suspend(() => {
      const record = this.#options.record();
      if (!record) return Effect.fail(failure("signed-out", new Error("Cloud Sync is signed out.")));
      const refused = this.#refused;
      if (refused && sameAccount(refused.record, record) && Date.now() - refused.at < REFUSED_RETRY_MS)
        return Effect.fail(statusFailure(401));
      return Effect.succeed(record);
    });
  }

  #read(record: CloudSyncRecord, path: string, maxBytes: number): Effect.Effect<LiveFile, LivePagesError> {
    return this.#send(record, {
      method: "GET",
      path: filePath(record, path),
      accept: [200],
      timeoutMs: REQUEST_TIMEOUT_MS,
      maxBytes,
    }).pipe(Effect.map((answer) => ({ bytes: answer.bytes, etag: etagOf(answer.headers) })));
  }

  #stat(record: CloudSyncRecord, path: string): Effect.Effect<LiveFileHead, LivePagesError> {
    return Effect.gen({ self: this }, function* () {
      const answer = yield* this.#send(record, {
        method: "PROPFIND",
        path: filePath(record, path),
        headers: { Depth: "0", "Content-Type": "application/xml; charset=utf-8" },
        body: PROPFIND_BODY,
        accept: [207],
        timeoutMs: HEAD_TIMEOUT_MS,
        maxBytes: MAX_HEAD_BYTES,
      });
      const [entry] = yield* parseEntries(answer.bytes);
      if (!entry || entry.collection) return yield* unexpected();
      if (entry.status !== null && entry.status >= 400) return yield* statusFailure(entry.status);
      const etag = normalizeEtag(entry.prop(DAV_NAMESPACE, "getetag"));
      if (etag === "") return yield* unexpected();
      return { etag, canEdit: canWrite(entry) };
    });
  }

  #searchPage(record: CloudSyncRecord, first: number, maxBytes: number): Effect.Effect<SearchPage, LivePagesError> {
    return this.#send(record, {
      method: "SEARCH",
      path: "/remote.php/dav/",
      headers: { "Content-Type": "text/xml; charset=utf-8" },
      body: searchBody(record.userId, first),
      accept: [207],
      timeoutMs: REQUEST_TIMEOUT_MS,
      maxBytes,
    }).pipe(
      Effect.flatMap(({ bytes }) =>
        Effect.map(parseEntries(bytes), (entries) => ({ entries, bytes: bytes.byteLength })),
      ),
    );
  }

  #send(record: CloudSyncRecord, request: DavRequest): Effect.Effect<DavAnswer, LivePagesError> {
    return Effect.tryPromise({
      try: async (signal): Promise<DavAnswer> => {
        const response = await this.#options.fetch(`${record.serverUrl}${request.path}`, {
          method: request.method,
          redirect: "error",
          cache: "no-store",
          credentials: "omit",
          headers: {
            Authorization: cloudSyncAuthorization(record),
            "OCS-APIRequest": "true",
            "User-Agent": CLIENT_NAME,
            ...request.headers,
          },
          ...(request.body ? { body: Buffer.from(request.body) } : {}),
          signal: AbortSignal.any([signal, AbortSignal.timeout(request.timeoutMs)]),
        });
        if (!request.accept.includes(response.status)) {
          await discardBody(response);
          if (response.status === 401) this.#refuse(record);
          throw statusFailure(response.status);
        }
        return { headers: response.headers, bytes: await readBody(response, request.maxBytes) };
      },
      catch: (cause) => (cause instanceof LivePagesError ? cause : unreachable()),
    });
  }

  #refuse(record: CloudSyncRecord): void {
    this.#refused = { record, at: Date.now() };
    const current = this.#options.record();
    if (current && sameAccount(current, record)) this.#options.onUnauthorized();
  }
}

export function createLivePagesDav(options: LivePagesDavOptions): LivePagesDav {
  return new LivePagesDavClient(options);
}
