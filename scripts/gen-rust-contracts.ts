// Generates crates/contracts/src/generated.rs from packages/contracts/src/ipc-endpoints.ts.
// Usage: bun scripts/gen-rust-contracts.ts [--check] [--groups a,b,c]
// --check exits 1 when the checked-in file differs from the generated text (drift check for CI).
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import ts from "@typescript/typescript6";

const tsApi = ts;
// `TypeFlags.Primitive` is internal (not in the declarations); this is its definition (equal to it in TypeScript 6.0).
const PRIMITIVE_FLAGS: number =
  tsApi.TypeFlags.StringLike |
  tsApi.TypeFlags.NumberLike |
  tsApi.TypeFlags.BigIntLike |
  tsApi.TypeFlags.BooleanLike |
  tsApi.TypeFlags.EnumLike |
  tsApi.TypeFlags.ESSymbolLike |
  tsApi.TypeFlags.VoidLike |
  tsApi.TypeFlags.Null;

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const OUTPUT = join(root, "crates/contracts/src/generated.rs");
const ENTRY = join(root, "packages/contracts/src/ipc-endpoints.ts");
const DEFAULT_GROUPS = ["providers", "explorer", "app"];

const args = process.argv.slice(2);
const check = args.includes("--check");
const groupsFlag = args.indexOf("--groups");
const groups = groupsFlag >= 0 ? (args[groupsFlag + 1] ?? "").split(",").filter(Boolean) : DEFAULT_GROUPS;

const configPath = join(root, "packages/contracts/tsconfig.json");
const config = tsApi.readConfigFile(configPath, tsApi.sys.readFile);
const parsed = tsApi.parseJsonConfigFileContent(config.config, tsApi.sys, dirname(configPath));
const program = tsApi.createProgram({
  rootNames: [ENTRY],
  options: { ...parsed.options, noEmit: true, incremental: false },
});
const checker = program.getTypeChecker();
const entrySource = program.getSourceFile(ENTRY);
if (!entrySource) throw new Error(`Cannot load ${ENTRY}`);
// biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
const endpointsSymbol = checker.getSymbolAtLocation(entrySource)?.exports?.get("IPC_ENDPOINTS" as ts.__String);
if (!endpointsSymbol) throw new Error("IPC_ENDPOINTS is not exported.");
const endpointsType = checker.getTypeOfSymbol(endpointsSymbol);

const unsupported: string[] = [];
function note(path: string, reason: string): void {
  const line = `${path}: ${reason}`;
  if (!unsupported.includes(line)) unsupported.push(line);
}

// ---------- Rust model ----------
type Field = { json: string; rust: string; ty: string; optional: boolean };
type Decl =
  | { kind: "struct"; name: string; fields: Field[]; doc: string }
  | { kind: "enum"; name: string; variants: { json: string; rust: string }[]; doc: string }
  | { kind: "tagged"; name: string; tag: string; variants: { json: string; rust: string; ty: string }[]; doc: string }
  | { kind: "alias"; name: string; ty: string; doc: string };

const decls = new Map<string, Decl>();
const byType = new Map<ts.Type, string>();
const usedNames = new Map<string, ts.Type>();

const RUST_KEYWORDS = new Set([
  "as",
  "break",
  "const",
  "continue",
  "crate",
  "else",
  "enum",
  "extern",
  "false",
  "fn",
  "for",
  "if",
  "impl",
  "in",
  "let",
  "loop",
  "match",
  "mod",
  "move",
  "mut",
  "pub",
  "ref",
  "return",
  "self",
  "Self",
  "static",
  "struct",
  "super",
  "trait",
  "true",
  "type",
  "unsafe",
  "use",
  "where",
  "while",
  "async",
  "await",
  "dyn",
  "abstract",
  "become",
  "box",
  "do",
  "final",
  "macro",
  "override",
  "priv",
  "typeof",
  "unsized",
  "virtual",
  "yield",
  "try",
  "gen",
]);

