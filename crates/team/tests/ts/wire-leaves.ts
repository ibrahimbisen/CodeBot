// Hand-written descriptions of the leaf checks that the TypeScript codecs build as closures
// (`(value) => { if (...) throw ... }`). Key: "<route> <REQ|RES><path>", the first place a function is used;
// the same function object elsewhere gets the same description. The conformance run replays thousands of
// generated inputs against the real TypeScript decoder, so a wrong description fails the Rust test.
const hexColor = (message: string) => ({ op: "regex", pattern: "^#[0-9a-f]{6}$", message });
const int = (min: number, max: number, message: string) => ({ op: "int", min, max, message });
const colorRequest = (message: string, color: object) => ({
  op: "exactKeys",
  names: ["agentId", "color"],
  message,
  inner: { op: "fields", required: { agentId: { op: "identifier" }, color: { op: "nullable", inner: color } }, optional: {} },
});

export const LEAVES: Record<string, object> = {
  "/v1/admin/host/voice-model RES.models[].progress[]": { op: "num", min: 0, max: 100, message: "Invalid admin progress." },
  "/v1/admin/host/signal-home RES.preferred[]": { op: "regex", pattern: "^[a-z0-9-]{1,32}$", message: "Invalid admin identifier." },
  "/v1/admin/host/turn-limits RES.turnLimit[]": { op: "literalOr", literal: "unlimited", inner: int(1, 128, "Invalid turn limit.") },
  "/v1/admin/host/turn-limits RES.automaticTurnLimit[]": int(1, 1024, "Invalid turn limit."),
  "/v1/admin/host/turn-limits RES.agentTaskLimit[]": int(1, 64, "Invalid turn limit."),
  "/v1/admin/host/turn-limits RES.defaultAgentTaskLimit": int(1, 64, "Invalid turn limit."),
  "/v1/admin/host/appearance REQ.appearance[].color[]": hexColor("Invalid admin colour."),
  "/v1/usage-credits/list RES.accounts[].accountId": { op: "regex", pattern: "^(?:default|a[0-9a-f]{16})$", message: "Invalid provider account." },
  "/v1/agent-colors RES.agents[].color": hexColor("Invalid agent color."),
  "/v1/agent-colors/set REQ": colorRequest("Invalid agent color request.", hexColor("Invalid agent color.")),
  "/v1/chat-colors RES.agents[].color": hexColor("Invalid chat color."),
  "/v1/channels/people/set REQ.people[]?since": { op: "literalOr", literal: "start", inner: int(0, Number.MAX_SAFE_INTEGER, "Invalid chat position.") },
  "/v1/chat-colors/set REQ": colorRequest("Invalid chat color request.", hexColor("Invalid chat color.")),
};

