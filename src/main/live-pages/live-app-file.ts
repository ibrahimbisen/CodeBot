import type { LiveStorage } from "./live-page-types";

export type LiveAppContents =
  | { kind: "page" }
  | { kind: "app"; html: string; storage: LiveStorage }
  | { kind: "unreadable"; html: string };

export const LIVE_STORAGE_MAX_BYTES = 8_000_000;

const COMMENT = "<!-- CloudSync Live App 1 -->";
const MARKER = `\n${COMMENT}\n<script type="application/json" id="cloudsync-live-app">`;
const DOC_MARKER = 'id="cloudsync-live-state"';

const WHITE_SPACE = "\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000";
const WORD = "\\p{Alphabetic}\\p{M}\\p{Nd}\\p{Pc}\\p{Cf}\\p{Grapheme_Extend}";
const OPEN_TAG = new RegExp(
  `<script(?![${WORD}])[^>]*[${WHITE_SPACE}]id[${WHITE_SPACE}]*=[${WHITE_SPACE}]*(["']?)cloudsync-live-app\\1(?=[${WHITE_SPACE}/>])[^>]*>`,
  "giu",
);
const CLOSE_TAG = new RegExp(`</script[${WHITE_SPACE}]*>`, "iu");
const STARTS_WITH_WHITE_SPACE = new RegExp(`^[${WHITE_SPACE}]`, "u");
const JSON_BLOCK_EDGES = new RegExp(`^[${WHITE_SPACE}\\u200b]+|[${WHITE_SPACE}\\u200b]+$`, "gu");

const IS_PLAIN_ASCII = /^[ -~]*$/;
const graphemes = new Intl.Segmenter("en", { granularity: "grapheme" });
const keyCollator = new Intl.Collator("en", { numeric: true });

interface Block {
  pageEnd: number;
  json: string;
  rest: number;
}

export function isLiveApp(text: string): boolean {
  return locate(text) !== null;
}

export function isLiveDoc(text: string): boolean {
  for (let at = text.indexOf(DOC_MARKER); at >= 0; at = text.indexOf(DOC_MARKER, at + 1)) {
    if (isGraphemeEdge(text, at) && isGraphemeEdge(text, at + DOC_MARKER.length)) return true;
  }
  return false;
}

export const emptyStorage = (): LiveStorage => new Map();

/** A plain HTML `.live` page without the data block: it opens and draws as an app, and its first save adds the block. */
export function isLiveHtml(text: string): boolean {
  if (isLiveApp(text) || isLiveDoc(text)) return false;
  const head = text.slice(0, 1024).toLowerCase();
  return head.includes("<!doctype html") || head.includes("<html");
}

export function encodeLiveApp(html: string, storage: LiveStorage): string {
  const entries = [...storage]
    .sort(([a], [b]) => compareKeys(a, b))
    .map(([key, value]) => `${quote(key)}:${quote(value)}`);
  const json = `{"storage":{${entries.join(",")}},"v":1}`.replaceAll("/", "\\/").replaceAll("<", "\\u003c");
  return `${html}${MARKER}${json}</script>\n`;
}

export function parseLiveApp(text: string): LiveAppContents {
  const block = locate(text);
  if (!block) return { kind: "page" };
  const tail = text.slice(block.rest).replace(/^\r?\n/, "");
  const html = text.slice(0, block.pageEnd) + (isBlank(tail) ? "" : tail);
  const root = parseJson(block.json.replace(JSON_BLOCK_EDGES, ""));
  if (!(root instanceof Map)) return { kind: "unreadable", html };
  const version = root.get("v");
  if (version !== undefined && !isReadableVersion(version)) return { kind: "unreadable", html };
  const saved = root.get("storage");
  if (!(saved instanceof Map)) return { kind: "unreadable", html };
  const storage = new Map<string, string>();
  for (const [key, value] of saved) storage.set(key, typeof value === "string" ? value : jsonText(value));
  return { kind: "app", html, storage };
}

export function liveStorageSize(storage: LiveStorage): number {
  let size = 0;
  for (const [key, value] of storage) size += Buffer.byteLength(key) + Buffer.byteLength(value);
  return size;
}

export function sameLiveStorage(a: LiveStorage, b: LiveStorage): boolean {
  return sameEntries(a, b, jsonEqual);
}