function words(text: string): string[] {
  return text
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .split(/[^A-Za-z0-9]+/)
    .filter(Boolean);
}
function pascal(text: string): string {
  const out = words(text)
    .map((w) => w.charAt(0).toUpperCase() + w.slice(1))
    .join("");
  return /^[0-9]/.test(out) || out === "" ? `_${out}` : out;
}
function snake(text: string): string {
  const out = words(text)
    .map((w) => w.toLowerCase())
    .join("_");
  const safe = /^[0-9]/.test(out) || out === "" ? `_${out}` : out;
  return RUST_KEYWORDS.has(safe) ? `r#${safe}` : safe;
}

function typeLabel(type: ts.Type): string {
  return checker.typeToString(type, undefined, tsApi.TypeFormatFlags.NoTruncation).slice(0, 120);
}

function isBrand(type: ts.Type): boolean {
  return type.getProperties().some((p) => p.name.startsWith("__@") && p.name.includes("untypedBrand"));
}

function uniqueName(base: string, type: ts.Type): string {
  let name = base;
  let n = 2;
  for (;;) {
    const existing = usedNames.get(name);
    if (!existing || existing === type) break;
    name = `${base}${n++}`;
  }
  usedNames.set(name, type);
  return name;
}

function namedBase(type: ts.Type, hint: string): string {
  const alias = type.aliasSymbol;
  const symbol = type.getSymbol();
  const sym = alias ?? (symbol && symbol.name !== "__type" && symbol.name !== "__object" ? symbol : undefined);
  if (!sym) return pascal(hint);
  // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
  const args = alias ? (type.aliasTypeArguments ?? []) : ((type as ts.TypeReference).typeArguments ?? []);
  const suffix = args.map((a) => pascal(typeLabel(a).replace(/<.*$/, ""))).join("");
  return pascal(sym.name) + suffix;
}

function wrapOption(ty: string): string {
  return `Option<${ty}>`;
}

function toRust(type: ts.Type, hint: string, path: string): string {
  const flags = type.flags;
  if (flags & tsApi.TypeFlags.Any || flags & tsApi.TypeFlags.Unknown) return "serde_json::Value";
  if (flags & tsApi.TypeFlags.Never) return "serde_json::Value";
  if (flags & (tsApi.TypeFlags.Void | tsApi.TypeFlags.Undefined | tsApi.TypeFlags.Null)) return "()";
  if (flags & tsApi.TypeFlags.StringLike && !(flags & tsApi.TypeFlags.StringLiteral)) {
    return "String";
  }
  if (flags & tsApi.TypeFlags.StringLiteral) return "String";
  if (flags & (tsApi.TypeFlags.NumberLike | tsApi.TypeFlags.BigIntLike)) {
    if (flags & tsApi.TypeFlags.NumberLiteral) return "f64";
    return "f64";
  }
  if (flags & tsApi.TypeFlags.BooleanLike) return "bool";
  if (flags & tsApi.TypeFlags.TemplateLiteral) return "String";
  if (flags & (tsApi.TypeFlags.ESSymbolLike | tsApi.TypeFlags.NonPrimitive)) {
    note(path, `symbol or object keyword (${typeLabel(type)}), mapped to Value`);
    return "serde_json::Value";
  }
  if (flags & tsApi.TypeFlags.TypeParameter) {
    note(path, `unresolved type parameter ${typeLabel(type)}, mapped to Value`);
    return "serde_json::Value";
  }
  if (isBrand(type)) return "serde_json::Value"; // Untyped endpoint payload or result.

  const cached = byType.get(type);
  if (cached) return cached;

  if (type.isUnion()) return unionToRust(type, hint, path);
  if (type.isIntersection()) return objectToRust(type, hint, path);

  if (checker.isArrayType(type)) {
    // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
    const [element] = checker.getTypeArguments(type as ts.TypeReference);
    return `Vec<${element ? toRust(element, `${hint}Item`, `${path}[]`) : "serde_json::Value"}>`;
  }
  if (checker.isTupleType(type)) {
    // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
    const elements = checker.getTypeArguments(type as ts.TypeReference);
    if (elements.length === 0) return "()";
    note(path, `tuple ${typeLabel(type)}, mapped to a Rust tuple`);
    return `(${elements.map((e, i) => toRust(e, `${hint}${i}`, `${path}.${i}`)).join(", ")})`;
  }

  const symbolName = type.getSymbol()?.name ?? "";
  if (
    ["Date", "Map", "Set", "Promise", "RegExp", "Uint8Array", "ArrayBuffer", "Buffer", "Error"].includes(symbolName)
  ) {
    note(path, `${symbolName} has no JSON form, mapped to Value`);
    return "serde_json::Value";
  }
  if (type.getCallSignatures().length > 0) {
    note(path, `function type ${typeLabel(type)}, mapped to Value`);
    return "serde_json::Value";
  }
  return objectToRust(type, hint, path);
}

