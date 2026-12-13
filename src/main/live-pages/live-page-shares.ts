import type {
  LivePagePeopleInput,
  LivePagePerson,
  LivePageShare,
  LivePageShareAddInput,
  LivePageShareChangeInput,
  LivePageShareKind,
  LivePageShareRemoveInput,
  LivePageSharesInput,
  LivePageShareTarget,
} from "@codebot/contracts/ipc";
import { type SourceMessages, sourceText } from "@codebot/i18n/source";
import { Effect, Schema, Semaphore } from "effect";
import { type CloudSyncFetch, cloudSyncAuthorization } from "../cloud-sync-login";
import type { CloudSyncRecord } from "../cloud-sync-store";

const REQUEST_TIMEOUT_MS = 20_000;
const MAX_ANSWER_BYTES = 1024 * 1024;
const MAX_PEOPLE = 20;
const MAX_ID_LENGTH = 255;
const MAX_LABEL_LENGTH = 200;
const CLIENT_NAME = "CodeBot";
const READ = 1;
const UPDATE = 2;
const SHARE_TYPE = { user: 0, group: 1 } as const satisfies Record<LivePageShareTarget, number>;
const CHANGEABLE_ID = /^\d{1,20}$/u;
const PROPERTIES =
  '<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop><oc:permissions/><oc:owner-id/></d:prop></d:propfind>';

const ERROR_TEXT = {
  "signed-out": "error.livePageShare.signedOut",
  unauthorized: "error.livePageShare.unauthorized",
  unreachable: "error.livePageShare.unreachable",
  unexpected: "error.livePageShare.unexpectedAnswer",
  refused: "error.livePageShare.refused",
  "not-allowed": "error.livePageShare.notAllowed",
  "edit-not-allowed": "error.livePageShare.editNotAllowed",
  "page-missing": "error.livePageShare.pageMissing",
  "person-missing": "error.livePageShare.personMissing",
  "already-shared": "error.livePageShare.alreadyShared",
  "share-missing": "error.livePageShare.shareMissing",
  "not-changeable": "error.livePageShare.notChangeable",
} as const satisfies Record<string, keyof SourceMessages>;

type LivePageSharesReason = keyof typeof ERROR_TEXT;

export class LivePageSharesError extends Schema.TaggedError<LivePageSharesError>()("LivePageSharesError", {
  reason: Schema.Literals([
    "signed-out",
    "unauthorized",
    "unreachable",
    "unexpected",
    "refused",
    "not-allowed",
    "edit-not-allowed",
    "page-missing",
    "person-missing",
    "already-shared",
    "share-missing",
    "not-changeable",
  ]),
  cause: Schema.Defect(),
}) {}

const optionalText = Schema.optional(Schema.NullOr(Schema.String));
const shareRowSchema = Schema.Struct({
  id: Schema.Union([Schema.String, Schema.Int]),
  share_type: Schema.Int,
  permissions: Schema.Int,
  uid_owner: Schema.String,
  uid_file_owner: optionalText,
  share_with: optionalText,
  share_with_displayname: optionalText,
  label: optionalText,
  can_edit: Schema.optional(Schema.Boolean),
  can_delete: Schema.optional(Schema.Boolean),
});
const sharesSchema = Schema.Array(shareRowSchema);
const shareeSchema = Schema.Struct({
  label: optionalText,
  value: Schema.Struct({ shareType: Schema.Int, shareWith: Schema.Union([Schema.String, Schema.Int]) }),
});
const shareesSchema = Schema.Struct({
  users: Schema.optional(Schema.Array(shareeSchema)),
  groups: Schema.optional(Schema.Array(shareeSchema)),
});
const peopleSchema = Schema.Struct({ ...shareesSchema.fields, exact: Schema.optional(shareesSchema) });
const ocsSchema = Schema.Struct({
  ocs: Schema.Struct({ meta: Schema.Struct({ statuscode: Schema.Int }), data: Schema.Unknown }),
});

type ShareRow = typeof shareRowSchema.Type;
type Sharee = typeof shareeSchema.Type;
type NotFoundReason = "page-missing" | "person-missing" | "share-missing";

interface SharesRequest {
  method: "GET" | "POST" | "PUT" | "DELETE";
  path: string;
  query?: URLSearchParams;
  form?: URLSearchParams;
  notFound: NotFoundReason;
}

interface PageAccess {
  canShare: boolean;
  canEdit: boolean;
  ownerId: string;
}

interface CheckedShare {
  share: LivePageShare;
  permissions: number;
}

export interface LivePageSharesOptions {
  fetch: CloudSyncFetch;
  record: () => CloudSyncRecord | null;
  onUnauthorized: (record: CloudSyncRecord) => void;
}