export function mergeLiveStorage(base: LiveStorage, local: LiveStorage, remote: LiveStorage): LiveStorage {
  return mergeEntries(base, local, remote, mergeText);
}

function locate(text: string): Block | null {
  let start = -1;
  let end = 0;
  for (const match of text.matchAll(OPEN_TAG)) {
    start = match.index;
    end = match.index + match[0].length;
  }
  if (start < 0) return null;
  let pageEnd = start;
  let commentEnd = start;
  while (commentEnd > 0 && STARTS_WITH_WHITE_SPACE.test(text.charAt(commentEnd - 1))) commentEnd -= 1;
  if (text.endsWith(COMMENT, commentEnd)) pageEnd = commentEnd - COMMENT.length;
  if (text.charAt(pageEnd - 1) === "\n") pageEnd -= 1;
  if (text.charAt(pageEnd - 1) === "\r") pageEnd -= 1;
  const after = text.slice(end);
  const close = CLOSE_TAG.exec(after);
  if (!close) return { pageEnd, json: after, rest: text.length };
  return { pageEnd, json: after.slice(0, close.index), rest: end + close.index + close[0].length };
}

function isGraphemeEdge(text: string, at: number): boolean {
  if (at === 0 || at === text.length) return true;
  const start = Math.max(0, at - 2);
  return graphemes.segment(text.slice(start, at + 2)).containing(at - start)?.index === at - start;
}

function isBlank(text: string): boolean {
  if (text === "") return true;
  for (const { segment } of graphemes.segment(text)) {
    if (!STARTS_WITH_WHITE_SPACE.test(segment)) return false;
  }
  return true;
}

function isReadableVersion(version: Json): boolean {
  if (typeof version === "boolean") return true;
  if (!isNumber(version)) return false;
  const value = numberAsInt64(version);
  return value !== null && value <= 1n;
}

export function isWellFormed(text: string): boolean {
  return !/[\ud800-\udfff]/u.test(text);
}

function toWellFormed(text: string): string {
  return text.replace(/[\ud800-\udfff]/gu, "\ufffd");
}

function canonical(text: string): string {
  return IS_PLAIN_ASCII.test(text) ? text : toWellFormed(text).normalize("NFC");
}

function sameText(a: string, b: string): boolean {
  return a === b || canonical(a) === canonical(b);
}

function compareKeys(a: string, b: string): number {
  const order = keyCollator.compare(a, b);
  if (order !== 0 || a === b) return order;
  if (withoutLeadingZeros(a) === withoutLeadingZeros(b) && a.length !== b.length) return a.length - b.length;
  return a < b ? -1 : 1;
}

function withoutLeadingZeros(text: string): string {
  return text.replace(/(?<![0-9])0+(?=[0-9])/g, "");
}

function quote(text: string): string {
  return JSON.stringify(toWellFormed(text));
}

type KeyIdentity = (key: string) => string;

function keyIdentity(maps: readonly ReadonlyMap<string, unknown>[]): KeyIdentity {
  for (const map of maps) {
    if (new Set([...map.keys()].map(canonical)).size !== map.size) return (key) => key;
  }
  return canonical;
}

function byIdentity<T>(map: ReadonlyMap<string, T>, identity: KeyIdentity): Map<string, T> {
  return new Map([...map].map(([key, value]) => [identity(key), value]));
}

function sameEntries<T>(a: ReadonlyMap<string, T>, b: ReadonlyMap<string, T>, equal: (x: T, y: T) => boolean): boolean {
  if (a.size !== b.size) return false;
  const identity = keyIdentity([a, b]);
  const others = byIdentity(b, identity);
  for (const [key, value] of a) {
    const other = others.get(identity(key));
    if (other === undefined || !equal(value, other)) return false;
  }
  return true;
}

function mergeEntries<T>(
  base: ReadonlyMap<string, T>,
  local: ReadonlyMap<string, T>,
  remote: ReadonlyMap<string, T>,
  merge: (base: T | undefined, local: T | undefined, remote: T | undefined) => T | undefined,
): Map<string, T> {
  const identity = keyIdentity([base, local, remote]);
  const names = new Map<string, string>();
  for (const key of [...base.keys(), ...local.keys(), ...remote.keys()]) {
    const id = identity(key);
    if (!names.has(id)) names.set(id, key);
  }
  const [b, l, r] = [byIdentity(base, identity), byIdentity(local, identity), byIdentity(remote, identity)];
  const merged = new Map<string, T>();
  for (const [id, key] of names) {
    const value = merge(b.get(id), l.get(id), r.get(id));
    if (value !== undefined) merged.set(key, value);
  }
  return merged;
}