function literalValues(types: readonly ts.Type[]): string[] | undefined {
  const out: string[] = [];
  for (const t of types) {
    // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
    if (t.flags & tsApi.TypeFlags.StringLiteral) out.push((t as ts.StringLiteralType).value);
    else return undefined;
  }
  return out;
}

function unionToRust(type: ts.Type & ts.UnionType, hint: string, path: string): string {
  let members = [...type.types];
  let optional = false;
  members = members.filter((m) => {
    if (m.flags & (tsApi.TypeFlags.Undefined | tsApi.TypeFlags.Void | tsApi.TypeFlags.Null)) {
      optional = true;
      return false;
    }
    return true;
  });
  const wrap = (inner: string) => (optional ? wrapOption(inner) : inner);
  // boolean is a union of true | false.
  const bools = members.filter((m) => m.flags & tsApi.TypeFlags.BooleanLiteral);
  if (bools.length > 0) members = members.filter((m) => !(m.flags & tsApi.TypeFlags.BooleanLiteral));
  if (members.length === 0) return wrap(bools.length ? "bool" : "()");
  if (bools.length && members.length) {
    note(path, `union mixes boolean with other types (${typeLabel(type)}), mapped to Value`);
    return "serde_json::Value";
  }
  // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
  if (members.length === 1) return wrap(toRust(members[0] as ts.Type, hint, path));

  const literals = literalValues(members);
  if (literals) {
    const base = namedBase(type, hint);
    const name = uniqueName(base, type);
    // Cache the wrapped form: a later use of the same nullable union must stay Option<...>.
    byType.set(type, wrap(name));
    const seen = new Set<string>();
    const variants = literals.map((json, position) => {
      let rust = pascal(json);
      if (rust === "_" || rust === "") rust = `Symbol${position}`;
      while (seen.has(rust)) rust += "_";
      seen.add(rust);
      return { json, rust };
    });
    decls.set(name, { kind: "enum", name, variants, doc: typeLabel(type) });
    return wrap(name);
  }

  const kinds = new Set(
    members.map((m) =>
      m.flags & tsApi.TypeFlags.StringLike ? "string" : m.flags & tsApi.TypeFlags.NumberLike ? "number" : "object",
    ),
  );
  if (kinds.size === 1 && (kinds.has("string") || kinds.has("number"))) {
    return wrap(kinds.has("string") ? "String" : "f64");
  }

  // Tagged union of objects with a shared literal discriminant.
  const objects = members.filter((m) => !(m.flags & PRIMITIVE_FLAGS));
  if (objects.length === members.length) {
    const tag = findTag(members);
    if (tag) {
      const base = namedBase(type, hint);
      const name = uniqueName(base, type);
      byType.set(type, wrap(name));
      const variants = members.map((m) => {
        const tagProp = m.getProperty(tag);
        // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
        const tagValue = tagProp ? (checker.getTypeOfSymbol(tagProp) as ts.StringLiteralType).value : "";
        const variantName = pascal(tagValue);
        const inner = objectToRust(m, `${name}${variantName}`, `${path}<${tagValue}>`, tag);
        return { json: tagValue, rust: variantName, ty: inner };
      });
      decls.set(name, { kind: "tagged", name, tag, variants, doc: typeLabel(type) });
      return wrap(name);
    }
  }
  note(path, `untagged union ${typeLabel(type)}, mapped to Value`);
  return "serde_json::Value";
}

