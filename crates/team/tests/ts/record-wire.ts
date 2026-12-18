// Records the per-route body codecs (request and response decoders of the optional routes) of the TypeScript
// Team protocol into crates/team/data/wire-schemas.json and crates/team/tests/fixtures/wire-*.json.
// Run: bun crates/team/tests/ts/record-wire.ts
//
// The decoder trees are read from a temporary copy of packages/contracts/src whose `admin-wire.ts` also keeps
// each combinator's arguments. The expected results always come from the REAL decoder (`optionalRouteCodec`).
import { cpSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { optionalRouteCodec } from "../../../../packages/contracts/src/team-protocol/optional-routes";
import { LEAVES, bySource } from "./wire-leaves";
import { patchSource } from "./wire-patch";

const root = resolve(import.meta.dir, "../../../..");
const dataOut = join(root, "crates/team/data/wire-schemas.json");
const fixtureOut = join(root, "crates/team/tests/fixtures");

// Route groups, in the port order of 69bec9a41:docs/rust-migration/team-plan.md section 5.
const seg = (names: string) => new RegExp(`^/v1/(admin/)?(${names})(/|$)`);
const GROUPS: [string, RegExp][] = [
  ["host-info", /^\/v1\/(admin\/host\/(appearance|personality|timezone|turn-limits|voice-model|signal-home|machine)|host\/(personality|machine)|usage-credits|agent-colors|chat-colors)(\/|$)/],
  ["members-access", seg("agent-access|mcp-access|hidden-agents")],
  ["agent-settings", seg("agents|agent-context|agent-fast-mode|agent-memories|agent-notification-levels|agent-speed|agent-usage-limit|agent-waits|agent-history|agent-pending-runtime|agent-active-queues|library-folders|sidebar-folders|sidebar-pins|workflow-folders|push-notifications|live-activity|model-steering|model-visibility|slash-commands|routine-run-places|leftover-limits")],
  ["conversation", seg("agent-tasks|agent-threads|agent-thread-queue|agent-thread-requests|agent-approvals|agent-prompts|conversation-files|conversations|messages|message-pins|side-questions|feedback|client|voice|live-voice|explorer|workspace-directory")],
  ["providers-models", seg("providers|provider-detection|provider-use|custom-agents|acp-registry|agent-import|hermes-import|skills|skill-suggestions")],
  ["channels-connectors-vault-browser", seg("connectors|channels|mcp-servers|vault|password-managers|sign-in-relay|browser|browser-secrets|browser-profiles|browser-proxies|client-browser")],
  ["workflows-routines-projects-crm", seg("workflows|routine-flows|routine-pause-reasons|routine-recovery|routine-results|routines|routines-once|events|projects|crm|webhook-tests")],
  ["host-admin-misc", /^\/v1\//],
];

const WIRE = `
import { isDynamicRecord, isString } from "../runtime-values";
const tag = (fn: any, schema: any) => { fn.schema = schema; return fn; };
export const string = (maximum: number) => tag((value: any) => { if (!isString(value) || value.length > maximum) throw new Error("Invalid admin text."); return value; }, { op: "string", max: maximum });
export const identifier = tag((value: any) => { if (!isString(value) || !value.length || value.length > 128) throw new Error("Invalid admin identifier."); return value; }, { op: "identifier" });
export const boolean = tag((value: any) => { if (typeof value !== "boolean") throw new Error("Invalid admin flag."); return value; }, { op: "boolean" });
export const count = tag((value: any) => { if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) throw new Error("Invalid admin count."); return value; }, { op: "count" });
export const oneOf = (...choices: string[]) => tag((value: any) => { if (!isString(value) || !choices.includes(value)) throw new Error("Invalid admin value."); return value; }, { op: "oneOf", choices });
export const nullable = (decode: any) => tag((value: any) => (value === null ? null : decode(value)), { op: "nullable", inner: decode });
export const list = (decode: any, maximum: number) => tag((value: any) => { if (!Array.isArray(value) || value.length > maximum) throw new Error("Invalid admin list."); return value.map(decode); }, { op: "list", inner: decode, max: maximum });
function record(value: any, fields: any) { if (!isDynamicRecord(value)) throw new Error("Invalid admin record."); return Object.fromEntries(Object.entries(fields).map(([key, decode]: any) => [key, decode(value[key])])); }
function sparseRecord(value: any, required: any, optional: any) { if (!isDynamicRecord(value)) throw new Error("Invalid admin record."); const decoded: any = record(value, required); for (const [key, decode] of Object.entries(optional) as any) if (value[key] !== undefined) decoded[key] = decode(value[key]); return decoded; }
export const fields = (required: any, optional: any = {}) => tag((value: any) => sparseRecord(value, required, optional), { op: "fields", required, optional });
export const variant = (cases: any) => tag((value: any) => { const decode = isDynamicRecord(value) && isString(value.kind) ? new Map(Object.entries(cases)).get(value.kind) : undefined; if (!decode) throw new Error("Invalid admin variant."); return (decode as any)(value); }, { op: "variant", cases });
export const leaf = (spec: any, fn: any) => tag(fn, { op: "check", spec });
export const exact = (names: string[], decode: any, message: string, fn: any) => tag(fn, { op: "exactKeys", names, message, inner: decode });
export const dispatch = (key: string, cases: Map<string, any>, message: string, fn: any) => tag(fn, { op: "dispatch", key, cases, message });
export const recordOf = (keyDecode: any, valueDecode: any, limit: number, notObject: string, tooMany: string, fn: any) => tag(fn, { op: "record", keyDecode, valueDecode, limit, notObject, tooMany });
export const listMsg = (decode: any, maximum: number, message: string, fn: any) => tag(fn, { op: "list", inner: decode, max: maximum, message });
export const nonEmptyList = (decode: any, maximum: number, message: string, fn: any) => tag(fn, { op: "list", inner: decode, max: maximum, emptyMessage: message });
export const nonEmptyText = (maximum: number, message: string, fn: any) => tag(fn, { op: "string", max: maximum, emptyMessage: message });
export const textPattern = (maximum: number, expression: RegExp, message: string, fn: any) => tag(fn, { op: "textPattern", max: maximum, expression, message });
export const kindSwitch = (kind: string, thenDecode: any, otherDecode: any, fn: any) => tag(fn, { op: "kindSwitch", kind, then: thenDecode, otherwise: otherDecode });
export const okSwitch = (yes: any, no: any, message: string, fn: any) => tag(fn, { op: "okSwitch", yes, no, message });
export const truncList = (decode: any, maximum: number, message: string, fn: any) => tag(fn, { op: "truncList", inner: decode, max: maximum, message });
export const blankText = (decode: any, message: string, fn: any) => tag(fn, { op: "blankText", inner: decode, message });
export const empty = fields({});
const errorEnvelope = fields({ error: string(100_000) }, { code: string(128) });
export function adminRoute(request: any, response: any) { return { request, response: (status: number, value: any) => (status >= 400 ? errorEnvelope(value) : response(value)), reqD: request, resD: response }; }
`;

// ---- load the instrumented copy
const temp = mkdtempSync(join(tmpdir(), "wire-copy-"));
cpSync(join(root, "packages/contracts/src"), join(temp, "src"), { recursive: true });
for (const name of readdirSync(join(temp, "src/team-protocol"))) {
  if (!name.endsWith(".ts") || name === "admin-wire.ts") continue;
  const file = join(temp, "src/team-protocol", name);
  const text = readFileSync(file, "utf8");
  const patched = patchSource(text);
  if (patched !== text) writeFileSync(file, patched);
}
writeFileSync(join(temp, "src/team-protocol/admin-wire.ts"), WIRE);
try { symlinkSync(join(root, "node_modules"), join(temp, "node_modules")); } catch {}
const RealMap = Map;
const made: Map<string, any>[] = [];
(globalThis as any).Map = class extends RealMap { constructor(it?: any) { super(it); made.push(this as any); } };
await import(join(temp, "src/team-protocol/optional-routes.ts"));
(globalThis as any).Map = RealMap;
const all: Map<string, any> = made.reduce((a, b) => (b.size > a.size ? b : a));

// `plainJson`: the node and depth limits are read by probing the closure itself.
function probePlainJson(d: any): object | null {
  if (!/plainJson\(value, \{ nodes: 0 \}, 0\)/.test(String(d))) return null;
  let message = "";
  try { d(() => 0); } catch (error) { message = (error as Error).message; }
  const fails = (v: unknown) => { try { d(v); return false; } catch { return true; } };
  const deep = (n: number) => { let v: unknown = 1; for (let i = 0; i < n; i++) v = [v]; return v; };
  let depth = 0;
  while (!fails(deep(depth + 1)) && depth < 200) depth++;
  let low = 1, high = 1_000_000;
  while (low < high) { const mid = (low + high) >> 1; if (fails(new Array(mid).fill(0))) high = mid; else low = mid + 1; }
  return { op: "plainJson", message, maxDepth: depth, maxNodes: low };
}
// ---- decoder tree -> schema JSON (leaf closures replaced by their LEAVES description)
const leafByFn = new RealMap<any, object>();
const fnOf = new WeakMap<object, (value: unknown) => unknown>();
const missing: string[] = [];
const pending: string[] = [];
const missingSource = new RealMap<string, string>();
const customRoutes: string[] = [];
// Routes whose codec is ported by hand elsewhere in the crate (own fixtures there): src/audit.rs.
const HAND_PORTED = new Set(["/v1/admin/host/audit"]);
function toSchema(d: any, path: string): any {
  const s = d?.schema;
  if (!s && /const task = start\(200, input\); if \(!isDynamicRecord\(task\) \|\| task\.state !== "closed"\)/.test(String(d).replace(/\s+/g, " "))) return { op: "fieldEquals", inner: toSchema(all.get("/v1/agent-tasks/start").resD, path), key: "state", equals: "closed", message: "Invalid archived thread." };
  if (!s) {
    const known = leafByFn.get(d) ?? LEAVES[path] ?? bySource(String(d).replace(/\s+/g, " ")) ?? probePlainJson(d);
    if (!known) { missing.push(path); missingSource.set(path, String(d).replace(/\s+/g, " ")); return { op: "missing" }; }
    leafByFn.set(d, known);
    fnOf.set(known, d);
    return known;
  }
  switch (s.op) {
    case "nullable": return { op: "nullable", inner: toSchema(s.inner, path + "[]") };
    case "list": return { op: "list", inner: toSchema(s.inner, path + "[]"), max: s.max, ...(s.message ? { message: s.message } : {}), ...(s.emptyMessage ? { emptyMessage: s.emptyMessage } : {}) };
    case "fields": {
      const conv = (m: any, mark: string) => Object.fromEntries(Object.entries(m).map(([k, v]) => [k, toSchema(v, path + mark + k)]));
      return { op: "fields", required: conv(s.required, "."), optional: conv(s.optional, "?") };
    }
    case "variant": return { op: "variant", cases: Object.fromEntries(Object.entries(s.cases).map(([k, v]) => [k, toSchema(v, path + "|" + k)])) };
    case "exactKeys": return { op: "exactKeys", names: s.names, message: s.message, inner: toSchema(s.inner, path + "{}") };
    case "dispatch": return { op: "dispatch", key: s.key, message: s.message, cases: Object.fromEntries([...s.cases.entries()].map(([k, v]: any) => [k, toSchema(v, path + "|" + k)])) };
    case "record": return { op: "record", limit: s.limit, notObject: s.notObject, tooMany: s.tooMany, key: toSchema(s.keyDecode, path + "{key}"), value: toSchema(s.valueDecode, path + "{}") };
    case "check": { const c = checkSchema(s.spec, path); fnOf.set(c, d); return c; }
    case "truncList": return { op: "truncList", inner: toSchema(s.inner, path + "[]"), max: s.max, message: s.message };
    case "blankText": return { op: "blankText", inner: toSchema(s.inner, path), message: s.message };
    case "withField": return { op: "withField", inner: toSchema(s.inner, path), key: s.key, value: s.value, message: s.message };
    case "kindSwitch": return { op: "kindSwitch", kind: s.kind, then: toSchema(s.then, path + "|then"), otherwise: toSchema(s.otherwise, path + "|else") };
    case "okSwitch": return { op: "okSwitch", message: s.message, yes: toSchema(s.yes, path + "|ok"), no: toSchema(s.no, path + "|fail") };
    case "textPattern": {
      const r = s.expression as RegExp;
      if (/\(\?[!=<]|\\[1-9k]/.test(r.source)) throw new Error(`${path}: regex feature the Rust engine lacks: ${r}`);
      const c = { op: "textPattern", max: s.max, regex: r.source, regexFlags: r.flags, message: s.message };
      fnOf.set(c, d);
      return c;
    }
    default: return s;
  }
}
function checkSchema(spec: any, path: string): any {
  const out: any = { op: "check", kind: spec.kind, message: spec.message };
  for (const key of ["numeric", "min", "minExclusive", "max", "absMax", "maxLength", "choices"]) if (spec[key] !== undefined) out[key] = spec[key];
  if (spec.minExclusiveIf && spec.minExclusiveIf[0]) out.minExclusive = spec.minExclusiveIf[1];
  if (spec.nonEmpty) out.nonEmpty = true;
  if (spec.dateParse) out.dateParse = true;
  if (spec.nonBlank) out.nonBlank = true;
  if (spec.regex) {
    const r = spec.regex as RegExp;
    if (/\(\?[!=<]|\\[1-9k]/.test(r.source)) throw new Error(`${path}: regex feature the Rust engine lacks: ${r}`);
    out.regex = r.source;
    out.regexFlags = r.flags;
  }
  return out;
}

// ---- input generation
const VALID_POOL: unknown[] = ["a", "default", "unlimited", "a0123456789abcdef", "#aabbcc", "00:00", "2020-01-01", "abc-1", "0123456789abcdef0123456789abcdef", "x".repeat(31), 0, 1, 5, 12, 64, 100, 128, 1024, 1000, 50.5, true];
const JUNK: unknown[] = [null, 0, -1, 1.5, 2 ** 53, 1e21, "", "x", "X".repeat(129), "#AABBCC", true, false, [], {}, [1], { a: 1 }];

const EXTRA_POOL: unknown[] = ["0123456789abcdef".repeat(4), "12:30", "23:59", "24:00", "2020-01-31", "2020-02-30", "2020-13-01", "USD", "usd", "agent:x", "routine:x", "agent:", "a-b", "Ab.c", "abcdef", "ABCDEF", "claude", "openai", "gpt-5", "2026-01-01T00:00:00.000Z", "not a date", "a".repeat(64), "a".repeat(65), "a".repeat(160), "a".repeat(161), " ", "  a", "/a", "/a~0", "~2", "", 2, 3, 4, 6, 8, 10, 11, 13, 31, 32, 65535, 65536, 1e6, 1e9, 1e12, 1.5, -1, 600, 601];
function accepts(fn: (v: unknown) => unknown, v: unknown): boolean { try { fn(v); return true; } catch { return false; } }
function validPool(s: any): unknown[] {
  const fn = fnOf.get(s);
  const candidates = [...(s.samples ?? []), ...VALID_POOL, ...EXTRA_POOL, ...(s.kind === "true" ? [true, false] : []), ...(s.choices ?? [])];
  for (const k of ["min", "max", "minExclusive", "absMax"]) if (typeof s[k] === "number") candidates.push(s[k], s[k] + 1, s[k] - 1, -s[k]);
  if (!fn) return candidates.slice(0, 12);
  const ok = candidates.filter((c) => accepts(fn, c));
  return ok.length ? ok.slice(0, s.samples ? 14 : 6) : candidates.slice(0, 4);
}
function sample(s: any, depth = 0): unknown[] {
  switch (s.op) {
    case "string": return ["", "a", "é😀"];
    case "identifier": return ["id-1", "x".repeat(128)];
    case "boolean": return [true, false];
    case "count": return [0, 7];
    case "oneOf": return s.choices.slice(0, 4);
    case "nullable": return [null, ...sample(s.inner, depth)];
    case "list": return depth > 6 ? [[]] : [[], ...sample(s.inner, depth + 1).slice(0, 2).map((v: unknown) => [v]), ...(sample(s.inner, depth + 1).length ? [[sample(s.inner, depth + 1)[0], sample(s.inner, depth + 1)[0]]] : [])];
    case "fields": {
      const req = Object.entries(s.required);
      const opt = Object.entries(s.optional);
      const pick = (nth: number): Record<string, unknown> => {
        const o: Record<string, unknown> = {};
        for (const [k, v] of req) { const c = sample(v, depth + 1); o[k] = c[nth % c.length]; }
        return o;
      };
      const out: unknown[] = [pick(0), pick(1), pick(2)];
      if (opt.length) {
        const full = pick(0);
        for (const [k, v] of opt) full[k] = sample(v, depth + 1)[0];
        out.push(full);
        for (const [k, v] of opt) out.push({ ...pick(0), [k]: sample(v, depth + 1)[0] });
      }
      return out;
    }
    case "variant": return Object.entries(s.cases).flatMap(([k, v]) => sample(v, depth + 1).slice(0, 2).map((x) => (x && typeof x === "object" ? { ...(x as object), kind: k } : x)));
    case "regex": return ["#aabbcc", "default", "a0123456789abcdef", "abc-1", "a", "00:00", "2020-01-01", "ABC", "", "0123456789abcdef0123456789abcdef", "USD"];
    case "int": return [s.min, s.max, Math.floor((s.min + s.max) / 2), s.min - 1, s.max + 1, 1.5];
    case "num": return [s.min, s.max, (s.min + s.max) / 2, s.min - 0.5, s.max + 0.5];
    case "literalOr": return [s.literal, ...sample(s.inner, depth)];
    case "exactKeys": return sample(s.inner, depth);
    case "truncList": return depth > 6 ? [[]] : [[], ...sample(s.inner, depth + 1).slice(0, 2).map((v: unknown) => [v]), [sample(s.inner, depth + 1)[0], sample(s.inner, depth + 1)[0]]];
    case "blankText": return sample(s.inner, depth).flatMap((x: any) => (x && typeof x === "object" ? [x, { ...x, text: " \t " }, { ...x, text: "", attachmentDraftIds: ["d"] }, { ...x, text: " ", attachmentDraftIds: ["d"] }, { ...x, text: "", attachmentDraftIds: [] }] : [x]));
    case "withField": return sample(s.inner, depth + 1).map((x: any) => (x && typeof x === "object" ? { ...x, [s.key]: sample(s.value, depth + 1)[0] } : x));
    case "fieldEquals": return sample(s.inner, depth + 1).flatMap((x: any) => (x && typeof x === "object" ? [x, { ...x, [s.key]: s.equals }] : [x]));
    case "kindSwitch": return [...sample(s.then, depth + 1).map((x) => (x && typeof x === "object" ? { ...(x as object), kind: s.kind } : x)), ...sample(s.otherwise, depth + 1)];
    case "okSwitch": return [...sample(s.yes, depth + 1), ...sample(s.no, depth + 1), { ok: true }, { ok: false }, { ok: 1 }];
    case "check": case "textPattern": case "native": return validPool(s);
    case "plainJson": return [null, "s", 1, true, [1, [2]], { a: { b: null }, "1": 2 }, { __proto__x: 1 }, JSON.parse('{"__proto__":{"x":1},"y":2}')];
    case "dispatch": return Object.entries(s.cases).flatMap(([k, v]) => sample(v, depth + 1).slice(0, 2).map((x) => (x && typeof x === "object" ? { ...(x as object), [s.key]: k } : x)));
    case "record": { const ks = sample(s.key, depth + 1).filter((k) => typeof k === "string").slice(0, 2); const vs = sample(s.value, depth + 1).slice(0, 3); return [{}, ...vs.map((v) => Object.fromEntries(ks.map((k) => [k as string, v]))), ...(ks.length > 1 ? [Object.fromEntries(ks.map((k, i) => [k as string, vs[i % vs.length]]))] : [])]; }
    default: return VALID_POOL;
  }
}

const bigDone = new Set<string>();
const deepOf = (n: number) => { let v: unknown = 1; for (let i = 0; i < n; i++) v = [v]; return v; };
const deepObject = (n: number) => { let v: unknown = 1; for (let i = 0; i < n; i++) v = { k: v }; return v; };
function mutations(s: any, v: any, depth = 0): unknown[] {
  const out: unknown[] = [...JUNK];
  if (s.op === "check" || s.op === "textPattern" || s.op === "native") { const fn = fnOf.get(s); out.push(...[...VALID_POOL, ...EXTRA_POOL].filter((c) => !fn || accepts(fn, c)).slice(0, 10)); for (const k of ["min", "max", "minExclusive", "absMax"]) if (typeof s[k] === "number") out.push(s[k], s[k] + 1, s[k] - 1, s[k] + 0.5); }
  if (s.samples) out.push(...s.samples);
  if (depth > 8) return out;
  switch (s.op) {
    case "nullable": out.push(...mutations(s.inner, v, depth)); break;
    case "list":
      if (Array.isArray(v) && v.length) {
        for (const m of mutations(s.inner, v[0], depth + 1).slice(0, 24)) out.push([m, ...v.slice(1)]);
        if (s.max <= 1000 && s.max >= 0 && s.max < 600) out.push(Array.from({ length: s.max + 1 }, () => v[0]), Array.from({ length: s.max }, () => v[0]));
      }
      break;
    case "fields":
      if (v && typeof v === "object" && !Array.isArray(v)) {
        out.push({ ...v, extraKey: 1 });
        for (const [k, c] of [...Object.entries(s.required), ...Object.entries(s.optional)] as [string, any][]) {
          const without = { ...v }; delete without[k]; out.push(without);
          if (k in v) for (const m of mutations(c, v[k], depth + 1).slice(0, 40)) out.push({ ...v, [k]: m });
        }
      }
      break;
    case "variant":
      if (v && typeof v === "object") { out.push({ ...v, kind: "future-kind" }, { ...v, kind: 7 }, { ...v, kind: "" }); const w = { ...v }; delete w.kind; out.push(w); }
      break;
    case "exactKeys": out.push(...mutations(s.inner, v, depth)); if (v && typeof v === "object") out.push({ ...v, zzz: 1 }); break;
    case "literalOr": out.push(...mutations(s.inner, v, depth)); break;
    case "truncList":
      if (Array.isArray(v) && v.length) { for (const m of mutations(s.inner, v[0], depth + 1).slice(0, 24)) out.push([m, ...v.slice(1)]); out.push(Array.from({ length: s.max + 1 }, () => v[0]), Array.from({ length: s.max }, () => v[0])); }
      break;
    case "blankText": out.push(...mutations(s.inner, v, depth)); break;
    case "withField":
      out.push(...mutations(s.inner, v, depth + 1));
      if (v && typeof v === "object") for (const m of mutations(s.value, v[s.key], depth + 1).slice(0, 30)) out.push({ ...v, [s.key]: m });
      break;
    case "fieldEquals": out.push(...mutations(s.inner, v, depth + 1)); if (v && typeof v === "object") out.push({ ...v, [s.key]: "running" }, { ...v, [s.key]: s.equals }); break;
    case "kindSwitch": out.push(...mutations(s.then, v, depth + 1), ...mutations(s.otherwise, v, depth + 1)); break;
    case "okSwitch": out.push(...mutations(s.yes, v, depth + 1), ...mutations(s.no, v, depth + 1)); break;
    case "plainJson": {
      const key = JSON.stringify(s);
      out.push(deepOf(s.maxDepth), deepOf(s.maxDepth + 1), deepObject(s.maxDepth), deepObject(s.maxDepth + 1));
      if (!bigDone.has(key)) { bigDone.add(key); out.push(new Array(s.maxNodes - 1).fill(0), new Array(s.maxNodes).fill(0)); }
      break;
    }
    case "dispatch": if (v && typeof v === "object") { out.push({ ...v, [s.key]: "future-kind" }, { ...v, [s.key]: 7 }); const w = { ...v }; delete w[s.key]; out.push(w); for (const [k, c] of Object.entries(s.cases) as [string, any][]) if (v[s.key] === k) out.push(...mutations(c, v, depth + 1).slice(0, 60)); } break;
    case "record":
      if (v && typeof v === "object") { const entries = Object.entries(v); if (entries.length) { const [k0, v0] = entries[0]; for (const m of mutations(s.value, v0, depth + 1).slice(0, 30)) out.push({ ...v, [k0]: m }); for (const m of mutations(s.key, k0, depth + 1).filter((x) => typeof x === "string").slice(0, 8)) out.push({ [m as string]: v0 }); out.push({ ...v, "1": v0, "0": v0 }); if (s.limit <= 200) out.push(Object.fromEntries(Array.from({ length: s.limit + 1 }, (_, i) => [`k${i}`, v0])), Object.fromEntries(Array.from({ length: s.limit }, (_, i) => [`k${i}`, v0]))); } }
      break;
    case "string": out.push("y".repeat(s.max + 1), "y".repeat(s.max)); break;
    case "identifier": out.push("x".repeat(129)); break;
    default: break;
  }
  return out;
}

function run(fn: () => unknown): { text: string } | { err: string } {
  try {
    const value = fn();
    // The exact output text of the TypeScript encoder (`JSON.stringify`): the Rust test compares these bytes.
    return { text: value === undefined ? "null" : JSON.stringify(value) };
  } catch (error) {
    return { err: error instanceof Error ? error.message : String(error) };
  }
}
const dedupe = (items: unknown[]): unknown[] => { const seen = new RealMap<string, unknown>(); for (const i of items) seen.set(JSON.stringify(i) ?? "undefined", i); return [...seen.values()]; };
const MAX_CASES = 45;
function pickCases(items: unknown[]): unknown[] {
  const unique = dedupe(items).filter((i) => i !== undefined);
  if (unique.length <= MAX_CASES) return unique;
  const out: unknown[] = []; const step = unique.length / MAX_CASES;
  for (let i = 0; i < MAX_CASES; i++) out.push(unique[Math.floor(i * step)]);
  return out;
}

// Routes that answer with the response codec of another route (`{ request, response: other.response }`).
const BRANCH_LINK = { op: "fields", required: { sourceTaskId: { op: "nullable", inner: { op: "identifier" } }, sourceTitle: { op: "nullable", inner: { op: "string", max: 120 } }, sourceMessageId: { op: "identifier" }, throughMessageId: { op: "identifier" } }, optional: {} };
const RESPONSE_FROM: Record<string, string> = {
  "/v1/agent-tasks/from-queued-message": "/v1/agent-tasks/start",
  "/v1/agent-threads/start-with-files": "/v1/agent-tasks/start",
  "/v1/agent-threads/send-with-files": "/v1/agent-tasks/send",
  "/v1/agent-threads/send-reply": "/v1/agent-tasks/send",
  "/v1/workflows/github/run-last-event": "/v1/workflows/start-run",
  "/v1/host/update/status": "/v1/admin/host/update/status",
  "/v1/host/update/check": "/v1/admin/host/update/check",
  "/v1/host/update/start": "/v1/admin/host/update/start",
};
function responseOf(path: string): any {
  if (path === "/v1/agent-threads/branch") return { schema: { op: "withField", inner: all.get("/v1/agent-tasks/start").resD, key: "branch", value: BRANCH_LINK, message: "Invalid agent thread branch." } };
  const from = RESPONSE_FROM[path];
  return from ? all.get(from)?.resD : undefined;
}
// ---- main
const schemas: Record<string, object> = {};
const fixtures: Record<string, Record<string, unknown>> = {};
const claimed = new Set<string>();
const routeGroup: Record<string, string> = {};
for (const [group, pattern] of GROUPS) {
  const routes = [...all.keys()].filter((p) => pattern.test(p) && !claimed.has(p)).sort();
  for (const p of routes) claimed.add(p);
  fixtures[group] = {};
  for (const path of routes) {
    const c = all.get(path);
    if (HAND_PORTED.has(path)) continue;
    if (!(c.reqD ?? c.request?.schema) || !(c.resD ?? responseOf(path))) { customRoutes.push(path); continue; }
    const before = missing.length;
    const request = toSchema(c.reqD ?? c.request, `${path} REQ`);
    const response = toSchema(c.resD ?? responseOf(path), `${path} RES`);
    if (missing.length > before) { pending.push(path); continue; }
    schemas[path] = { request, response };
    (routeGroup[path] = group);
    const real = optionalRouteCodec(path);
    if (!real) throw new Error(`${path}: no real codec`);
    const reqCases = pickCases([...sample(request).flatMap((v) => [v, ...mutations(request, v).slice(0, 45)]), null, [], "x", 1]);
    const resCases = pickCases([...sample(response).flatMap((v) => [v, ...mutations(response, v).slice(0, 45)]), null, [], "x", 1]);
    const envelope: unknown[] = [{ error: "x" }, { error: "x", code: "c" }, { error: "x", code: "c".repeat(129) }, { error: 5 }, {}, null, { code: "c" }];
    fixtures[group][path] = {
      request: reqCases.map((input) => ({ input, result: run(() => real.request(input)) })),
      response: [
        ...resCases.map((input) => ({ status: 200, input, result: run(() => real.response(200, input)) })),
        ...resCases.slice(0, 6).map((input) => ({ status: 204, input, result: run(() => real.response(204, input)) })),
        ...envelope.flatMap((input) => [400, 403, 500].map((status) => ({ status, input, result: run(() => real.response(status, input)) }))),
      ],
    };
  }
}
if (customRoutes.length) console.log("hand-written codecs (not table driven):", customRoutes.join(" "));
if (missing.length) {
  console.log(`${pending.length} routes wait for hand descriptions in wire-leaves.ts (leaf, first path):`);
  const seen = new Set<string>();
  for (const path of missing) { const key = path.replace(/ .*/, ""); if (!seen.has(key) || process.env.ALL) console.log("  ", path, "::", process.env.SRC ? missingSource.get(path) : ""); seen.add(key); }
  writeFileSync(join(root, "crates/team/data/wire-pending.txt"), `${pending.join("\n")}\n`);
}
writeFileSync(dataOut, `${JSON.stringify(schemas)}\n`);
let cases = 0;
for (const [group, data] of Object.entries(fixtures)) {
  if (!Object.keys(data).length) continue;
  writeFileSync(join(fixtureOut, `wire-${group}.json`), `${JSON.stringify(data)}\n`);
  for (const v of Object.values(data) as any[]) cases += v.request.length + v.response.length;
  console.log("wrote wire-" + group + ".json", Object.keys(data).length, "routes");
}
console.log("cases", cases, "routes", Object.keys(schemas).length);
rmSync(temp, { recursive: true, force: true });