function mergeText(
  base: string | undefined,
  local: string | undefined,
  remote: string | undefined,
): string | undefined {
  if (sameOptional(local, base, sameText)) return remote;
  if (sameOptional(remote, base, sameText) || sameOptional(local, remote, sameText)) return local;
  if (local === undefined || remote === undefined) return local ?? remote;
  const merged = mergeJsonText(base, local, remote);
  if (merged === null || jsonEqual(merged, local)) return local;
  return jsonEqual(merged, remote) ? remote : merged;
}

function mergeJsonText(base: string | undefined, local: string, remote: string): string | null {
  const l = parseJson(local);
  const r = parseJson(remote);
  const b = base === undefined ? undefined : parseJson(base);
  const merged = mergeContainers(b, l, r);
  return merged === undefined ? null : jsonText(merged);
}

function jsonEqual(a: string, b: string): boolean {
  if (sameText(a, b)) return true;
  const x = parseJson(a);
  if (x === undefined) return false;
  const y = parseJson(b);
  return y !== undefined && deepEqual(x, y);
}

function sameOptional<T>(a: T | undefined, b: T | undefined, equal: (x: T, y: T) => boolean): boolean {
  return a === undefined || b === undefined ? a === b : equal(a, b);
}

function deepEqual(a: Json, b: Json): boolean {
  if (typeof a === "string") return typeof b === "string" && sameText(a, b);
  if (a === null || typeof a === "boolean") return a === b;
  if (a instanceof Map) return b instanceof Map && sameEntries(a, b, deepEqual);
  if (Array.isArray(a)) {
    return (
      Array.isArray(b) &&
      a.length === b.length &&
      a.every((value, index) => {
        const other = b[index];
        return other !== undefined && deepEqual(value, other);
      })
    );
  }
  return isNumber(b) && numbersEqual(a, b);
}

function mergeValue(base: Json | undefined, local: Json | undefined, remote: Json | undefined): Json | undefined {
  if (sameOptional(local, base, deepEqual)) return remote;
  if (sameOptional(remote, base, deepEqual) || sameOptional(local, remote, deepEqual)) return local;
  return mergeContainers(base, local, remote) ?? (local === undefined ? remote : local);
}

function mergeContainers(base: Json | undefined, local: Json | undefined, remote: Json | undefined): Json | undefined {
  if (local instanceof Map && remote instanceof Map) {
    return mergeEntries(base instanceof Map ? base : new Map(), local, remote, mergeValue);
  }
  if (Array.isArray(local) && Array.isArray(remote)) {
    return mergeArrays(Array.isArray(base) ? base : [], local, remote);
  }
  return undefined;
}

const ID_FIELDS = ["id", "_id", "uuid", "key"];

function mergeArrays(base: Json[], local: Json[], remote: Json[]): Json[] {
  const sides: readonly [Json[], Json[], Json[]] = [base, local, remote];
  for (const field of ID_FIELDS) {
    const keyed = keyArrays(sides, (element) => elementId(element, field));
    if (keyed) return mergeKeyed(keyed, mergeValue);
  }
  const keyed = keyArrays(sides, canonicalJson);
  if (!keyed) return local;
  return mergeKeyed(keyed, (b, l, r) => {
    const unchangedLocally = (l !== undefined) === (b !== undefined);
    return (unchangedLocally ? r : l) === undefined ? undefined : (l ?? r ?? null);
  });
}

type KeyedSides = readonly [Map<string, Json>, Map<string, Json>, Map<string, Json>];

function keyArrays(
  [base, local, remote]: readonly [Json[], Json[], Json[]],
  key: (element: Json) => string | null,
): KeyedSides | null {
  const b = keyArray(base, key);
  const l = b && keyArray(local, key);
  const r = l && keyArray(remote, key);
  return b && l && r ? [b, l, r] : null;
}

