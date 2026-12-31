import { type DynamicRecord, isDynamicRecord, isString } from "../runtime-values";

export const WEB_PATH_CAPABILITY = "web-path-v1";

export const WEB_PATH_ROUTE = "/v1/web-path";

export const WEB_PATH_VERSION = 1;

export const WEB_PATH_MESSAGE_BYTES_LIMIT = 20 * 1024;

export const WEB_PATH_MESSAGE_BYTES_MINIMUM = 18;

export const WEB_PATH_MESSAGE_OVERHEAD_BYTES = 128;

export const WEB_PATH_WINDOW_BYTES = 256 * 1024;

export const WEB_PATH_KEEPALIVE_MS = 25_000;

export const WEB_PATH_SILENCE_LIMIT_MS = 60_000;

export const WEB_PATH_JOIN_LIMIT_MS = 30_000;

export const WEB_PATH_GREETING_LIMIT_MS = 10_000;

export const WEB_PATH_CLOSE_CODES = {
  other_side_left: 4_410,
  replaced: 4_411,
  session_ended: 4_412,
  data_limit: 4_413,
  flow_limit: 4_414,
  silent: 4_415,
  join_refused: 4_416,
  invalid_message: 4_417,
  unavailable: 4_418,
} as const;

export type WebPathCloseReason = keyof typeof WEB_PATH_CLOSE_CODES;

export const WEB_PATH_REFUSALS = ["off", "host_unsupported", "busy", "data_limit", "rate_limited"] as const;

export type WebPathRefusal = (typeof WEB_PATH_REFUSALS)[number];

export interface WebPathJoinMessage {
  type: "web-path-join";
  version: typeof WEB_PATH_VERSION;
  pathId: string;
  token: string;
}

export interface WebPathJoinedMessage {
  type: "web-path-joined";
  version: typeof WEB_PATH_VERSION;
}

const PATH_ID_PATTERN = /^[A-Za-z0-9_-]{22}$/u;
const TOKEN_PATTERN = /^[A-Za-z0-9_-]{43}$/u;

export function webPathId(value: unknown): value is string {
  return isString(value) && PATH_ID_PATTERN.test(value);
}

export function webPathToken(value: unknown): value is string {
  return isString(value) && TOKEN_PATTERN.test(value);
}

export function webPathRefusal(value: unknown): WebPathRefusal | null {
  return WEB_PATH_REFUSALS.find((refusal) => refusal === value) ?? null;
}

export function webPathCloseReason(code: number): WebPathCloseReason | null {
  switch (code) {
    case WEB_PATH_CLOSE_CODES.other_side_left:
      return "other_side_left";
    case WEB_PATH_CLOSE_CODES.replaced:
      return "replaced";
    case WEB_PATH_CLOSE_CODES.session_ended:
      return "session_ended";
    case WEB_PATH_CLOSE_CODES.data_limit:
      return "data_limit";
    case WEB_PATH_CLOSE_CODES.flow_limit:
      return "flow_limit";
    case WEB_PATH_CLOSE_CODES.silent:
      return "silent";
    case WEB_PATH_CLOSE_CODES.join_refused:
      return "join_refused";
    case WEB_PATH_CLOSE_CODES.invalid_message:
      return "invalid_message";
    case WEB_PATH_CLOSE_CODES.unavailable:
      return "unavailable";
    default:
      return null;
  }
}

export function decodeWebPathJoin(value: unknown): WebPathJoinMessage | null {
  if (!isMessage(value, "web-path-join") || !webPathId(value.pathId) || !webPathToken(value.token)) return null;
  return { type: "web-path-join", version: WEB_PATH_VERSION, pathId: value.pathId, token: value.token };
}

export function decodeWebPathJoined(value: unknown): WebPathJoinedMessage | null {
  return isMessage(value, "web-path-joined") ? { type: "web-path-joined", version: WEB_PATH_VERSION } : null;
}

function isMessage(value: unknown, type: string): value is DynamicRecord {
  return isDynamicRecord(value) && value.type === type && value.version === WEB_PATH_VERSION;
}
