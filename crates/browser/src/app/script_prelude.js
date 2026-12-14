// The prelude of the `run_script` sandbox: `PRELUDE` of src/backend/browser-script.ts (keep the two the same).
const __with = (step, options) => {
  const { timeout, ...rest } =
    typeof options === "number" ? { timeoutMs: options } : options !== null && typeof options === "object" ? options : {};
  return { ...step, ...(timeout === undefined || rest.timeoutMs !== undefined ? {} : { timeoutMs: timeout }), ...rest };
};
const __waitFields = { text: "text", url: "url", state: "state", selector: "target", css: "target" };
const __waitWords = new Set(["page", "load", "domcontentloaded", "networkidle"]);
const __presenceWords = new Set(["present", "exists", "appear", "appears"]);
const __selectorLike = (value) => /^(?:[#.[*]|[a-z][\w-]*(?:[#.[:]|\s*[>~+]))/.test(value);
const __target = (target) => {
  if (target.nth !== undefined) return target;
  for (const [name, pick] of [["nth", (index) => index], ["first", () => 0]])
    Object.defineProperty(target, name, { value: (index) => ({ ...target, nth: pick(index) }), configurable: true });
  return target;
};
const __nth = (options) => (options !== null && typeof options === "object" && options.nth !== undefined ? { nth: options.nth } : {});
globalThis.css = (selector, options) =>
  __target({ kind: "css", selector, ...(typeof options === "number" ? { nth: options } : __nth(options)) });
globalThis.role = (role, name, exact) => {
  const nth = { ...__nth(name), ...__nth(exact) };
  if (name !== null && typeof name === "object") {
    exact = name.exact ?? exact;
    name = name.name;
  }
  if (exact !== null && typeof exact === "object") exact = exact.exact;
  return __target({ kind: "role", role, ...(name === undefined ? {} : { name }), ...(exact === undefined ? {} : { exact }), ...nth });
};
globalThis.text = (text, exact) => {
  const nth = __nth(exact);
  if (exact !== null && typeof exact === "object") exact = exact.exact;
  return __target({ kind: "text", text, ...(exact === undefined ? {} : { exact }), ...nth });
};
globalThis.step = async (step) => {
  const result = await __step(JSON.stringify(step));
  return result === undefined ? undefined : JSON.parse(result);
};
globalThis.navigate = (url, options) =>
  step(__with(
    typeof url === "string" || url instanceof URL ? { action: "navigate", url: String(url) } : { action: "navigate", ...url },
    options,
  ));
globalThis.click = (target, options) => step(__with({ action: "click", target }, options));
globalThis.type = (target, text, options) =>
  step(__with({ action: "type", ...(target == null ? {} : { target }), text }, options));
globalThis.press = (key, target, options) =>
  step(__with({ action: "press", key, ...(target == null ? {} : { target }) }, options));
globalThis.hover = (target, options) => step(__with({ action: "hover", target }, options));
globalThis.scroll = (deltaY, target, options) =>
  step(__with({ action: "scroll", deltaY, ...(target == null ? {} : { target }) }, options));
globalThis.selectOption = (target, values, options) =>
  step(__with({ action: "select_option", target, values: [].concat(values) }, options));
globalThis.setChecked = (target, checked = true, options) =>
  step(__with({ action: "set_checked", target, checked }, options));
globalThis.sleep = (ms) =>
  step({ action: "sleep", ms: Math.max(0, Math.min(Math.round(Number(ms) || 0), 25000)) });
let __timer = 0;
const __cancelled = new Set();
globalThis.setTimeout = (callback, ms, ...args) => {
  const id = ++__timer;
  sleep(ms).then(() => { if (!__cancelled.delete(id)) callback(...args); });
  return id;
};
globalThis.clearTimeout = (id) => { __cancelled.add(id); };
globalThis.waitFor = (condition, options, more) => {
  if (typeof condition === "number") return sleep(condition);
  if (typeof condition === "string" && typeof options === "string") {
    if (__waitFields[condition] === undefined && (options === "visible" || options === "attached"))
      return waitFor({ target: css(condition) }, more);
    if (__waitFields[condition] === undefined && (options === "hidden" || options === "detached"))
      return __pollPage(
        "() => { const element = document.querySelector(" + JSON.stringify(condition) + ");" +
          " return !element || element.getClientRects().length === 0 || getComputedStyle(element).visibility === 'hidden'; }",
        more,
      );
    if (__waitFields[condition] === undefined && __presenceWords.has(options.toLowerCase()))
      return waitFor(__selectorLike(condition) ? { target: css(condition) } : condition, more);
    if (__waitFields[condition] === undefined && __waitWords.has(options.toLowerCase())) return waitFor(condition, more);
    const [name, value] = __waitFields[condition] === undefined ? [options, condition] : [condition, options];
    const field = __waitFields[name];
    if (field === undefined) throw new Error('waitFor takes waitFor("text"), waitFor(selector, "visible" | "hidden"), waitFor({ text | url | target | state }), or waitFor(() => condition).');
    return waitFor(field === "target" ? { target: css(value) } : { [field]: value }, more);
  }
  if (typeof condition === "function") {
    const { timeoutMs: requested = 10000 } = __with({}, options);
    const timeoutMs = Math.min(requested, 25000);
    if (/(?<![.\w$])(?:evaluate|snapshot|step)\s*\(/.test(String(condition)))
      return (async () => {
        const end = Date.now() + timeoutMs;
        while (!(await condition())) {
          if (Date.now() >= end) throw new Error("waitFor condition timed out.");
          await sleep(1000);
        }
        return true;
      })();
    return __pollPage(String(condition), options);
  }
  const fields = typeof condition === "string" ? { text: condition }
    : typeof condition?.kind === "string" ? { target: condition } : { ...condition };
  if (fields.selector !== undefined) {
    fields.target = fields.selector;
    delete fields.selector;
  }
  return step({ action: "wait_for", ...__with(fields, options) });
};
const __pollPage = (source, options) => {
  const { timeoutMs: requested = 10000 } = __with({}, options);
  const timeoutMs = Math.min(requested, 25000);
  return evaluate(
    "new Promise((resolve, reject) => { const end = Date.now() + " + timeoutMs + "; const check = async () => {" +
      " try { if (await (" + source + ")()) return resolve(true); } catch (error) { return reject(error); }" +
      " if (Date.now() >= end) return reject(new Error('waitFor condition timed out.'));" +
      " setTimeout(check, 100); }; check(); })",
    { timeoutMs: timeoutMs + 5000 },
  );
};
globalThis.evaluate = (expression, options) =>
  step(__with({
    action: "evaluate",
    expression: typeof expression === "function" ? "(" + String(expression) + ")()" : expression,
  }, options));
globalThis.snapshot = () => step({ action: "snapshot" });
globalThis.log = (...values) =>
  __log(values.map((value) => (typeof value === "string" ? value : JSON.stringify(value))).join(" "));
globalThis.console = { log, info: log, warn: log, error: log };
const __parseUrl = (input, base, field, value) => {
  const parsed = __url(String(input), base === undefined ? undefined : String(base), field, value === undefined ? undefined : String(value));
  if (parsed === undefined) throw new TypeError("Invalid URL: " + String(field === undefined ? input : value));
  return JSON.parse(parsed);
};
const __formEncode = (text) =>
  encodeURIComponent(text).replace(/[!'()~]/g, (c) => "%" + c.charCodeAt(0).toString(16).toUpperCase()).replace(/%20/g, "+");
const __formDecode = (text) => {
  const spaced = text.replace(/\+/g, " ");
  try { return decodeURIComponent(spaced); } catch { return spaced; }
};
const __formParse = (text) =>
  text.replace(/^\?/, "").split("&").filter((part) => part !== "").map((part) => {
    const at = part.indexOf("=");
    return at < 0 ? [__formDecode(part), ""] : [__formDecode(part.slice(0, at)), __formDecode(part.slice(at + 1))];
  });
const __paramEntries = new WeakMap();
const __paramOwners = new WeakMap();
const __urlStates = new WeakMap();
const __urlParams = new WeakMap();
const __paramsChanged = (params) => {
  const owner = __paramOwners.get(params);
  if (owner) owner.search = params.toString();
};
globalThis.URLSearchParams = class URLSearchParams {
  constructor(init = "") {
    __paramEntries.set(this,
      typeof init === "string" ? __formParse(init)
      : init instanceof URLSearchParams ? [...init]
      : Array.isArray(init) ? init.map(([name, value]) => [String(name), String(value)])
      : init !== null && typeof init === "object" ? Object.entries(init).map(([name, value]) => [name, String(value)])
      : __formParse(String(init)));
  }
  get size() { return __paramEntries.get(this).length; }
  append(name, value) { __paramEntries.get(this).push([String(name), String(value)]); __paramsChanged(this); }
  delete(name) { __paramEntries.set(this, __paramEntries.get(this).filter(([key]) => key !== String(name))); __paramsChanged(this); }
  get(name) { const found = __paramEntries.get(this).find(([key]) => key === String(name)); return found ? found[1] : null; }
  getAll(name) { return __paramEntries.get(this).filter(([key]) => key === String(name)).map(([, value]) => value); }
  has(name) { return __paramEntries.get(this).some(([key]) => key === String(name)); }
  set(name, value) {
    const entries = __paramEntries.get(this);
    const at = entries.findIndex(([key]) => key === String(name));
    if (at < 0) entries.push([String(name), String(value)]);
    else __paramEntries.set(this, [...entries.slice(0, at + 1).map((entry, index) => (index === at ? [entry[0], String(value)] : entry)), ...entries.slice(at + 1).filter(([key]) => key !== String(name))]);
    __paramsChanged(this);
  }
  sort() { __paramEntries.get(this).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)); __paramsChanged(this); }
  forEach(callback, thisArg) { for (const [name, value] of this) callback.call(thisArg, value, name, this); }
  keys() { return __paramEntries.get(this).map(([name]) => name)[Symbol.iterator](); }
  values() { return __paramEntries.get(this).map(([, value]) => value)[Symbol.iterator](); }
  entries() { return __paramEntries.get(this).map(([name, value]) => [name, value])[Symbol.iterator](); }
  [Symbol.iterator]() { return this.entries(); }
  toString() { return __paramEntries.get(this).map(([name, value]) => __formEncode(name) + "=" + __formEncode(value)).join("&"); }
};
const __setUrl = (url, state) => {
  __urlStates.set(url, state);
  __paramEntries.set(__urlParams.get(url), __formParse(state.search));
};
globalThis.URL = class URL {
  constructor(input, base) {
    const params = new URLSearchParams();
    __paramOwners.set(params, this);
    __urlParams.set(this, params);
    __setUrl(this, __parseUrl(input, base));
  }
  static canParse(input, base) {
    try { __parseUrl(input, base); return true; } catch { return false; }
  }
  get origin() { return __urlStates.get(this).origin; }
  get searchParams() { return __urlParams.get(this); }
  toString() { return this.href; }
  toJSON() { return this.href; }
};
const __urlFields = ["href", "protocol", "username", "password", "host", "hostname", "port", "pathname", "search", "hash"];
for (const field of __urlFields) {
  Object.defineProperty(URL.prototype, field, {
    get() { return __urlStates.get(this)[field]; },
    set(value) { __setUrl(this, __parseUrl(this.href, undefined, field, value)); },
  });
}
const __readOnlyLocation = () => {
  throw new TypeError("location is read-only in the script: call await navigate(url).");
};
const __tabUrl = () => {
  const href = __location();
  if (href === undefined) throw new Error("The tab has no address.");
  return new URL(href);
};
const __locationObject = { assign: __readOnlyLocation, replace: __readOnlyLocation, reload: __readOnlyLocation };
for (const field of [...__urlFields, "origin"]) {
  Object.defineProperty(__locationObject, field, { get: () => __tabUrl()[field], set: __readOnlyLocation });
}
__locationObject.toString = () => __tabUrl().href;
Object.defineProperty(globalThis, "location", { get: () => __locationObject, set: __readOnlyLocation });