function keyArray(array: Json[], key: (element: Json) => string | null): Map<string, Json> | null {
  const keyed = new Map<string, Json>();
  for (const element of array) {
    const id = key(element);
    if (id === null) return null;
    const identity = canonical(id);
    if (keyed.has(identity)) return null;
    keyed.set(identity, element);
  }
  return keyed;
}

function mergeKeyed([base, local, remote]: KeyedSides, merge: typeof mergeValue): Json[] {
  const values = new Map<string, Json>();
  for (const id of [...local.keys(), ...remote.keys()]) {
    if (values.has(id)) continue;
    const value = merge(base.get(id), local.get(id), remote.get(id));
    if (value !== undefined) values.set(id, value);
  }
  const order = [...local.keys()].filter((id) => values.has(id));
  const placed = new Set(order);
  let previous: string | null = null;
  for (const id of remote.keys()) {
    if (!placed.has(id)) {
      if (!values.has(id)) continue;
      order.splice(previous === null ? 0 : order.indexOf(previous) + 1, 0, id);
      placed.add(id);
    }
    previous = id;
  }
  return order.map((id) => values.get(id) ?? null);
}

function elementId(element: Json, field: string): string | null {
  if (!(element instanceof Map)) return null;
  const value = element.get(field);
  if (typeof value === "string") return `s:${value}`;
  return value !== undefined && isNumber(value) ? `n:${numberText(value, 16)}` : null;
}

function canonicalJson(value: Json): string {
  if (value instanceof Map) {
    const entries = [...value].map(([key, entry]) => [canonical(key), canonicalJson(entry)] as const);
    entries.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
    return `{${entries.map(([key, text]) => `${JSON.stringify(key)}:${text}`).join(",")}}`;
  }
  if (Array.isArray(value)) return `[${value.map(canonicalJson).join(",")}]`;
  if (typeof value === "string") return JSON.stringify(canonical(value));
  return isNumber(value) ? numberText(value, 17) : String(value);
}

function jsonText(value: Json): string {
  if (value instanceof Map) {
    const entries = [...value].sort(([a], [b]) => compareKeys(a, b));
    return `{${entries.map(([key, entry]) => `${quote(key)}:${jsonText(entry)}`).join(",")}}`;
  }
  if (Array.isArray(value)) return `[${value.map(jsonText).join(",")}]`;
  if (typeof value === "string") return quote(value);
  return isNumber(value) ? value.source : String(value);
}

type Json = null | boolean | string | JsonNumber | Json[] | Map<string, Json>;

type JsonNumber =
  | { kind: "integer"; source: string; value: bigint }
  | { kind: "double"; source: string; value: number }
  | { kind: "decimal"; source: string; mantissa: bigint; exponent: number };

function isNumber(value: Json): value is JsonNumber {
  return typeof value === "object" && value !== null && "kind" in value;
}

const INT64_MIN = -(2n ** 63n);
const INT64_MAX = 2n ** 63n - 1n;
const UINT64_MAX = 2n ** 64n - 1n;
const DECIMAL_MANTISSA_MAX = 2n ** 128n - 1n;
const MAX_INTEGER_LENGTH = 20;
const MAX_EXPONENT_LENGTH = 4;
const DOUBLE_DIGITS = 17;

const NUMBER = /(-?)(0|[1-9][0-9]*)(?:\.([0-9]+))?(?:[eE]([+-]?[0-9]+))?/y;

function readNumber(match: RegExpExecArray): JsonNumber | undefined {
  const [source, sign = "", whole = "", fraction, exponent] = match;
  if (fraction === undefined && exponent === undefined) {
    const value = source.length > MAX_INTEGER_LENGTH ? null : BigInt(source);
    if (value !== null && value >= INT64_MIN && value <= UINT64_MAX) return { kind: "integer", source, value };
    return readDecimal(source, sign, whole, "", 0);
  }
  if (exponent !== undefined && exponent.length > MAX_EXPONENT_LENGTH) return undefined;
  const digits = (whole === "0" ? 0 : whole.length) + (fraction?.length ?? 0);
  if (digits > DOUBLE_DIGITS) return readDecimal(source, sign, whole, fraction ?? "", Number(exponent ?? 0));
  const value = Number(source);
  return value === Number.POSITIVE_INFINITY ? undefined : { kind: "double", source, value };
}