function findTag(members: readonly ts.Type[]): string | undefined {
  const first = members[0];
  if (!first) return undefined;
  for (const prop of first.getProperties()) {
    const values = new Set<string>();
    let ok = true;
    for (const m of members) {
      const p = m.getProperty(prop.name);
      if (!p) {
        ok = false;
        break;
      }
      const t = checker.getTypeOfSymbol(p);
      if (!(t.flags & tsApi.TypeFlags.StringLiteral)) {
        ok = false;
        break;
      }
      // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
      values.add((t as ts.StringLiteralType).value);
    }
    if (ok && values.size === members.length) return prop.name;
  }
  return undefined;
}

function objectToRust(type: ts.Type, hint: string, path: string, skipTag?: string): string {
  const stringIndex = checker.getIndexTypeOfType(type, tsApi.IndexKind.String);
  const props = type.getProperties().filter((p) => !p.name.startsWith("__@") && p.name !== skipTag);
  if (stringIndex && props.length === 0) {
    return `std::collections::BTreeMap<String, ${toRust(stringIndex, `${hint}Value`, `${path}{}`)}>`;
  }
  if (stringIndex) note(path, `object has both known keys and an index signature, index signature dropped`);
  if (checker.getIndexTypeOfType(type, tsApi.IndexKind.Number) && props.length === 0) {
    // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
    return `Vec<${toRust(checker.getIndexTypeOfType(type, tsApi.IndexKind.Number) as ts.Type, `${hint}Item`, `${path}[]`)}>`;
  }
  const base = skipTag ? hint : namedBase(type, hint);
  const name = uniqueName(base, type);
  if (!skipTag) byType.set(type, name);
  // Reserve the declaration first so recursive types terminate.
  const decl: Decl = { kind: "struct", name, fields: [], doc: typeLabel(type) };
  decls.set(name, decl);
  const usedRust = new Set<string>();
  for (const prop of props) {
    const propType = checker.getTypeOfSymbol(prop);
    const optional = (prop.flags & tsApi.SymbolFlags.Optional) !== 0;
    let ty = toRust(propType, `${name}${pascal(prop.name)}`, `${path}.${prop.name}`);
    const isOption = ty.startsWith("Option<");
    if (optional && !isOption) ty = wrapOption(ty);
    if (ty === "()") ty = "Option<()>";
    let rust = snake(prop.name);
    while (usedRust.has(rust)) rust += "_";
    usedRust.add(rust);
    decl.fields.push({ json: prop.name, rust, ty, optional });
  }
  return name;
}

// ---------- Walk endpoints ----------
interface EndpointRow {
  group: string;
  name: string;
  channel: string;
  kind: "request" | "event";
  scoped: boolean;
  payload: string;
  result: string;
}
const rows: EndpointRow[] = [];

function symbolProp(type: ts.Type, label: string): ts.Symbol | undefined {
  return type.getProperties().find((p) => p.name.startsWith("__@") && p.name.includes(label));
}
function isTypeReference(type: ts.Type): type is ts.TypeReference {
  return (
    (type.flags & tsApi.TypeFlags.Object) !== 0 &&
    "objectFlags" in type &&
    typeof type.objectFlags === "number" &&
    (type.objectFlags & tsApi.ObjectFlags.Reference) !== 0
  );
}
function propertyType(type: ts.Type, label: string): ts.Type | undefined {
  const symbol = symbolProp(type, label);
  return symbol ? unwrapOptional(checker.getTypeOfSymbol(symbol)) : undefined;
}
function endpointTypes(type: ts.Type, path: string): { payload: ts.Type | undefined; result: ts.Type | undefined } {
  if (isTypeReference(type)) {
    const target = type.target.getSymbol()?.name;
    const args = checker.getTypeArguments(type);
    if (target === "RequestEndpoint") return { payload: args[1], result: args[2] };
    if (target === "EventEndpoint") return { payload: args[1], result: undefined };
    if (target === "ScopedRequestEndpoint") return { payload: propertyType(type, "payloadType"), result: args[2] };
  }
  note(path, "endpoint type is not a RequestEndpoint, ScopedRequestEndpoint or EventEndpoint reference");
  return { payload: propertyType(type, "payloadType"), result: propertyType(type, "resultType") };
}
function stringProp(type: ts.Type, name: string): string | undefined {
  const p = type.getProperty(name);
  if (!p) return undefined;
  const t = checker.getTypeOfSymbol(p);
  const plain = unwrapOptional(t);
  // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
  return plain.flags & tsApi.TypeFlags.StringLiteral ? (plain as ts.StringLiteralType).value : undefined;
}
function unwrapOptional(type: ts.Type): ts.Type {
  if (type.isUnion()) {
    const rest = type.types.filter((t) => !(t.flags & tsApi.TypeFlags.Undefined));
    // biome-ignore lint/nursery/noUnsafeTypeAssertion: The value comes from an untyped boundary (JSON line, Electron IPC); the shape is checked by the surrounding code.
    if (rest.length === 1) return rest[0] as ts.Type;
  }
  return type;
}

