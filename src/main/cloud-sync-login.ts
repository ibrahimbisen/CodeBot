import { sourceText } from "@codebot/i18n/source";
import { registerSecretValue } from "@codebot/logging";
import { Effect, Schema } from "effect";
import { CloudSyncOperationError, cloudSyncCall, cloudSyncDecode } from "./cloud-sync-effects";
import type { CloudSyncRecord } from "./cloud-sync-store";

const REQUEST_TIMEOUT_MS = 20_000;
const LOGIN_LIFETIME_MS = 20 * 60_000;
const MAX_ANSWER_CHARACTERS = 256 * 1024;
const CLIENT_NAME = "CodeBot";

const startSchema = Schema.Struct({
  login: Schema.NonEmptyString,
  poll: Schema.Struct({ endpoint: Schema.NonEmptyString, token: Schema.NonEmptyString }),
});
const credentialsSchema = Schema.Struct({
  loginName: Schema.NonEmptyString,
  appPassword: Schema.NonEmptyString,
});
const userSchema = Schema.Struct({
  ocs: Schema.Struct({ data: Schema.Struct({ id: Schema.NonEmptyString }) }),
});

export type CloudSyncFetch = (url: string, init: RequestInit) => Promise<Response>;

export interface CloudSyncLogin {
  loginUrl: string;
  endpoint: string;
  token: string;
  expiresAt: number;
}

export function normalizeCloudSyncUrl(value: string): string {
  const trimmed = value.trim();
  let url: URL;
  try {
    url = new URL(/^[a-z]+:\/\//iu.test(trimmed) ? trimmed : `https://${trimmed}`);
  } catch {
    throw new Error(sourceText("error.cloudSync.addressInvalid"));
  }
  const loopback = url.hostname === "127.0.0.1" || url.hostname === "localhost" || url.hostname === "[::1]";
  const secure = url.protocol === "https:" || (url.protocol === "http:" && loopback);
  if (!secure || url.search !== "" || url.hash !== "" || url.username !== "" || url.password !== "") {
    throw new Error(sourceText("error.cloudSync.addressInvalid"));
  }
  return `${url.origin}${url.pathname.replace(/\/+$/u, "")}`;
}

export function cloudSyncAuthorization(record: Pick<CloudSyncRecord, "loginName" | "appPassword">): string {
  return `Basic ${Buffer.from(`${record.loginName}:${record.appPassword}`, "utf8").toString("base64")}`;
}

function sameOrigin(candidate: string, serverUrl: string): string {
  const url = new URL(candidate);
  if (url.origin !== new URL(serverUrl).origin) throw unexpected();
  return url.href;
}

function unexpected(): Error {
  return new Error(sourceText("error.cloudSync.unexpectedAnswer"));
}

const send = Effect.fn("CloudSync.send")(function* (
  fetch: CloudSyncFetch,
  url: string,
  init: RequestInit,
  signal: AbortSignal | undefined,
): Effect.fn.Return<Response, CloudSyncOperationError> {
  const timeout = AbortSignal.timeout(REQUEST_TIMEOUT_MS);
  return yield* cloudSyncCall((fiberSignal) =>
    fetch(url, {
      ...init,
      redirect: "error",
      headers: { Accept: "application/json", "User-Agent": CLIENT_NAME, ...init.headers },
      signal: AbortSignal.any(signal ? [signal, timeout, fiberSignal] : [timeout, fiberSignal]),
    }),
  ).pipe(
    Effect.mapError(() => new CloudSyncOperationError({ cause: new Error(sourceText("error.cloudSync.unreachable")) })),
  );
});

const answer = Effect.fn("CloudSync.answer")(function* <A>(
  response: Response,
  decode: (value: unknown) => A,
): Effect.fn.Return<A, CloudSyncOperationError> {
  const text = yield* cloudSyncCall(() => response.text());
  return yield* cloudSyncDecode(() => {
    if (text.length > MAX_ANSWER_CHARACTERS) throw unexpected();
    return decode(JSON.parse(text));
  }).pipe(Effect.mapError(() => new CloudSyncOperationError({ cause: unexpected() })));
});

export const startCloudSyncLogin = Effect.fn("CloudSync.startLogin")(function* (options: {
  fetch: CloudSyncFetch;
  serverUrl: string;
  signal: AbortSignal;
}): Effect.fn.Return<CloudSyncLogin, CloudSyncOperationError> {
  const response = yield* send(
    options.fetch,
    `${options.serverUrl}/index.php/login/v2`,
    { method: "POST" },
    options.signal,
  );
  if (!response.ok) return yield* new CloudSyncOperationError({ cause: unexpected() });
  return yield* answer(response, (value) => {
    const start = Schema.decodeUnknownSync(startSchema)(value);
    registerSecretValue(start.poll.token);
    return {
      loginUrl: sameOrigin(start.login, options.serverUrl),
      endpoint: sameOrigin(start.poll.endpoint, options.serverUrl),
      token: start.poll.token,
      expiresAt: Date.now() + LOGIN_LIFETIME_MS,
    };
  });
});

export const pollCloudSyncLogin = Effect.fn("CloudSync.pollLogin")(function* (options: {
  fetch: CloudSyncFetch;
  login: CloudSyncLogin;
  signal: AbortSignal;
}): Effect.fn.Return<Pick<CloudSyncRecord, "loginName" | "appPassword"> | null, CloudSyncOperationError> {
  const response = yield* send(
    options.fetch,
    options.login.endpoint,
    {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({ token: options.login.token }).toString(),
    },
    options.signal,
  );
  if (response.status === 404) return null;
  if (!response.ok) return yield* new CloudSyncOperationError({ cause: unexpected() });
  return yield* answer(response, (value) => {
    const credentials = Schema.decodeUnknownSync(credentialsSchema)(value);
    registerSecretValue(credentials.appPassword);
    return { loginName: credentials.loginName, appPassword: credentials.appPassword };
  });
});

export type CloudSyncUser = { kind: "known"; userId: string } | { kind: "refused" };

export const readCloudSyncUser = Effect.fn("CloudSync.readUser")(function* (options: {
  fetch: CloudSyncFetch;
  serverUrl: string;
  credentials: Pick<CloudSyncRecord, "loginName" | "appPassword">;
  signal?: AbortSignal;
}): Effect.fn.Return<CloudSyncUser, CloudSyncOperationError> {
  const response = yield* send(
    options.fetch,
    `${options.serverUrl}/ocs/v2.php/cloud/user?format=json`,
    { headers: { Authorization: cloudSyncAuthorization(options.credentials), "OCS-APIRequest": "true" } },
    options.signal,
  );
  if (response.status === 401) return { kind: "refused" };
  if (!response.ok) return yield* new CloudSyncOperationError({ cause: unexpected() });
  return yield* answer(
    response,
    (value): CloudSyncUser => ({
      kind: "known",
      userId: Schema.decodeUnknownSync(userSchema)(value).ocs.data.id,
    }),
  );
});

export const revokeCloudSyncPassword = Effect.fn("CloudSync.revokePassword")(function* (options: {
  fetch: CloudSyncFetch;
  record: CloudSyncRecord;
}): Effect.fn.Return<void, CloudSyncOperationError> {
  const response = yield* send(
    options.fetch,
    `${options.record.serverUrl}/ocs/v2.php/core/apppassword`,
    {
      method: "DELETE",
      headers: { Authorization: cloudSyncAuthorization(options.record), "OCS-APIRequest": "true" },
    },
    undefined,
  );
  if (!response.ok && response.status !== 401) return yield* new CloudSyncOperationError({ cause: unexpected() });
});