function readDecimal(
  source: string,
  sign: string,
  whole: string,
  fraction: string,
  power: number,
): JsonNumber | undefined {
  let mantissa = 0n;
  let exponent = power;
  let full = false;
  for (const digit of whole) {
    const next = mantissa * 10n + BigInt(digit);
    full ||= next > DECIMAL_MANTISSA_MAX;
    if (full) exponent += 1;
    else mantissa = next;
  }
  for (const digit of fraction) {
    const next = mantissa * 10n + BigInt(digit);
    full ||= next > DECIMAL_MANTISSA_MAX;
    if (full) break;
    mantissa = next;
    exponent -= 1;
  }
  if (exponent < -128 || exponent > 127) return undefined;
  if (mantissa === 0n) return { kind: "decimal", source, mantissa, exponent: 0 };
  while (mantissa % 10n === 0n) {
    mantissa /= 10n;
    exponent += 1;
  }
  return { kind: "decimal", source, mantissa: sign ? -mantissa : mantissa, exponent };
}

function numberAsInt64(number: JsonNumber): bigint | null {
  if (number.kind === "integer") return number.value <= INT64_MAX ? number.value : null;
  if (number.kind === "double") {
    if (!Number.isInteger(number.value)) return null;
    const value = BigInt(number.value);
    return value >= INT64_MIN && value <= INT64_MAX ? value : null;
  }
  const scale = 10n ** BigInt(Math.abs(number.exponent));
  const value = number.exponent < 0 ? number.mantissa / scale : number.mantissa * scale;
  if (value < INT64_MIN || value > INT64_MAX) return null;
  const fits = number.mantissa >= INT64_MIN && number.mantissa <= UINT64_MAX;
  return fits && numberAsDouble(number) === Number(value) ? value : null;
}

function numbersEqual(a: JsonNumber, b: JsonNumber): boolean {
  if (a.kind === "integer" && b.kind === "integer") return a.value === b.value;
  if (a.kind === "decimal" && b.kind === "decimal") {
    return a.mantissa === b.mantissa && a.exponent === b.exponent;
  }
  return numberAsDouble(a) === numberAsDouble(b);
}

function numberAsDouble(number: JsonNumber): number {
  if (number.kind !== "decimal") return Number(number.value);
  const magnitude = number.mantissa < 0n ? -number.mantissa : number.mantissa;
  let value = 0;
  for (let shift = 112n; shift >= 0n; shift -= 16n) value = value * 65536 + Number((magnitude >> shift) & 0xffffn);
  for (let power = number.exponent; power < 0; power += 1) value /= 10;
  for (let power = number.exponent; power > 0; power -= 1) value *= 10;
  return number.mantissa < 0n ? -value : value;
}

function numberText(number: JsonNumber, precision: number): string {
  if (number.kind === "integer") return number.value.toString();
  if (number.kind === "double") return doubleText(number.value, precision);
  const digits = number.mantissa.toString().replace("-", "");
  const sign = number.mantissa < 0n ? "-" : "";
  if (number.exponent >= 0) return sign + digits + "0".repeat(number.exponent);
  const padded = digits.padStart(1 - number.exponent, "0");
  return `${sign}${padded.slice(0, number.exponent)}.${padded.slice(number.exponent)}`;
}

function doubleText(value: number, precision: number): string {
  if (!Number.isFinite(value)) return String(value);
  const sign = value < 0 || Object.is(value, -0) ? "-" : "";
  if (value === 0) return `${sign}0`;
  const [digits = "", power = "0"] = roundedDigits(Math.abs(value), precision);
  const exponent = Number(power);
  const trimmed = digits.replace(/0+$/, "");
  if (exponent < -4 || exponent >= precision) {
    const fraction = trimmed.slice(1);
    const size = String(Math.abs(exponent)).padStart(2, "0");
    return `${sign}${trimmed.charAt(0)}${fraction && `.${fraction}`}e${exponent < 0 ? "-" : "+"}${size}`;
  }
  if (exponent < 0) return `${sign}0.${"0".repeat(-exponent - 1)}${trimmed}`;
  const whole = trimmed.slice(0, exponent + 1).padEnd(exponent + 1, "0");
  const fraction = trimmed.slice(exponent + 1);
  return `${sign}${whole}${fraction && `.${fraction}`}`;
}