const allGroupNames = endpointsType.getProperties().map((p) => p.name);
for (const group of groups) {
  const groupSymbol = endpointsType.getProperty(group);
  if (!groupSymbol) throw new Error(`Unknown IPC group ${group}. Known: ${allGroupNames.join(", ")}`);
  const groupType = checker.getTypeOfSymbol(groupSymbol);
  for (const endpoint of groupType.getProperties()) {
    const type = checker.getTypeOfSymbol(endpoint);
    const kind = stringProp(type, "kind");
    const channel = stringProp(type, "channel");
    if ((kind !== "request" && kind !== "event") || !channel) {
      note(`${group}.${endpoint.name}`, "not a request or event endpoint, skipped");
      continue;
    }
    const path = `${group}.${endpoint.name}`;
    const { payload: payloadType, result: resultType } = endpointTypes(type, path);
    const hintBase = pascal(`${group} ${endpoint.name}`);
    rows.push({
      group,
      name: endpoint.name,
      channel,
      kind,
      scoped: ((p) => p !== undefined && (p.flags & tsApi.SymbolFlags.Optional) === 0)(type.getProperty("scope")),
      payload: payloadType ? toRust(payloadType, `${hintBase}Payload`, `${path}.payload`) : "()",
      result:
        kind === "request" ? (resultType ? toRust(resultType, `${hintBase}Result`, `${path}.result`) : "()") : "()",
    });
  }
}