function failure(reason: LivePageSharesReason): LivePageSharesError {
  return new LivePageSharesError({ reason, cause: new Error(sourceText(ERROR_TEXT[reason])) });
}

function statusReason(status: number, notFound: NotFoundReason): LivePageSharesReason | null {
  if ((status >= 200 && status <= 299) || status === 100) return null;
  if (status === 401 || status === 997) return "unauthorized";
  if (status === 400 || status === 403) return "refused";
  if (status === 404) return notFound;
  if (status === 429 || status >= 500) return "unreachable";
  return "unexpected";
}

async function boundedText(response: Response): Promise<string | null> {
  const reader = response.body?.getReader();
  if (!reader) return "";
  const decoder = new TextDecoder();
  let text = "";
  let size = 0;
  for (;;) {
    const part = await reader.read();
    if (part.done) return text + decoder.decode();
    size += part.value.byteLength;
    if (size > MAX_ANSWER_BYTES) {
      await reader.cancel();
      return null;
    }
    text += decoder.decode(part.value, { stream: true });
  }
}

function kindOf(shareType: number): LivePageShareKind {
  if (shareType === SHARE_TYPE.user) return "user";
  if (shareType === SHARE_TYPE.group) return "group";
  if (shareType === 3) return "link";
  if (shareType === 4) return "email";
  return "other";
}

function shareOf(row: ShareRow, userId: string): CheckedShare {
  const id = String(row.id);
  const kind = kindOf(row.share_type);
  const withId = kind === "link" ? "" : (row.share_with ?? "");
  const label = kind === "link" ? (row.label ?? "") : row.share_with_displayname || withId;
  const ours = row.uid_owner === userId || row.uid_file_owner === userId;
  const changeableKind = kind === "user" || kind === "group";
  const canChange =
    changeableKind && ours && row.can_edit !== false && row.can_delete !== false && CHANGEABLE_ID.test(id);
  return {
    permissions: row.permissions,
    share: {
      id,
      kind,
      withId,
      label: label.slice(0, MAX_LABEL_LENGTH),
      canEdit: (row.permissions & UPDATE) !== 0,
      canChange,
    },
  };
}

function personOf(sharee: Sharee): LivePagePerson | null {
  const id = String(sharee.value.shareWith);
  const target = sharee.value.shareType === SHARE_TYPE.user ? "user" : "group";
  if (sharee.value.shareType !== SHARE_TYPE[target] || id === "" || id.length > MAX_ID_LENGTH) return null;
  return { target, id, label: (sharee.label || id).slice(0, MAX_LABEL_LENGTH) };
}

function decodeXmlText(text: string): string {
  return text
    .replaceAll("&lt;", "<")
    .replaceAll("&gt;", ">")
    .replaceAll("&quot;", '"')
    .replaceAll("&apos;", "'")
    .replaceAll("&#039;", "'")
    .replaceAll("&amp;", "&");
}

function accessOf(xml: string): PageAccess | null {
  const permissions = /<(?:[\w.-]+:)?permissions(?:\s[^>]*)?>([A-Za-z]*)<\//u.exec(xml)?.[1];
  const ownerId = /<(?:[\w.-]+:)?owner-id(?:\s[^>]*)?>([^<]*)<\//u.exec(xml)?.[1];
  if (permissions === undefined || ownerId === undefined) return null;
  return {
    canShare: permissions.includes("R"),
    canEdit: permissions.includes("W"),
    ownerId: decodeXmlText(ownerId),
  };
}

export class LivePageShares {
  readonly #options: LivePageSharesOptions;
  readonly #changes = Semaphore.makeUnsafe(1);

  constructor(options: LivePageSharesOptions) {
    this.#options = options;
  }

  readonly list = Effect.fn("LivePageShares.list")(function* (
    this: LivePageShares,
    { path }: LivePageSharesInput,
  ): Effect.fn.Return<LivePageShare[], LivePageSharesError> {
    const record = yield* this.#record();
    const shares = yield* this.#shares(record, path);
    if (shares.length === 0) {
      const access = yield* this.#access(record, path);
      if (!access.canShare) return yield* failure("not-allowed");
    }
    return shares.map(({ share }) => share);
  }).bind(this);