function roundedDigits(value: number, precision: number): string[] {
  const exact = splitExponent(value.toExponential(100));
  const rest = exact[0]?.slice(precision) ?? "";
  const isTie = /^50*$/.test(rest);
  const lastDigit = Number(exact[0]?.charAt(precision - 1));
  if (isTie && lastDigit % 2 === 0) return [exact[0]?.slice(0, precision) ?? "", exact[1] ?? "0"];
  return splitExponent(value.toExponential(precision - 1));
}

function splitExponent(text: string): string[] {
  return text.replace(".", "").split("e");
}

const BYTE_ORDER_MARK = 0xfeff;
const MAX_JSON_DEPTH = 513;
const ESCAPE = /\\(?:(["\\/bfnrt])|u([0-9a-fA-F]{4}))/y;
const ESCAPED: Readonly<Record<string, string>> = { b: "\b", f: "\f", n: "\n", r: "\r", t: "\t" };
const JSON_SPACE = /[ \t\n\r]*/y;

function unescapeMatch([, letter, unit]: RegExpExecArray): string {
  return unit === undefined ? (ESCAPED[letter ?? ""] ?? letter ?? "") : String.fromCharCode(Number.parseInt(unit, 16));
}

class JsonReader {
  private at: number;

  constructor(private readonly text: string) {
    this.at = text.charCodeAt(0) === BYTE_ORDER_MARK ? 1 : 0;
  }

  readDocument(): Json | undefined {
    const value = this.readValue(0);
    this.take(JSON_SPACE);
    return this.at === this.text.length ? value : undefined;
  }

  private take(pattern: RegExp): RegExpExecArray | null {
    pattern.lastIndex = this.at;
    const match = pattern.exec(this.text);
    if (match) this.at = pattern.lastIndex;
    return match;
  }

  private skip(token: string): boolean {
    this.take(JSON_SPACE);
    if (!this.text.startsWith(token, this.at)) return false;
    this.at += token.length;
    return true;
  }

  private readValue(depth: number): Json | undefined {
    if (this.skip("{")) return this.readObject(depth + 1);
    if (this.skip("[")) return this.readArray(depth + 1);
    if (depth >= MAX_JSON_DEPTH) return undefined;
    if (this.skip("true")) return true;
    if (this.skip("false")) return false;
    if (this.skip("null")) return null;
    if (this.text.charAt(this.at) === '"') return this.readString();
    const number = this.take(NUMBER);
    return number ? readNumber(number) : undefined;
  }

  private readString(): string | undefined {
    if (this.text.charAt(this.at) !== '"') return undefined;
    let value = "";
    let start = this.at + 1;
    for (let end = start; end < this.text.length; end += 1) {
      const code = this.text.charCodeAt(end);
      if (code < 0x20) return undefined;
      if (code === 0x22) {
        this.at = end + 1;
        value += this.text.slice(start, end);
        return isWellFormed(value) ? value : undefined;
      }
      if (code !== 0x5c) continue;
      ESCAPE.lastIndex = end;
      const escaped = ESCAPE.exec(this.text);
      if (!escaped) return undefined;
      value += this.text.slice(start, end) + unescapeMatch(escaped);
      start = ESCAPE.lastIndex;
      end = start - 1;
    }
    return undefined;
  }

  private readObject(depth: number): Map<string, Json> | undefined {
    if (depth > MAX_JSON_DEPTH) return undefined;
    const entries = new Map<string, Json>();
    while (!this.skip("}")) {
      const key = this.readString();
      if (key === undefined || !this.skip(":")) return undefined;
      const value = this.readValue(depth);
      if (value === undefined) return undefined;
      if (!entries.has(key)) entries.set(key, value);
      if (!this.skip(",")) return this.skip("}") ? entries : undefined;
    }
    return entries;
  }

  private readArray(depth: number): Json[] | undefined {
    if (depth > MAX_JSON_DEPTH) return undefined;
    const elements: Json[] = [];
    while (!this.skip("]")) {
      const value = this.readValue(depth);
      if (value === undefined) return undefined;
      elements.push(value);
      if (!this.skip(",")) return this.skip("]") ? elements : undefined;
    }
    return elements;
  }
}

function parseJson(text: string): Json | undefined {
  return new JsonReader(toWellFormed(text)).readDocument();
}

const UTF8_BOM = [0xef, 0xbb, 0xbf];
const CHARSET_HEAD_BYTES = 4096;
const CHARSET = new RegExp(`charset[${WHITE_SPACE}]*=[${WHITE_SPACE}]*["']?[${WHITE_SPACE}]*([A-Za-z0-9_:.-]+)`, "i");

export function decodeLiveText(bytes: Uint8Array): string {
  if (startsWith(bytes, UTF8_BOM)) return new TextDecoder("utf-8", { ignoreBOM: true }).decode(bytes.subarray(3));
  const decoded =
    (startsWith(bytes, [0xff, 0xfe]) ? decodeUtf16(bytes.subarray(2), "utf-16le") : null) ??
    (startsWith(bytes, [0xfe, 0xff]) ? decodeUtf16(bytes.subarray(2), "utf-16be") : null) ??
    decodeStrict(bytes, "utf-8") ??
    decodeDeclared(bytes) ??
    decodeSingleByte(bytes, "windows-1252");
  return decoded ?? decodeLatin1(bytes);
}

function startsWith(bytes: Uint8Array, prefix: readonly number[]): boolean {
  return bytes.length >= prefix.length && prefix.every((byte, index) => bytes[index] === byte);
}

function decodeStrict(bytes: Uint8Array, label: string): string | null {
  try {
    return new TextDecoder(label, { fatal: true, ignoreBOM: true }).decode(bytes);
  } catch {
    return null;
  }
}

function decodeUtf16(bytes: Uint8Array, label: "utf-16le" | "utf-16be"): string | null {
  return decodeStrict(bytes.subarray(0, bytes.length - (bytes.length % 2)), label);
}

function decodeLatin1(bytes: Uint8Array): string {
  return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString("latin1");
}

const CHARSET_ALIASES = new Map([
  ["latin-1", "iso-8859-1"],
  ["iso_8859_1", "iso-8859-1"],
  ["iso8859_1", "iso-8859-1"],
  ["8859_1", "iso-8859-1"],
  ["windows-28591", "iso-8859-1"],
  ["latin9", "iso-8859-15"],
  ["latin-9", "iso-8859-15"],
  ["iso8859_15", "iso-8859-15"],
  ["windows1252", "windows-1252"],
  ["windows_1252", "windows-1252"],
  ["cp-1252", "windows-1252"],
  ["cyrillic", "x-mac-cyrillic"],
  ["cp874", "windows-874"],
  ["cp932", "shift-jis"],
  ["windows-932", "shift-jis"],
  ["cp936", "gbk"],
  ["windows-936", "gbk"],
  ["ms936", "gbk"],
  ["cp949", "windows-949"],
  ["ms949", "windows-949"],
  ["cp950", "big5"],
  ["windows-950", "big5"],
  ["ms950", "big5"],
  ["eucjp", "euc-jp"],
  ["eucjis", "euc-jp"],
  ["euckr", "euc-kr"],
  ["gb-18030", "gb18030"],
  ["utf_16", "utf-16"],
]);

const UNKNOWN_CHARSETS = /^(?:iso8859-?1[14]|x-cp125[2-8]|x-user-defined)$/;
const ASCII_CHARSETS = /^(?:us-ascii|ascii|ansi_x3\.4-19(?:68|86)|cp367|iso646-us|iso_646\.irv:1991|us)$/;
const UTF16_CHARSETS = /^(?:utf-16|unicode|csunicode|ucs-2|iso-10646-ucs-2)$/;

function decodeDeclared(bytes: Uint8Array): string | null {
  const head = decodeLatin1(bytes.subarray(0, CHARSET_HEAD_BYTES)).replace(/[\u0080-ÿ]/g, " ");
  const declared = CHARSET.exec(head)?.[1]?.toLowerCase();
  if (!declared || UNKNOWN_CHARSETS.test(declared) || ASCII_CHARSETS.test(declared)) return null;
  const label = CHARSET_ALIASES.get(declared) ?? declared;
  if (UTF16_CHARSETS.test(label)) return decodeUtf16(bytes, "utf-16be");
  const encoding = encodingName(label);
  if (encoding === null || encoding === "utf-8") return null;
  if (encoding === "utf-16le" || encoding === "utf-16be") return decodeUtf16(bytes, encoding);
  if (encoding === "windows-1252" && !label.endsWith("1252")) return decodeLatin1(bytes);
  if (encoding === "windows-1254" && !label.endsWith("1254")) return decodeSingleByte(bytes, "iso-8859-9");
  if (encoding === "windows-874" && label === "iso-8859-11") return decodeSingleByte(bytes, "iso-8859-11");
  return decodeSingleByte(bytes, encoding);
}

function encodingName(label: string): string | null {
  try {
    return new TextDecoder(label).encoding;
  } catch {
    return null;
  }
}

interface SingleByteRules {
  rejected?: string;
  replaced?: Readonly<Record<number, number>>;
  keepsC1?: boolean;
}

const SINGLE_BYTE_RULES = new Map<string, SingleByteRules>([
  ["iso-8859-7", { rejected: "¤¥ª" }],
  ["iso-8859-8", { rejected: "ýþ", replaced: { 175: 0x203e } }],
  ["iso-8859-8-i", { rejected: "ýþ", replaced: { 175: 0x203e } }],
  ["iso-8859-9", { keepsC1: true }],
  ["iso-8859-11", { keepsC1: true }],
  ["iso-8859-13", { replaced: { 255: 0xb4 } }],
  ["koi8-r", { replaced: { 149: 0x2022 } }],
  ["koi8-u", { replaced: { 174: 0x255d, 190: 0x256c } }],
  ["windows-1250", { rejected: "\u0081\u0083\u0088\u0090\u0098" }],
  ["windows-1251", { rejected: "\u0098" }],
  ["windows-1252", { rejected: "\u0081\u008d\u008f\u0090\u009d" }],
  [
    "windows-1253",
    { rejected: "\u0081\u0088\u008a\u008c\u008d\u008e\u008f\u0090\u0098\u009a\u009c\u009d\u009e\u009f" },
  ],
  ["windows-1254", { rejected: "\u0081\u008d\u008e\u008f\u0090\u009d\u009e" }],
  ["windows-1255", { rejected: "\u0081\u008a\u008c\u008d\u008e\u008f\u0090\u009a\u009c\u009d\u009e\u009fÊ" }],
  ["windows-1256", { rejected: "\u008a\u008f\u0098\u009a\u009fªÀÿ" }],
  ["windows-1258", { rejected: "\u0081\u008a\u008d\u008e\u008f\u0090\u009a\u009d\u009e" }],
  [
    "windows-874",
    {
      rejected:
        "\u0081\u0082\u0083\u0084\u0086\u0087\u0088\u0089\u008a\u008b\u008c\u008d\u008e\u008f\u0090\u0098\u0099\u009a\u009b\u009c\u009d\u009e\u009f",
    },
  ],
]);

const TABLE_SOURCES = new Map([
  ["iso-8859-9", "windows-1254"],
  ["iso-8859-11", "windows-874"],
]);

const WINDOWS_1252_C1 = "€\u0081‚ƒ„…†‡ˆ‰Š‹Œ\u008dŽ\u008f\u0090‘’“”•–—˜™š›œ\u009džŸ";

function decodeSingleByte(bytes: Uint8Array, encoding: string): string | null {
  const rules = SINGLE_BYTE_RULES.get(encoding);
  if (!rules) return decodeStrict(bytes, encoding);
  const raw = decodeLatin1(bytes);
  for (const byte of rules.rejected ?? "") if (raw.includes(byte)) return null;
  if (encoding === "windows-1252") {
    return raw.replace(/[\u0080-\u009f]/g, (byte) => WINDOWS_1252_C1.charAt(byte.charCodeAt(0) - 0x80));
  }
  const decoded = decodeStrict(bytes, TABLE_SOURCES.get(encoding) ?? encoding);
  if (decoded === null) return null;
  return raw.replace(/[\u0080-ÿ]/g, (byte, index: number) => {
    const code = byte.charCodeAt(0);
    if (rules.keepsC1 && code < 0xa0) return byte;
    const replacement = rules.replaced?.[code];
    return replacement === undefined ? decoded.charAt(index) : String.fromCharCode(replacement);
  });
}