// ---------- Emit ----------
const out: string[] = [];
out.push("// @generated by scripts/gen-rust-contracts.ts. Do not edit by hand. Run `bun run gen:rust-contracts`.");
out.push(`// Groups: ${groups.join(", ")}.`);
out.push("#![allow(clippy::all, non_camel_case_types, dead_code)]");
out.push("");
out.push("use serde::{Deserialize, Serialize};");
out.push("");
const sorted = [...decls.values()].sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
const derive = "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]";
function esc(text: string): string {
  return text.replace(/\s+/g, " ").replace(/\*\//g, "* /");
}
for (const decl of sorted) {
  out.push(`/// TS: ${esc(decl.doc)}`);
  if (decl.kind === "struct") {
    out.push(derive);
    if (decl.fields.length === 0) {
      out.push(`pub struct ${decl.name} {}`);
    } else {
      out.push(`pub struct ${decl.name} {`);
      for (const f of decl.fields) {
        const attrs: string[] = [];
        const bare = f.rust.replace(/^r#/, "");
        if (bare !== f.json) attrs.push(`rename = ${JSON.stringify(f.json)}`);
        if (f.optional) attrs.push('default, skip_serializing_if = "Option::is_none"');
        if (attrs.length) out.push(`    #[serde(${attrs.join(", ")})]`);
        out.push(`    pub ${f.rust}: ${f.ty},`);
      }
      out.push("}");
    }
  } else if (decl.kind === "enum") {
    out.push(derive);
    out.push(`pub enum ${decl.name} {`);
    for (const v of decl.variants) {
      out.push(`    #[serde(rename = ${JSON.stringify(v.json)})]`);
      out.push(`    ${v.rust},`);
    }
    out.push("}");
  } else if (decl.kind === "tagged") {
    out.push(derive);
    out.push(`#[serde(tag = ${JSON.stringify(decl.tag)})]`);
    out.push(`pub enum ${decl.name} {`);
    for (const v of decl.variants) {
      out.push(`    #[serde(rename = ${JSON.stringify(v.json)})]`);
      out.push(`    ${v.rust}(${v.ty}),`);
    }
    out.push("}");
  } else {
    out.push(`pub type ${decl.name} = ${decl.ty};`);
  }
  out.push("");
}

out.push("#[derive(Debug, Clone, Copy, PartialEq, Eq)]");
out.push("pub enum EndpointKind {");
out.push("    Request,");
out.push("    Event,");
out.push("}");
out.push("");
out.push("/// One row per endpoint. `payload` and `result` are Rust type names (informational).");
out.push("#[derive(Debug, Clone, Copy, PartialEq, Eq)]");
out.push("pub struct EndpointInfo {");
out.push("    pub group: &'static str,");
out.push("    pub name: &'static str,");
out.push("    pub channel: &'static str,");
out.push("    pub kind: EndpointKind,");
out.push("    /// True when the payload is wrapped as `AgentIpcRequest<T>` (carries `serverId`).");
out.push("    pub scoped: bool,");
out.push("    pub payload: &'static str,");
out.push("    pub result: &'static str,");
out.push("}");
out.push("");
out.push("pub const ENDPOINTS: &[EndpointInfo] = &[");
for (const r of rows) {
  out.push(
    `    EndpointInfo { group: ${JSON.stringify(r.group)}, name: ${JSON.stringify(r.name)}, channel: ${JSON.stringify(r.channel)}, kind: EndpointKind::${r.kind === "request" ? "Request" : "Event"}, scoped: ${r.scoped}, payload: ${JSON.stringify(r.payload)}, result: ${JSON.stringify(r.result)} },`,
  );
}
out.push("];");
out.push("");
out.push("/// Check a JSON value against the generated type of an endpoint. `result` false checks the payload,");
out.push("/// true checks the reply. Returns None for a channel outside the generated groups.");
out.push(
  "pub fn check_endpoint_json(channel: &str, result: bool, value: &serde_json::Value) -> Option<Result<(), String>> {",
);
out.push("    fn parse<T: serde::de::DeserializeOwned>(value: &serde_json::Value) -> Result<(), String> {");
out.push("        serde_json::from_value::<T>(value.clone()).map(|_| ()).map_err(|e| e.to_string())");
out.push("    }");
out.push("    Some(match (channel, result) {");
const seenChannels = new Set<string>();
for (const r of rows) {
  if (seenChannels.has(r.channel)) continue;
  seenChannels.add(r.channel);
  out.push(`        (${JSON.stringify(r.channel)}, false) => parse::<${r.payload}>(value),`);
  if (r.kind === "request") out.push(`        (${JSON.stringify(r.channel)}, true) => parse::<${r.result}>(value),`);
}
out.push("        _ => return None,");
out.push("    })");
out.push("}");
out.push("");
out.push("/// Shapes the generator could not express exactly. Each maps to `serde_json::Value` or an approximation.");
out.push("pub const UNSUPPORTED: &[&str] = &[");
for (const line of [...unsupported].sort()) out.push(`    ${JSON.stringify(line)},`);
out.push("];");
out.push("");

const text = out.join("\n");
if (check) {
  const current = existsSync(OUTPUT) ? readFileSync(OUTPUT, "utf8") : "";
  if (current !== text) {
    // biome-ignore lint/suspicious/noConsole: This is a command-line generator; its output goes to the terminal.
    console.error("crates/contracts/src/generated.rs is out of date. Run `bun run gen:rust-contracts`.");
    process.exit(1);
  }
  // biome-ignore lint/suspicious/noConsole: This is a command-line generator; its output goes to the terminal.
  console.log("Rust contracts are up to date.");
} else {
  writeFileSync(OUTPUT, text);
  // biome-ignore lint/suspicious/noConsole: This is a command-line generator; its output goes to the terminal.
  console.log(
    `Wrote ${OUTPUT}: ${rows.length} endpoints, ${decls.size} types, ${unsupported.length} unsupported shapes.`,
  );
}