  readonly people = Effect.fn("LivePageShares.people")(function* (
    this: LivePageShares,
    { path, query }: LivePagePeopleInput,
  ): Effect.fn.Return<LivePagePerson[], LivePageSharesError> {
    const record = yield* this.#record();
    const [access, shares, found] = yield* Effect.all(
      [this.#access(record, path), this.#shares(record, path), this.#search(record, query)],
      { concurrency: "unbounded" },
    );
    if (!access.canShare) return yield* failure("not-allowed");
    const hidden = new Set([`user:${record.userId}`, `user:${access.ownerId}`]);
    for (const { share } of shares) hidden.add(`${share.kind}:${share.withId}`);
    const people: LivePagePerson[] = [];
    for (const person of found) {
      const key = `${person.target}:${person.id}`;
      if (hidden.has(key)) continue;
      hidden.add(key);
      people.push(person);
    }
    return people.slice(0, MAX_PEOPLE);
  }).bind(this);

  add(input: LivePageShareAddInput): Effect.Effect<LivePageShare[], LivePageSharesError> {
    return this.#changes.withPermit(this.#add(input));
  }

  change(input: LivePageShareChangeInput): Effect.Effect<LivePageShare[], LivePageSharesError> {
    return this.#changes.withPermit(this.#change(input));
  }

  remove(input: LivePageShareRemoveInput): Effect.Effect<LivePageShare[], LivePageSharesError> {
    return this.#changes.withPermit(this.#remove(input));
  }

  readonly #add = Effect.fn("LivePageShares.add")(function* (
    this: LivePageShares,
    { path, target, id, canEdit }: LivePageShareAddInput,
  ): Effect.fn.Return<LivePageShare[], LivePageSharesError> {
    const record = yield* this.#record();
    const [access, shares] = yield* Effect.all([this.#access(record, path), this.#shares(record, path)], {
      concurrency: "unbounded",
    });
    if (!access.canShare) return yield* failure("not-allowed");
    if (canEdit && !access.canEdit) return yield* failure("edit-not-allowed");
    const hasAccess = target === "user" && (id === record.userId || id === access.ownerId);
    if (hasAccess || shares.some(({ share }) => share.kind === target && share.withId === id)) {
      return yield* failure("already-shared");
    }
    yield* this.#ocs(record, {
      method: "POST",
      path: "/shares",
      form: new URLSearchParams({
        path,
        shareType: String(SHARE_TYPE[target]),
        shareWith: id,
        permissions: String(canEdit ? READ | UPDATE : READ),
      }),
      notFound: "person-missing",
    });
    return yield* this.#currentShares(record, path);
  });

  readonly #change = Effect.fn("LivePageShares.change")(function* (
    this: LivePageShares,
    { path, shareId, canEdit }: LivePageShareChangeInput,
  ): Effect.fn.Return<LivePageShare[], LivePageSharesError> {
    const record = yield* this.#record();
    const current = yield* this.#changeable(record, path, shareId);
    if (canEdit && !current.share.canEdit) {
      const access = yield* this.#access(record, path);
      if (!access.canEdit) return yield* failure("edit-not-allowed");
    }
    if (canEdit !== current.share.canEdit) {
      yield* this.#ocs(record, {
        method: "PUT",
        path: `/shares/${shareId}`,
        form: new URLSearchParams({
          permissions: String(canEdit ? current.permissions | UPDATE : current.permissions & ~UPDATE),
        }),
        notFound: "share-missing",
      });
    }
    return yield* this.#currentShares(record, path);
  });

  readonly #remove = Effect.fn("LivePageShares.remove")(function* (
    this: LivePageShares,
    { path, shareId }: LivePageShareRemoveInput,
  ): Effect.fn.Return<LivePageShare[], LivePageSharesError> {
    const record = yield* this.#record();
    yield* this.#changeable(record, path, shareId);
    yield* this.#ocs(record, { method: "DELETE", path: `/shares/${shareId}`, notFound: "share-missing" });
    return yield* this.#currentShares(record, path);
  });

  readonly #changeable = Effect.fn("LivePageShares.changeable")(function* (
    this: LivePageShares,
    record: CloudSyncRecord,
    path: string,
    shareId: string,
  ): Effect.fn.Return<CheckedShare, LivePageSharesError> {
    const shares = yield* this.#shares(record, path);
    const current = shares.find(({ share }) => share.id === shareId);
    if (!current) return yield* failure("share-missing");
    if (!current.share.canChange) return yield* failure("not-changeable");
    return current;
  });

  #currentShares(record: CloudSyncRecord, path: string): Effect.Effect<LivePageShare[], LivePageSharesError> {
    return this.#shares(record, path).pipe(Effect.map((shares) => shares.map(({ share }) => share)));
  }

  #record(): Effect.Effect<CloudSyncRecord, LivePageSharesError> {
    const record = this.#options.record();
    return record ? Effect.succeed(record) : Effect.fail(failure("signed-out"));
  }

  readonly #shares = Effect.fn("LivePageShares.shares")(function* (
    this: LivePageShares,
    record: CloudSyncRecord,
    path: string,
  ): Effect.fn.Return<CheckedShare[], LivePageSharesError> {
    const data = yield* this.#ocs(record, {
      method: "GET",
      path: "/shares",
      query: new URLSearchParams({ path, reshares: "true" }),
      notFound: "page-missing",
    });
    const rows = yield* Schema.decodeUnknownEffect(sharesSchema)(data).pipe(
      Effect.mapError(() => failure("unexpected")),
    );
    return rows.map((row) => shareOf(row, record.userId));
  });

  readonly #search = Effect.fn("LivePageShares.search")(function* (
    this: LivePageShares,
    record: CloudSyncRecord,
    search: string,
  ): Effect.fn.Return<LivePagePerson[], LivePageSharesError> {
    const query = new URLSearchParams({ search, itemType: "file", perPage: "50", lookup: "false" });
    for (const shareType of Object.values(SHARE_TYPE)) query.append("shareType[]", String(shareType));
    const data = yield* this.#ocs(record, { method: "GET", path: "/sharees", query, notFound: "page-missing" });
    const found = yield* Schema.decodeUnknownEffect(peopleSchema)(data).pipe(
      Effect.mapError(() => failure("unexpected")),
    );
    return [found.exact?.users, found.exact?.groups, found.users, found.groups]
      .flatMap((sharees) => sharees ?? [])
      .map(personOf)
      .filter((person) => person !== null);
  });

  readonly #access = Effect.fn("LivePageShares.access")(function* (
    this: LivePageShares,
    record: CloudSyncRecord,
    path: string,
  ): Effect.fn.Return<PageAccess, LivePageSharesError> {
    const file = path.split("/").map(encodeURIComponent).join("/");
    const answer = yield* this.#send(
      record,
      `${record.serverUrl}/remote.php/dav/files/${encodeURIComponent(record.userId)}${file}`,
      { method: "PROPFIND", headers: { Depth: "0", "Content-Type": "application/xml" }, body: PROPERTIES },
    );
    const reason = statusReason(answer.status, "page-missing");
    if (reason !== null) return yield* failure(reason);
    const access = accessOf(answer.text);
    return access ?? (yield* failure("unexpected"));
  });

  readonly #ocs = Effect.fn("LivePageShares.ocs")(function* (
    this: LivePageShares,
    record: CloudSyncRecord,
    request: SharesRequest,
  ): Effect.fn.Return<unknown, LivePageSharesError> {
    const query = new URLSearchParams(request.query);
    query.set("format", "json");
    const answer = yield* this.#send(
      record,
      `${record.serverUrl}/ocs/v2.php/apps/files_sharing/api/v1${request.path}?${query}`,
      {
        method: request.method,
        headers: {
          Accept: "application/json",
          "OCS-APIRequest": "true",
          ...(request.form && { "Content-Type": "application/x-www-form-urlencoded" }),
        },
        ...(request.form && { body: request.form.toString() }),
      },
    );
    const reason = statusReason(answer.status, request.notFound);
    if (reason !== null) return yield* failure(reason);
    const { ocs } = yield* Effect.try({
      try: () => Schema.decodeUnknownSync(ocsSchema)(JSON.parse(answer.text)),
      catch: () => failure("unexpected"),
    });
    const ocsReason = statusReason(ocs.meta.statuscode, request.notFound);
    if (ocsReason === "unauthorized") this.#options.onUnauthorized(record);
    if (ocsReason !== null) return yield* failure(ocsReason);
    return ocs.data;
  });

  readonly #send = Effect.fn("LivePageShares.send")(function* (
    this: LivePageShares,
    record: CloudSyncRecord,
    url: string,
    init: RequestInit & { headers: Record<string, string> },
  ): Effect.fn.Return<{ status: number; text: string }, LivePageSharesError> {
    const timeout = AbortSignal.timeout(REQUEST_TIMEOUT_MS);
    const answer = yield* Effect.tryPromise({
      try: async (fiberSignal) => {
        const response = await this.#options.fetch(url, {
          ...init,
          redirect: "error",
          headers: { "User-Agent": CLIENT_NAME, ...init.headers, Authorization: cloudSyncAuthorization(record) },
          signal: AbortSignal.any([timeout, fiberSignal]),
        });
        return { status: response.status, text: await boundedText(response) };
      },
      catch: () => failure("unreachable"),
    });
    if (answer.status === 401) this.#options.onUnauthorized(record);
    if (answer.status === 401) return yield* failure("unauthorized");
    if (answer.text === null) return yield* failure("unexpected");
    return { status: answer.status, text: answer.text };
  });
}