// ---- leaves found by the text of their closure (the same closure source appears in many routes)
const lastMessage = (src: string) => [...src.matchAll(/Error\("([^"]*)"\)/g)].pop()?.[1] ?? "";
import { SAMPLES } from "./adapter-samples";
const sampleOf = (path: string, kind: "res" | "req") => (SAMPLES.find((x) => x.path.endsWith(path) && x.kind === kind && x.method === "GET")?.value ?? null) as any;
const snapshotBase = sampleOf("/conversation", "res");
const searchBase = sampleOf("/messages/search", "res");
const convVariants = (): unknown[] => {
  const base = snapshotBase;
  const first = base.messages[0];
  const plan = { explanation: null, steps: [{ id: "1", text: "t", status: "pending" }, { id: "2", text: "u", activeText: "v", status: "inProgress" }] };
  return [
    base, { ...base, readState: undefined }, { ...base, messages: [] }, { ...base, extra: 1 }, { ...base, agentId: "" }, { ...base, revision: -1 }, { ...base, messages: [{ ...first, plan }] },
    { ...base, messages: [{ ...first, plan: { explanation: 1, steps: [] } }] }, { ...base, messages: [{ ...first, plan: { ...plan, steps: [{ id: "", text: "t", status: "pending" }] } }] },
    { ...base, messages: [{ ...first, senderMember: { id: "m1", name: "Ann" } }] }, { ...base, messages: [{ ...first, senderMember: { id: "", name: "Ann" } }] }, { ...base, messages: [{ ...first, senderMember: null }] },
    { ...base, messages: [{ ...first, exchange: { ...first.exchange, expectsReply: true } }] }, { ...base, messages: [{ ...first, exchange: { ...first.exchange, expectsReply: "yes" } }] },
    { ...base, references: { m9: first } }, null, [], "x",
  ];
};
const searchVariants = (): unknown[] => {
  const b = searchBase;
  const row = b.results[0];
  return [
    { ...b, results: [{ ...row, taskId: null }] }, { ...b, results: [{ ...row, taskId: "t1" }] }, { ...b, results: [{ ...row }] }, { ...b, results: [{ ...row, taskId: 5 }] }, { ...b, results: [{ ...row, taskId: "" }] },
    { ...b, results: [] }, { ...b, results: [1] }, { ...b, total: -1 }, { ...b, nextCursor: 5 }, { ...b, results: Array.from({ length: 101 }, () => ({ ...row, taskId: null })) },
    { ...b, results: Array.from({ length: 100 }, () => ({ ...row, taskId: null })) }, null, [], "x",
  ];
};
const native = (name: string, message: string, samples: unknown[] = [], extra: object = {}) => ({ op: "native", name, message, samples, ...extra });
const check = (kind: "num" | "str", message: string, extra: object) => ({ op: "check", kind, message, ...extra });
const idLike = ["id-1", "x".repeat(128), "x".repeat(129), "", 5, null, true, {}];
const lengthText = (n: number) => "x".repeat(n);
const tab = { id: "t1", url: "https://a.example", title: "T", active: true };
const image = "QUJD";

export function bySource(src: string): object | null {
  const message = lastMessage(src);
  const has = (text: string) => src.includes(text);
  if (has("settingId(id); return [id, value(entry)]")) return native("sessionOverrides", message, [{}, { a: true }, { a: "x", b: false }, { "": 1 }, { a: 1 }, { [lengthText(257)]: true }, { "1": "x", z: "y" }, Object.fromEntries(Array.from({ length: 64 }, (_, i) => [`k${i}`, i % 2 === 0])), Object.fromEntries(Array.from({ length: 65 }, (_, i) => [`k${i}`, true]))]);
  if (has('input.type !== "boolean" && input.type !== "select"')) {
    const base = { id: "a", name: "A" };
    return native("sessionOption", message, [{ ...base, type: "boolean", currentValue: true }, { ...base, type: "boolean", currentValue: 1 }, { ...base, type: "select", currentValue: "x", options: [] }, { ...base, type: "select", currentValue: "x", options: [{ value: "v", name: "n" }, { value: "w", name: "m", description: "d", group: "g" }] }, { ...base, type: "select", currentValue: "x", options: [{ value: "v" }] }, { ...base, type: "select", currentValue: "x" }, { ...base, description: "d", category: "c", type: "select", currentValue: "", options: [] }, { ...base, type: "other" }, { id: "", name: "A", type: "boolean", currentValue: false }, { name: "A", type: "boolean", currentValue: false }, { ...base, extra: 1, type: "boolean", currentValue: false }, { ...base, type: "select", currentValue: "x", options: Array.from({ length: 4097 }, () => ({ value: "v", name: "n" })) }]);
  }
  if (has('typeof input === "boolean" ? input : string(4096)(input)')) return native("sessionValue", "Invalid admin text.", [true, false, "x", "", lengthText(4096), lengthText(4097), 1, null]);
  if (has("const value = count(input); if (typeof value !== \"number\" || value < 1 || value > SECTION_LIMIT + 2)")) return native("countRange", message, [1, 102, 103, 0, 50, -1, 1.5, "1"], { min: 1, max: 102 });
  if (has("const decoded = count(value); if (typeof decoded !== \"number\" || decoded < 1 || decoded > 65535)")) return native("countRange", message, [1, 65535, 65536, 0, 80, -1, 1.5], { min: 1, max: 65535 });
  if (has('nullable(string(64))(input); if (value === ""')) return native("pinsTime", message, [null, "2020-01-01", "2020-01-01T00:00:00Z", "", "nope", "Jan 5", "Thu, 01 Jan 1970 00:00:00 GMT", lengthText(65), 5]);
  if (has("isRequestId(value)") || has('typeof value === "number" && Number.isFinite(value)) return value')) return native("requestId", message, [5, 0, -1.5, "a", "x".repeat(128), "x".repeat(129), "", null, true, {}, [1]]);
  if (has("isCreditsHoldCalls(value)")) return check("num", message, { numeric: "isSafeInteger", min: 0, max: 1000 });
  if (has("isCreditsHoldAmount(value)")) return check("num", message, { numeric: "isFinite", min: 0, max: 1_000_000_000 });
  if (has("isCreditMediaModelId(value)")) return check("str", message, { regex: "^[a-z0-9][a-z0-9.-]{0,79}$", regexFlags: "" });
  if (has("isCreditMediaSpecValue(value)")) return check("str", message, { regex: "^[A-Za-z0-9:.]{1,16}$", regexFlags: "" });
  if (has("isCreditAmount(value)")) return native("creditAmount", message, [0, 1, 1.5, 0.1, 0.25, 0.30000000000000004, -1, 12345.6, 1e300, 1e15, 9007199254740991, "1", null]);
  if (has("isBrowserAgentTabLimit(value)")) return check("num", message, { numeric: "isInteger", min: 1, max: 20 });
  if (has("isWireTokens(value)")) return check("num", message, { numeric: "isSafeInteger", min: 100_000, max: 1_000_000 });
  if (has("isMediaApprovalCredits(value)")) return check("num", message, { numeric: "isSafeInteger", min: 0, max: 100_000 });
  if (has("/[\\p{Cc}\\p{Zl}\\p{Zp}]/u.test(trimmed)")) return native("threadTitle", message, ["Title", "  padded  ", "", "   ", lengthText(120), lengthText(121), " " + lengthText(120) + " ", "a\u0000b", "a\u007fb", "a\u0085b", "a\u2028b", "a\u2029b", "a\u00a0b", "\u00a0x\u00a0", "\ufeffx", "\u200bx", "e\u0301", 5, null]);
  if (has("isProviderAwareConversationSnapshot(wire)") || has("read(200, input)")) return native("agentTaskConversation", "Invalid agent task conversation.", convVariants());
  if (has("Invalid thread message search page.") && has("projectProviderAwareConversationSearch")) return native("threadSearchPage", "Invalid thread message search page.", searchVariants());
  if (has('"/v1/agents/channel/routines"')) return native("releasedSchedule", "Invalid Team protocol v1 HTTP request.", [{ kind: "hourly", minute: 5 }, { kind: "daily", time: "09:30" }, { kind: "weekly", weekday: 7, time: "09:30" }, { kind: "custom", expression: "* * * * *" }, { kind: "custom", expression: "" }, { kind: "advanced", months: [1], days: { kind: "every-day" }, time: { kind: "at-time", time: "10:10" } }, { kind: "bogus" }, { kind: "hourly", minute: 5, extra: 1 }, null, "x", 5, [], {}]);
  if (has("Invalid server safe mode request")) return native("safeMode", message, [null, {}, { a: 1 }, [], "x", 0, false]);
  if (has("const pointer = string(2048)(value)")) return native("eventPointer", message, ["", "/a/b", "/a~0b", "/a~1b", "/a~2b", "/a~", "~0", "a", "/", lengthText(2048), "/" + lengthText(2047), "/" + lengthText(2048), 5]);
  if (has('value === null || typeof value === "string" || typeof value === "boolean"')) return native("eventValue", message, [null, "x", true, false, 0, -1.5, 1e300, {}, [], undefined]);
  if (has("Object.keys(value).length > 16")) return native("crmDetails", message, [{}, { a: 1 }, { a: null, b: "x" }, { a: true }, { a: [] }, { [lengthText(48)]: 1 }, { [lengthText(49)]: 1 }, { a: lengthText(4000) }, { a: lengthText(4001) }, Object.fromEntries(Array.from({ length: 16 }, (_, i) => [`k${i}`, i])), Object.fromEntries(Array.from({ length: 17 }, (_, i) => [`k${i}`, i])), { "2": 1, b: 2, "1": 3 }, [], null]);
  if (has('value.ok === !1) return fields({ ok: boolean, conflict: oneOf("revision") })')) return native("crmApply", message, [{ ok: false, conflict: "revision" }, { ok: false, conflict: "x" }, { ok: false }, { ok: true, id: "a" }, { ok: true, id: null }, { ok: true }, { ok: 1 }, {}, null, { ok: false, conflict: "revision", extra: 1 }]);
  if (has("Invalid browser data clear request")) return native("clearTarget", message, [{ profileId: "0123456789abcdef0123456789abcdef" }, { agentId: "a" }, {}, { profileId: "0123456789abcdef0123456789abcdef", agentId: "a" }, { profileId: "bad" }, { agentId: "" }, { agentId: "a", extra: 1 }, [], null]);
  if (has("Invalid browser HTTP sign-in answer")) return native("httpSignInAnswer", message, [{ tabId: "t", cancel: true }, { tabId: "t", cancel: false }, { tabId: "t", username: "u", password: "p" }, { tabId: "t", username: "u" }, { tabId: "t", cancel: true, username: "u" }, { tabId: "t", username: lengthText(1025), password: "p" }, { tabId: "t", username: "u", password: lengthText(4097) }, { tabId: "t", username: "u", password: "p", extra: 1 }, { cancel: true }, [], null, 5]);
  if (has("decodeBrowserPermissionAnswer(value)")) {
    const a = { tabId: "t", requestId: "r", allow: true };
    return native("permissionAnswer", "Invalid browser permission answer.", [a, { ...a, always: true }, { ...a, always: false }, { ...a, always: 1 }, { ...a, allow: false, always: true }, { ...a, allow: false }, { ...a, allow: false, location: { latitude: 1, longitude: 2, accuracyMeters: null } }, { ...a, location: { latitude: 1, longitude: 2, accuracyMeters: null } }, { ...a, location: { latitude: 91, longitude: 2, accuracyMeters: null } }, { ...a, location: { latitude: 90, longitude: -180, accuracyMeters: 100000 } }, { ...a, location: { latitude: 90, longitude: -180, accuracyMeters: 100001 } }, { ...a, location: { latitude: 1, longitude: 2 } }, { ...a, location: { latitude: 1, longitude: 2, accuracyMeters: 5, x: 1 } }, { ...a, location: null }, { ...a, location: "x" }, { ...a, extra: 1 }, { ...a, tabId: "" }, { tabId: "t", requestId: "r" }, { ...a, allow: "yes" }, [], null]);
  }
  if (has("const decoded = storageFields(input)")) {
    const e = [{ name: "n", value: "v" }];
    return native("signInStorage", "Invalid browser sign-in storage.", [{ origin: "https://a.example", entries: e }, { origin: "http://a.example:8080", entries: [] }, { origin: "https://A.example", entries: e }, { origin: "https://a.example/", entries: e }, { origin: "ftp://a.example", entries: e }, { origin: "nope", entries: e }, { origin: "", entries: e }, { origin: "https://a.example:443", entries: e }, { origin: "https://a.example", entries: [{ name: lengthText(131072), value: lengthText(131072) }] }, { origin: "https://a.example", entries: [{ name: lengthText(131072), value: lengthText(131073) }] }, { origin: "https://a.example", entries: [{ name: "n" }] }, { origin: "https://a.example" }, { origin: lengthText(301), entries: [] }, [], null]);
  }
  if (has("function decodeClientBrowserPresence")) return native("clientPresence", message || "Invalid client browser value.", [{ sharing: true, tabs: [] }, { sharing: false, tabs: [tab] }, { sharing: true, tabs: [{ ...tab, id: "bad id" }] }, { sharing: true, tabs: [{ ...tab, id: lengthText(65) }] }, { sharing: true, tabs: [{ ...tab, id: "" }] }, { sharing: true, tabs: [{ ...tab, active: 1 }] }, { sharing: true, tabs: [{ ...tab, url: lengthText(8193) }] }, { sharing: true, tabs: [{ ...tab, title: lengthText(501) }] }, { sharing: true, tabs: Array.from({ length: 50 }, () => tab) }, { sharing: true, tabs: Array.from({ length: 51 }, () => tab) }, { sharing: 1, tabs: [] }, { sharing: true }, { sharing: true, tabs: [], extra: 1 }, [], null]);
  if (has("function decodeClientBrowserAnswer")) {
    const result = { text: "t", image: null, tab: null };
    return native("clientAnswer", "Invalid client browser value.", [{ id: "i", ok: true, result }, { id: "i", ok: true, result: { ...result, image } }, { id: "i", ok: true, result: { ...result, image: "QUJD==" } }, { id: "i", ok: true, result: { ...result, image: "QUJD===" } }, { id: "i", ok: true, result: { ...result, image: "=" } }, { id: "i", ok: true, result: { ...result, image: "" } }, { id: "i", ok: true, result: { ...result, image: "a b" } }, { id: "i", ok: true, result: { ...result, tab } }, { id: "i", ok: true, result: { ...result, tab: { ...tab, id: "!" } } }, { id: "i", ok: true, result: { ...result, text: lengthText(64001) } }, { id: "i", ok: true, result: { text: "t" } }, { id: "i", ok: true }, { id: "i", ok: false, error: "e", code: "denied" }, { id: "i", ok: false, error: "e", code: "timeout" }, { id: "i", ok: false, error: "e", code: "other" }, { id: "i", ok: false, error: lengthText(2001), code: "failed" }, { id: "i", ok: false, code: "failed" }, { id: "i", ok: 1 }, { id: "", ok: false, error: "e", code: "failed" }, { id: lengthText(129), ok: false, error: "e", code: "failed" }, [], null]);
  }
  if (has('const match = /^(\\d{4})-(\\d{2})-(\\d{2})$/')) return native("routineDate", message, ["2020-01-01", "2020-02-29", "2021-02-29", "2020-02-30", "2020-04-31", "2020-12-31", "2020-00-10", "2020-13-01", "2020-01-00", "2020-01-32", "0099-01-01", "0100-01-01", "0000-01-01", "9999-12-31", "2020-1-1", "2020-01-01 ", "x", "", 5, null, "2100-02-29", "2000-02-29", "1900-02-29"]);
  if (has("entries.length > 32 || entries.some(([name]) => !name.length || name.length > 64)")) {
    const valueMessage = message.includes("step settings") ? "Invalid workflow step setting." : "Invalid workflow field.";
    return native("fieldMap", message, [{}, { a: true }, { a: 1, b: "x", c: false }, { a: null }, { a: [] }, { a: {} }, { "": 1 }, { [lengthText(64)]: 1 }, { [lengthText(65)]: 1 }, { a: lengthText(20000) }, { a: lengthText(20001) }, Object.fromEntries(Array.from({ length: 32 }, (_, i) => [`k${i}`, i])), Object.fromEntries(Array.from({ length: 33 }, (_, i) => [`k${i}`, i])), { "2": 1, b: 2, "1": 3 }, [], null, "x"], { valueMessage });
  }
  return null;
}
