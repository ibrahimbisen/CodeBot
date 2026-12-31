//! Port of `src/backend/agent/tool-catalog.ts` and `advanced-feature-gate.ts`: catalog gating by advanced features and
//! the browser gate, the visible tool sets per provider, `tool_search` / `tool_describe` / `tool_call` handling and the
//! deferred-call repair. zod is not ported: the JSON Schemas of every tool come from `src/data/tool-catalog.json`,
//! generated from the real catalog by `tools/gen-tool-catalog.ts` (a vitest test checks the file is current), and the
//! three small discovery schemas are validated by hand ([`parse_call`], [`parse_search`], [`parse_describe`]).
//! Replayed against the real TS under many gate settings and providers (`tests/tool_catalog.rs`).
//!
//! The Velm tools (crate `codebot-velm-tools`) are in the catalog only while `CODEBOT_VELM` is on (macOS and Windows,
//! [`codebot_velm_tools::enabled`]), like `velmToolDefinitions()` in the TS. The data file holds them apart (`velm`,
//! made by the generator whatever its shell's switch), and they go back at the TS place: after `velm.after` (the last
//! CRM tool). `tests/velm_catalog.rs` checks both switch positions.

use crate::js_text::{js_regex, js_trim, utf16_len};
use crate::prompts::{START_TASK_ON_REQUEST, TASKS_ON_REQUEST_GUIDANCE, tool_guidance};
use crate::schemas::{null_structured_item_paths, with_schema_types};
use crate::step_labels::{is_record, qualified_tool_name};
use fancy_regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::OnceLock;

const BROWSER: &str = "codebot_browser";
const CODEBOT: &str = "codebot";
const READY_SEARCH_RESULTS: usize = 3;
const OWN_WEB_SEARCH_PROVIDERS: [&str; 13] = ["codex", "claude", "grok", "opencode", "antigravity", "cursor", "cline", "muse", "hermes", "kimi", "devin", "copilot", "mistral"];
const DIRECT_BROWSER_NAMES: [&str; 3] = ["open", "list_tabs", "run_script"];
const BROWSER_PRIMER: [&str; 5] = ["snapshot", "navigate", "click", "type", "wait_for"];

struct Entry {
    namespace: String,
    tool: String,
    name: String,
    description: String,
    input_schema: Value,
}

struct Data {
    catalog: Vec<Entry>,
    tool_features: Vec<(String, Vec<String>)>,
    direct_tools: Vec<Value>,
    codebot_namespace: Value,
    search_description: String,
    search_schema: Value,
    describe: Value,
    call: Value,
    kimi_call: Value,
    direct_browser: Value,
    channel_tools: HashSet<String>,
    call_note: String,
    browser_search_note: String,
    texts: serde_json::Map<String, Value>,
}

fn data() -> &'static Data {
    static DATA: OnceLock<Data> = OnceLock::new();
    DATA.get_or_init(|| {
        let v: Value = serde_json::from_str(include_str!("data/tool-catalog.json")).expect("tool-catalog data");
        let s = |x: &Value| x.as_str().unwrap_or("").to_string();
        let mut catalog: Vec<Entry> = v["catalog"].as_array().unwrap().iter().map(entry_of).collect();
        if codebot_velm_tools::enabled() {
            with_velm(&mut catalog, &v["velm"]);
        }
        with_dev_server_tools(&mut catalog);
        Data {
            catalog,
            tool_features: v["toolFeatures"].as_object().unwrap().iter().map(|(k, f)| (k.clone(), f.as_array().unwrap().iter().map(s).collect())).collect(),
            direct_tools: v["directTools"].as_array().unwrap().clone(),
            codebot_namespace: v["codebotNamespace"].clone(),
            search_description: s(&v["discovery"]["searchDescription"]),
            search_schema: v["discovery"]["search"].clone(),
            describe: v["discovery"]["describe"].clone(),
            call: v["discovery"]["call"].clone(),
            kimi_call: v["discovery"]["kimiCall"].clone(),
            direct_browser: v["directBrowser"].clone(),
            channel_tools: v["channelTools"].as_array().unwrap().iter().map(s).collect(),
            call_note: s(&v["callNote"]),
            browser_search_note: s(&v["browserSearchNote"]),
            texts: v["texts"].as_object().unwrap().clone(),
        }
    })
}

fn entry_of(e: &Value) -> Entry {
    let s = |x: &Value| x.as_str().unwrap_or("").to_string();
    Entry { namespace: s(&e["namespace"]), tool: s(&e["tool"]), name: s(&e["name"]), description: s(&e["description"]), input_schema: e["inputSchema"].clone() }
}

/// Puts the Velm entries of the data file (`velm.catalog`) right after the `codebot` entry of tool `velm.after`, else
/// after the last `codebot` entry.
fn with_velm(catalog: &mut Vec<Entry>, velm: &Value) {
    let entries: Vec<Entry> = velm["catalog"].as_array().map(|items| items.iter().map(entry_of).collect()).unwrap_or_default();
    let after = velm["after"].as_str();
    let at = after
        .and_then(|tool| catalog.iter().position(|e| e.namespace == CODEBOT && e.tool == tool))
        .or_else(|| catalog.iter().rposition(|e| e.namespace == CODEBOT))
        .map_or(catalog.len(), |index| index + 1);
    catalog.splice(at..at, entries);
}

fn with_dev_server_tools(catalog: &mut Vec<Entry>) {
    let tools: Value = serde_json::from_str(include_str!("data/dev-server-tools.json")).expect("dev server tools data");
    let entries: Vec<Entry> = tools["catalog"].as_array().map(|items| items.iter().map(entry_of).collect()).unwrap_or_default();
    let at = catalog.iter().position(|e| e.namespace == CODEBOT && e.tool == "html_preview").unwrap_or(catalog.len());
    catalog.splice(at..at, entries);
}

fn text(key: &str) -> String {
    data().texts.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| js_regex(pattern, true, false))
}

/// The two gates that shape the catalog: the advanced feature settings and the browser gate.
#[derive(Debug, Clone, Default)]
pub struct Gate {
    pub features: std::collections::HashMap<String, bool>,
    pub browser: bool,
    pub threads_on_request: bool,
    pub hidden: HashSet<String>,
}

impl Gate {
    pub fn from_json(v: &Value) -> Gate {
        let features = v.get("features").and_then(Value::as_object).map(|o| o.iter().map(|(k, b)| (k.clone(), b.as_bool() == Some(true))).collect()).unwrap_or_default();
        let on = |key: &str| v.get(key).and_then(Value::as_bool) == Some(true);
        Gate { features, browser: on("browser"), threads_on_request: on("threadsOnRequest"), hidden: HashSet::new() }
    }
}

const TASK_TOOLS: [&str; 3] = ["codebot.start_task", "codebot.message_task", "codebot.close_task"];

fn guidance_of(entry: &Entry, gate: &Gate) -> Vec<&'static str> {
    if gate.threads_on_request && TASK_TOOLS.contains(&entry.name.as_str()) {
        return vec![TASKS_ON_REQUEST_GUIDANCE];
    }
    tool_guidance(&entry.namespace, &entry.tool, true)
}

fn description_of<'a>(name: &str, description: &'a str, gate: &Gate) -> &'a str {
    if gate.threads_on_request && name.trim_start_matches("codebot.") == "start_task" { START_TASK_ON_REQUEST } else { description }
}

/// `toolHiddenByAdvancedFeature`.
pub fn tool_hidden(name: &str, gate: &Gate) -> bool {
    gate.hidden.contains(name) || data().tool_features.iter().find(|(n, _)| n == name).is_some_and(|(_, fs)| fs.iter().any(|f| !gate.features.get(f).copied().unwrap_or(false)))
}

pub fn builtin_tools() -> impl Iterator<Item = &'static str> {
    data().catalog.iter().filter(|entry| entry.namespace == CODEBOT).map(|entry| entry.tool.as_str())
}

pub fn missing_tools(gate: &Gate) -> Vec<&'static str> {
    let mut missing: Vec<&str> = builtin_tools().filter(|tool| tool_hidden(tool, gate)).collect();
    if !gate.browser {
        missing.push("save_vault_item");
    }
    missing
}

fn is_own(provider: &str) -> bool {
    OWN_WEB_SEARCH_PROVIDERS.contains(&provider)
}

/// `gatedCatalog(own ? OWN_WEB_SEARCH_CATALOG : BUILTIN_TOOL_CATALOG)`.
fn catalog(own: bool, gate: &Gate) -> Vec<&'static Entry> {
    data()
        .catalog
        .iter()
        .filter(|e| !(own && e.name == "codebot.web_search"))
        .filter(|e| if e.namespace == BROWSER { gate.browser } else { e.namespace != CODEBOT || !tool_hidden(&e.tool, gate) })
        .collect()
}

fn catalog_for(provider: &str, gate: &Gate) -> Vec<&'static Entry> {
    catalog(is_own(provider), gate)
}

fn catalog_names_of(catalog: &[&Entry]) -> String {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for e in catalog {
        match groups.iter_mut().find(|(ns, _)| *ns == e.namespace) {
            Some((_, tools)) => tools.push(&e.tool),
            None => groups.push((&e.namespace, vec![&e.tool])),
        }
    }
    groups.iter().map(|(ns, tools)| format!("{ns}.{{{}}}", tools.join(", "))).collect::<Vec<_>>().join("; ")
}

pub fn tool_catalog_names(provider: &str, gate: &Gate) -> String {
    catalog_names_of(&catalog_for(provider, gate))
}

struct Definition {
    name: String,
    description: String,
    schema: Value,
}

fn tool_definitions(catalog: &[&Entry], gate: &Gate) -> Vec<Definition> {
    let d = data();
    let mut out: Vec<Definition> = d
        .direct_tools
        .iter()
        .filter(|t| !tool_hidden(t["name"].as_str().unwrap_or(""), gate))
        .map(|t| {
            let name = t["name"].as_str().unwrap();
            let description = description_of(name, t["description"].as_str().unwrap(), gate);
            Definition { name: name.into(), description: description.into(), schema: t["inputSchema"].clone() }
        })
        .collect();
    out.push(Definition { name: "tool_search".into(), description: format!("{} Catalog: {}", d.search_description, catalog_names_of(catalog)), schema: d.search_schema.clone() });
    out.push(Definition { name: "tool_describe".into(), description: d.describe["description"].as_str().unwrap().into(), schema: d.describe["inputSchema"].clone() });
    out.push(Definition { name: "tool_call".into(), description: d.call["description"].as_str().unwrap().into(), schema: d.call["inputSchema"].clone() });
    out
}

fn function_tool(def: &Definition) -> Value {
    json!({ "type": "function", "name": def.name, "description": def.description, "inputSchema": def.schema })
}

fn dynamic_tools(defs: &[Definition], gate: &Gate) -> Vec<Value> {
    let d = data();
    let mut ns = d.codebot_namespace.clone();
    ns["tools"] = Value::Array(defs.iter().map(function_tool).collect());
    let mut out = vec![ns];
    if gate.browser {
        out.push(d.direct_browser.clone());
    }
    out
}

fn antigravity_discovery() -> &'static Vec<Value> {
    static T: OnceLock<Vec<Value>> = OnceLock::new();
    T.get_or_init(|| {
        vec![
            json!({"type": "function", "name": "tool_search", "description": "Find catalog tools by keywords.", "inputSchema": {"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}}),
            json!({"type": "function", "name": "tool_describe", "description": "Get catalog tool schemas.", "inputSchema": {"type": "object", "properties": {"names": {"type": "array", "items": {"type": "string"}}}, "required": ["names"]}}),
            json!({"type": "function", "name": "tool_call", "description": "Run a catalog tool.", "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}, "arguments": {"type": "object", "properties": {}, "additionalProperties": {}}}, "required": ["name"]}}),
        ]
    })
}

/// `visibleToolDefinitions(provider)` as `{ name, description, inputSchema }` (the TS keeps the zod shape).
pub fn visible_tool_definitions(provider: &str, gate: &Gate) -> Vec<Value> {
    let own = is_own(provider);
    tool_definitions(&catalog(own, gate), gate).iter().map(|d| json!({ "name": d.name, "description": d.description, "inputSchema": d.schema })).collect()
}

pub fn visible_dynamic_tools(provider: &str, gate: &Gate) -> Vec<Value> {
    let own = is_own(provider);
    let own_catalog = catalog(true, gate);
    if provider == "kimi" {
        let defs: Vec<Definition> = tool_definitions(&own_catalog, gate)
            .into_iter()
            .map(|d| if d.name == "tool_call" { Definition { schema: data().kimi_call.clone(), ..d } } else { d })
            .collect();
        return dynamic_tools(&defs, gate);
    }
    if provider == "antigravity" {
        let mut namespaces = dynamic_tools(&tool_definitions(&own_catalog, gate), gate);
        for ns in &mut namespaces {
            if ns["name"] == CODEBOT {
                let tools: Vec<Value> = ns["tools"].as_array().unwrap().iter().map(|t| antigravity_discovery().iter().find(|c| c["name"] == t["name"]).unwrap_or(t).clone()).collect();
                ns["tools"] = Value::Array(tools);
            }
        }
        return namespaces;
    }
    dynamic_tools(&tool_definitions(&catalog(own, gate), gate), gate)
}

/// `mcpCatalogTools`: qualified name to the function tool that the catalog advertises.
fn mcp_catalog_tools(catalog: &[&Entry], gate: &Gate) -> Vec<(String, Value)> {
    let core = tool_guidance(BROWSER, "snapshot", true);
    catalog
        .iter()
        .map(|e| {
            let guidance = guidance_of(e, gate).into_iter().filter(|s| !core.contains(s)).collect::<Vec<_>>().join("\n");
            let mut schema = e.input_schema.as_object().cloned().unwrap_or_default();
            schema.insert("type".into(), json!("object"));
            if !guidance.is_empty() {
                schema.insert("description".into(), json!(guidance));
            }
            (e.name.clone(), json!({ "type": "function", "name": e.tool, "description": description_of(&e.name, &e.description, gate), "inputSchema": schema }))
        })
        .collect()
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn with_tools(namespace: &Value, tools: Vec<Value>) -> Value {
    let mut ns = namespace.clone();
    ns["tools"] = Value::Array(tools);
    ns
}

pub fn with_catalog_tools(namespaces: &[Value], provider: &str, gate: &Gate) -> Vec<Value> {
    let catalog = catalog_for(provider, gate);
    let tools = mcp_catalog_tools(&catalog, gate);
    let lookup = |name: &str| tools.iter().find(|(n, _)| n == name).map(|(_, t)| t);
    namespaces
        .iter()
        .map(|ns| {
            let ns_name = str_of(ns, "name");
            let listed: Vec<Value> = ns.get("tools").and_then(Value::as_array).map_or(&[][..], Vec::as_slice).iter()
                .filter(|t| ns_name != CODEBOT || !matches!(str_of(t, "name"), "tool_search" | "tool_describe"))
                .map(|t| lookup(&format!("{ns_name}.{}", str_of(t, "name"))).unwrap_or(t).clone())
                .collect();
            let names: HashSet<String> = listed.iter().map(|t| str_of(t, "name").to_string()).collect();
            let added = catalog.iter().filter(|e| e.namespace == ns_name && !names.contains(&e.tool)).filter_map(|e| lookup(&e.name).cloned());
            let all: Vec<Value> = listed.into_iter().chain(added).collect();
            with_tools(ns, all)
        })
        .collect()
}

pub fn with_channel_tools(namespaces: &[Value], gate: &Gate) -> Vec<Value> {
    let all: Vec<&Entry> = data().catalog.iter().collect();
    let tools = mcp_catalog_tools(&all, gate);
    let channel: Vec<Value> = tools.iter().filter(|(name, t)| data().channel_tools.contains(name.strip_prefix("codebot.").unwrap_or("\u{0}")) && name.starts_with("codebot.") && !tool_hidden(str_of(t, "name"), gate)).map(|(_, t)| t.clone()).collect();
    namespaces
        .iter()
        .map(|ns| {
            if str_of(ns, "name") != CODEBOT {
                return ns.clone();
            }
            let existing: Vec<Value> = ns.get("tools").and_then(Value::as_array).cloned().unwrap_or_default();
            let names: HashSet<String> = existing.iter().map(|t| str_of(t, "name").to_string()).collect();
            let all: Vec<Value> = existing.into_iter().chain(channel.iter().filter(|t| !names.contains(str_of(t, "name"))).cloned()).collect();
            with_tools(ns, all)
        })
        .collect()
}

fn catalog_entry<'a>(catalog: &[&'a Entry], name: &str) -> Option<&'a Entry> {
    let q = qualified_tool_name(name);
    catalog.iter().find(|e| e.name == q).copied()
}

/// `bridgedName(input)`.
fn bridged_name(input: &Value) -> Option<String> {
    let o = input.as_object()?;
    let name = if o.contains_key("name") { o.get("name") } else if o.contains_key("tool") { o.get("tool") } else { None };
    name.and_then(Value::as_str).map(str::to_string)
}

pub fn claude_bridged_tool_name(name: &str, input: &Value) -> String {
    if name != "mcp__codebot__tool_call" {
        return name.to_string();
    }
    let all: Vec<&Entry> = data().catalog.iter().collect();
    match bridged_name(input).filter(|c| !c.is_empty()).and_then(|c| catalog_entry(&all, &c)) {
        Some(e) => format!("mcp__{}__{}", e.namespace, e.tool),
        None => name.to_string(),
    }
}

fn tool_guidance_for(entries: &[&Entry], gate: &Gate) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in entries {
        for g in guidance_of(e, gate) {
            if !out.iter().any(|x| x == g) {
                out.push(g.to_string());
            }
        }
    }
    out
}

fn require_tool(name: &str) -> &'static Entry {
    data().catalog.iter().find(|e| e.name == name).unwrap_or_else(|| panic!("catalog has no {name}"))
}

pub fn browser_tools_primer() -> Value {
    let primer: Vec<&Entry> = BROWSER_PRIMER.iter().map(|t| require_tool(&format!("{BROWSER}.{t}"))).collect();
    let direct: Vec<&Entry> = DIRECT_BROWSER_NAMES.iter().map(|t| require_tool(&format!("{BROWSER}.{t}"))).collect();
    let both: Vec<&Entry> = primer.iter().chain(direct.iter()).copied().collect();
    json!({
        "call": data().call_note,
        "tools": primer.iter().map(|e| json!({ "name": e.name, "description": e.description, "inputSchema": e.input_schema })).collect::<Vec<_>>(),
        "guidance": tool_guidance_for(&both, &Gate::default()),
    })
}

pub fn gives_browser_schemas(result: &Value) -> bool {
    result.get("tools").and_then(Value::as_array).is_some_and(|ts| ts.iter().any(|t| t.get("inputSchema").is_some() && str_of(t, "name").starts_with("codebot_browser.")))
}

// ---- hand validation of the small discovery schemas (what zod did) -----------------------------------------------

fn trimmed_between(v: &Value, min: usize, max: usize) -> Option<String> {
    let t = js_trim(v.as_str()?);
    (utf16_len(t) >= min && utf16_len(t) <= max).then(|| t.to_string())
}

struct Search {
    queries: Vec<String>,
    query: Option<String>,
    limit: Option<usize>,
}

fn parse_search(args: &Value) -> Option<Search> {
    let o = args.as_object().filter(|_| is_record(args))?;
    if o.keys().any(|k| !matches!(k.as_str(), "queries" | "query" | "limit")) {
        return None;
    }
    let queries = match o.get("queries") {
        None => None,
        Some(v) => {
            let a = v.as_array().filter(|a| (1..=10).contains(&a.len()))?;
            Some(a.iter().map(|q| trimmed_between(q, 1, 200)).collect::<Option<Vec<_>>>()?)
        }
    };
    let query = match o.get("query") {
        None => None,
        Some(v) => Some(trimmed_between(v, 1, 200)?),
    };
    let limit = match o.get("limit") {
        None => None,
        Some(v) => {
            let n = v.as_f64().filter(|n| n.fract() == 0.0 && (1.0..=10.0).contains(n))?;
            Some(n as usize)
        }
    };
    if queries.is_none() && query.is_none() {
        return None;
    }
    Some(Search { queries: queries.unwrap_or_default(), query, limit })
}

struct Describe {
    names: Vec<String>,
    name: Option<String>,
}

fn parse_describe(args: &Value) -> Option<Describe> {
    let o = args.as_object().filter(|_| is_record(args))?;
    if o.keys().any(|k| !matches!(k.as_str(), "names" | "name")) {
        return None;
    }
    let names = match o.get("names") {
        None => None,
        Some(v) => {
            let a = v.as_array().filter(|a| (1..=10).contains(&a.len()))?;
            Some(a.iter().map(|q| trimmed_between(q, 1, 160)).collect::<Option<Vec<_>>>()?)
        }
    };
    let name = match o.get("name") {
        None => None,
        Some(v) => Some(trimmed_between(v, 1, 160)?),
    };
    if names.is_none() && name.is_none() {
        return None;
    }
    Some(Describe { names: names.unwrap_or_default(), name })
}

struct Call {
    name: Option<String>,
    tool: Option<String>,
    arguments: Value,
}

#[derive(Default)]
struct Issues {
    unrecognized: bool,
    custom: bool,
    arguments: bool,
    other: bool,
}

/// `callSchema.safeParse`: the data, or which kinds of issue zod reported.
fn parse_call_value(envelope: &Value) -> Result<Call, Issues> {
    let Some(o) = envelope.as_object().filter(|_| is_record(envelope)) else {
        return Err(Issues { other: true, ..Issues::default() });
    };
    let mut issues = Issues::default();
    let mut name = None;
    let mut tool = None;
    match o.get("name") {
        None => {}
        Some(v) => match trimmed_between(v, 1, 160) {
            Some(n) => name = Some(n),
            None => issues.other = true,
        },
    }
    match o.get("tool") {
        None => {}
        Some(Value::String(t)) => tool = Some(t.clone()),
        Some(_) => issues.other = true,
    }
    let arguments = match o.get("arguments") {
        Some(a) if is_record(a) => a.clone(),
        _ => {
            issues.arguments = true;
            Value::Null
        }
    };
    if o.keys().any(|k| !matches!(k.as_str(), "name" | "tool" | "arguments")) {
        issues.unrecognized = true;
    }
    if !issues.other && !issues.arguments && name.is_none() && tool.is_none() {
        issues.custom = true;
    }
    if issues.other || issues.arguments || issues.unrecognized || issues.custom { Err(issues) } else { Ok(Call { name, tool, arguments }) }
}

fn json_escape_ok(c: char) -> bool {
    matches!(c, '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't')
}

fn starts_unicode_escape(chars: &[char], index: usize) -> bool {
    chars.get(index + 1) == Some(&'u') && chars.get(index + 2..index + 6).is_some_and(|h| h.len() == 4 && h.iter().all(|c| c.is_ascii_hexdigit()))
}

fn path_word(chars: &[char], start: usize) -> (usize, bool) {
    let mut index = start;
    let mut path = false;
    while index < chars.len() && !(chars[index].is_whitespace() || chars[index] == '"') {
        if chars[index] == '\\' {
            let next = chars.get(index + 1).copied().unwrap_or('\0');
            if next == '\\' || (!json_escape_ok(next) && !starts_unicode_escape(chars, index)) {
                path = true;
            }
            index += 1;
        }
        index += 1;
    }
    (index, path)
}

/// `repairJsonText` over UTF-16 code units (the TS indexes by code unit; BMP-only text is identical).
fn repair_json_text(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut repaired = String::new();
    let mut in_string = false;
    let mut word = (0usize, false);
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c == '"' {
            in_string = !in_string;
        }
        if in_string && index >= word.0 {
            word = path_word(&chars, index);
        }
        if !in_string || c == '"' {
            repaired.push(c);
        } else if c == '\\' {
            let next = chars.get(index + 1).copied().unwrap_or('\0');
            let path = word.1 && matches!(next, 'b' | 'f' | 'n' | 'r' | 't');
            if !path && (json_escape_ok(next) || starts_unicode_escape(&chars, index)) {
                repaired.push(c);
                repaired.push(next);
                index += 1;
            } else {
                repaired.push_str("\\\\");
            }
        } else if (c as u32) < 0x20 {
            repaired.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            repaired.push(c);
        }
        index += 1;
    }
    repaired
}

fn without_trailing_closers(text: &str) -> Vec<String> {
    let trimmed = crate::js_text::js_trim_end(text);
    let chars: Vec<char> = trimmed.chars().collect();
    let closers = chars.iter().rev().take(3).take_while(|c| matches!(c, '}' | '"') || c.is_whitespace()).count();
    (0..closers).map(|i| chars[..chars.len() - i - 1].iter().collect()).collect()
}

fn decode_arguments_text(text: &str) -> Option<Value> {
    let trimmed = without_trailing_closers(text);
    let mut candidates = vec![text.to_string(), repair_json_text(text)];
    candidates.extend(trimmed.iter().cloned());
    candidates.extend(trimmed.iter().map(|t| repair_json_text(t)));
    for c in candidates {
        if let Ok(v) = serde_json::from_str::<Value>(&c) {
            return Some(v).filter(is_record);
        }
    }
    None
}

fn parse_call(params_arguments: &Value) -> Result<Call, Issues> {
    let envelope = params_arguments;
    if !is_record(envelope) {
        return parse_call_value(envelope);
    }
    let sent = envelope.get("arguments");
    let replace = |value: Value| {
        let mut e = envelope.clone();
        e["arguments"] = value;
        e
    };
    match sent {
        None | Some(Value::Null) => parse_call_value(&replace(json!({}))),
        Some(Value::String(s)) if matches!(js_trim(s), "" | "null") => parse_call_value(&replace(json!({}))),
        Some(Value::String(s)) => parse_call_value(&replace(decode_arguments_text(s).unwrap_or(Value::Null))),
        Some(_) => parse_call_value(envelope),
    }
}

fn called_name(call: &Call) -> String {
    qualified_tool_name(call.name.as_deref().or(call.tool.as_deref()).unwrap_or(""))
}

fn calls_discovery_tool(envelope: &Value) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    bridged_name(envelope).is_some_and(|n| re(&R, r"^codebot\.tool_(?:search|describe)$").is_match(&qualified_tool_name(&n)).unwrap_or(false))
}

fn refused_call_error(arguments: &Value, provider: &str, gate: &Gate) -> Option<String> {
    let call = match parse_call(arguments) {
        Ok(c) => c,
        Err(issues) => {
            if issues.unrecognized {
                return Some(text("error.agent.toolCallEnvelopeKeys"));
            }
            if issues.custom {
                return Some(text("error.agent.toolCallMissingName"));
            }
            return issues.arguments.then(|| text("error.agent.toolCallArgumentsNotObject"));
        }
    };
    let catalog = catalog_for(provider, gate);
    let name = called_name(&call);
    let units: Vec<u16> = name.encode_utf16().collect();
    let dot = units.iter().rposition(|u| *u == b'.' as u16);
    let namespace = dot.map(|d| String::from_utf16_lossy(&units[..d]));
    let short = if namespace.as_ref().is_none_or(|ns| catalog.iter().any(|t| &t.namespace == ns)) { String::from_utf16_lossy(&units[dot.map_or(0, |d| d + 1)..]) } else { String::new() };
    let mut matches = if short.is_empty() { vec![] } else { catalog.iter().filter(|t| t.tool == short).collect::<Vec<_>>() }.into_iter();
    match (matches.next(), matches.next()) {
        (Some(m), None) => Some(text("error.agent.toolCallUnknownToolSuggest").replace("{name}", &m.name)),
        _ => Some(text("error.agent.toolCallUnknownTool")),
    }
}

pub fn deferred_call_arguments_error(arguments: &Value, provider: &str, gate: &Gate, unknown_tool_note: Option<&str>) -> Option<String> {
    if calls_discovery_tool(arguments) {
        return Some(text("error.agent.toolCallDiscoveryTool"));
    }
    let error = refused_call_error(arguments, provider, gate);
    let named = bridged_name(arguments);
    let error = error?;
    if named.as_ref().is_some_and(|n| catalog_entry(&catalog_for(provider, gate), n).is_some()) {
        return Some(error);
    }
    Some(match unknown_tool_note.filter(|n| !n.is_empty()) {
        Some(note) => format!("{error} {note}"),
        None => error,
    })
}

/// `resolveDeferredTool`: the params with `namespace`, `tool` and typed `arguments`, or null.
pub fn resolve_deferred_tool(params: &Value, provider: &str, gate: &Gate) -> Value {
    let Ok(call) = parse_call(params.get("arguments").unwrap_or(&Value::Null)) else { return Value::Null };
    let Some(entry) = catalog_entry(&catalog_for(provider, gate), &called_name(&call)) else { return Value::Null };
    let mut out = params.clone();
    out["namespace"] = json!(entry.namespace);
    out["tool"] = json!(entry.tool);
    out["arguments"] = with_schema_types(&call.arguments, &entry.input_schema);
    out
}

pub fn deferred_null_value_error(resolved: &Value, provider: &str, gate: &Gate) -> Option<String> {
    let name = format!("{}.{}", str_of(resolved, "namespace"), str_of(resolved, "tool"));
    let entry = catalog_entry(&catalog_for(provider, gate), &name)?;
    let args = resolved.get("arguments").filter(|a| is_record(a))?;
    let paths = null_structured_item_paths(args, &entry.input_schema);
    (!paths.is_empty()).then(|| text("error.agent.toolCallNullValue").replace("{name}", &name).replace("{paths}", &paths.join(", ")))
}

pub fn deferred_call(params: &Value) -> Value {
    let Ok(call) = parse_call(params.get("arguments").unwrap_or(&Value::Null)) else { return Value::Null };
    match call.name.as_deref().or(call.tool.as_deref()).map(js_trim).filter(|n| !n.is_empty()) {
        Some(name) => json!({ "name": name, "arguments": call.arguments }),
        None => Value::Null,
    }
}

fn words(text: &str) -> Vec<String> {
    static SPLIT: OnceLock<Regex> = OnceLock::new();
    re(&SPLIT, r"[^\p{L}\p{N}]+").split(&text.to_lowercase()).filter_map(Result::ok).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

struct SearchTerms {
    queries: Vec<String>,
    terms: Vec<String>,
    limit: Option<usize>,
}

fn search_terms(arguments: &Value) -> Option<SearchTerms> {
    let parsed = parse_search(arguments)?;
    let queries: Vec<String> = parsed.queries.iter().chain(parsed.query.iter()).map(|q| q.to_lowercase()).collect();
    let mut terms: Vec<String> = Vec::new();
    for w in queries.iter().flat_map(|q| words(q)) {
        if !terms.contains(&w) {
            terms.push(w);
        }
    }
    Some(SearchTerms { queries, terms, limit: parsed.limit })
}

pub fn names_in_search(params: &Value, names: &[String]) -> Vec<String> {
    let search = if str_of(params, "tool") == "tool_search" { search_terms(params.get("arguments").unwrap_or(&Value::Null)) } else { None };
    let Some(search) = search else { return vec![] };
    names.iter().filter(|n| {
        let w = words(n);
        !w.is_empty() && w.iter().all(|x| search.terms.contains(x))
    }).cloned().collect()
}

fn is_discovery_tool(name: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^codebot\.tool_(?:search|describe|call)$").is_match(&qualified_tool_name(name)).unwrap_or(false)
}

pub fn may_name_mcp_tool(names: &[String]) -> bool {
    names.iter().any(|n| !is_discovery_tool(n))
}

fn unknown_tool_names_text(names: &[String]) -> String {
    let discovery: Vec<&String> = names.iter().filter(|n| is_discovery_tool(n)).collect();
    let other: Vec<&String> = names.iter().filter(|n| !is_discovery_tool(n)).collect();
    let join = |v: &[&String]| v.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
    let mut parts: Vec<String> = Vec::new();
    if !other.is_empty() {
        parts.push(text("error.agent.toolDescribeUnknownNames").replace("{names}", &join(&other)));
    }
    if !discovery.is_empty() {
        parts.push(text("error.agent.toolDescribeDiscoveryNames").replace("{names}", &join(&discovery)));
    }
    parts.join(" ")
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiscoverError {
    pub message: String,
    /// Set for `UnknownToolNamesError`.
    pub names: Option<Vec<String>>,
}

fn slice_units(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let u: Vec<u16> = s.encode_utf16().take(n).collect();
    String::from_utf16_lossy(&u)
}

pub fn discover_tools(params: &Value, provider: &str, gate: &Gate) -> Result<Value, DiscoverError> {
    let catalog = catalog_for(provider, gate);
    let arguments = params.get("arguments").unwrap_or(&Value::Null);
    let invalid = || DiscoverError { message: text("error.agent.toolRequestInvalid"), names: None };
    if str_of(params, "tool") == "tool_search" {
        let search = search_terms(arguments).ok_or_else(invalid)?;
        struct Hit {
            entry: &'static Entry,
            index: usize,
            exact: bool,
            strong: bool,
            score: usize,
        }
        let mut matches: Vec<Hit> = catalog
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let name_words: HashSet<String> = words(&entry.name).into_iter().collect();
                let desc_words: HashSet<String> = words(&entry.description).into_iter().collect();
                let exact = search.queries.iter().any(|q| *q == entry.name || *q == entry.tool);
                let strong = exact || words(&entry.tool).iter().all(|w| search.terms.contains(w));
                let score = search.terms.iter().map(|t| if name_words.contains(t) { 3 } else if desc_words.contains(t) { 1 } else { 0 }).sum();
                Hit { entry, index, exact, strong, score }
            })
            .filter(|h| h.exact || h.score > 0)
            .collect();
        matches.sort_by(|a, b| b.exact.cmp(&a.exact).then(b.score.cmp(&a.score)).then(a.index.cmp(&b.index)));
        let mut found: Vec<(&Entry, bool)> = matches.iter().take(search.limit.unwrap_or(5)).map(|h| (h.entry, h.strong)).collect();
        let mut ready: Vec<&Entry> = Vec::new();
        for (e, strong) in found.iter().filter(|(_, s)| *s).take(READY_SEARCH_RESULTS) {
            let _ = strong;
            ready.push(e);
        }
        let same = |a: &Entry, b: &Entry| a.name == b.name;
        let workflow_search = search.terms.iter().any(|t| t == "workflow" || t == "workflows");
        if workflow_search {
            ready.retain(|e| matches.iter().any(|m| same(m.entry, e) && m.exact));
        }
        if workflow_search || search.terms.iter().any(|t| t == "canvas" || t == "canvases") {
            for e in data().catalog.iter().filter(|e| e.namespace == CODEBOT && words(&e.tool).iter().any(|w| w == "workflow" || w == "workflows")) {
                if !found.iter().any(|(f, _)| same(f, e)) {
                    found.push((e, true));
                }
                if !ready.iter().any(|r| same(r, e)) {
                    ready.push(e);
                }
            }
        }
        if ready.iter().any(|e| e.namespace == BROWSER) {
            let script = require_tool("codebot_browser.run_script");
            if !found.iter().any(|(f, _)| same(f, script)) {
                found.push((script, true));
            }
            if !ready.iter().any(|r| same(r, script)) {
                ready.push(script);
            }
        }
        let tools: Vec<Value> = found
            .iter()
            .map(|(e, _)| {
                let description = description_of(&e.name, &e.description, gate);
                if ready.iter().any(|r| same(r, e)) {
                    json!({ "name": e.name, "description": description, "inputSchema": e.input_schema })
                } else {
                    json!({ "name": e.name, "description": slice_units(description, 180) })
                }
            })
            .collect();
        let guidance = tool_guidance_for(&ready, gate);
        let mut result = Map::new();
        if !ready.is_empty() {
            result.insert("call".into(), json!(data().call_note));
        }
        result.insert("tools".into(), json!(tools));
        if !guidance.is_empty() {
            result.insert("guidance".into(), json!(guidance));
        }
        if !gate.browser || workflow_search || found.iter().any(|(e, _)| e.namespace == BROWSER) {
            return Ok(Value::Object(result));
        }
        result.insert("note".into(), json!(data().browser_search_note));
        return Ok(Value::Object(result));
    }
    let parsed = parse_describe(arguments).ok_or_else(invalid)?;
    let mut names: Vec<String> = Vec::new();
    for n in parsed.names.into_iter().chain(parsed.name) {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    let mut entries: Vec<&Entry> = Vec::new();
    let mut not_found: Vec<String> = Vec::new();
    for name in names {
        match catalog_entry(&catalog, &name) {
            Some(e) => {
                if !entries.iter().any(|x| x.name == e.name) {
                    entries.push(e);
                }
            }
            None => not_found.push(name),
        }
    }
    if entries.is_empty() {
        return Err(DiscoverError { message: unknown_tool_names_text(&not_found), names: Some(not_found) });
    }
    let mut result = Map::new();
    result.insert("call".into(), json!(data().call_note));
    result.insert("tools".into(), json!(entries.iter().map(|e| json!({ "name": e.name, "description": description_of(&e.name, &e.description, gate), "inputSchema": e.input_schema })).collect::<Vec<_>>()));
    result.insert("guidance".into(), json!(tool_guidance_for(&entries, gate)));
    if !not_found.is_empty() {
        result.insert("note".into(), json!(unknown_tool_names_text(&not_found)));
        let mut with_names = Map::new();
        for (k, v) in result {
            if k == "note" {
                with_names.insert("notFound".into(), json!(not_found));
            }
            with_names.insert(k, v);
        }
        return Ok(Value::Object(with_names));
    }
    Ok(Value::Object(result))
}

/// `runtime:toolCatalog.*`.
pub fn call(name: &str, p: &Value) -> Option<Result<Value, crate::service::ServiceError>> {
    let null = Value::Null;
    let gate = Gate::from_json(p.get("gate").unwrap_or(&null));
    let provider = str_of(p, "provider");
    let params = p.get("params").unwrap_or(&null);
    let arr = |k: &str| p.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    let strings = |k: &str| p.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>()).unwrap_or_default();
    let opt = |s: Option<String>| s.map_or(Value::Null, Value::String);
    Some(Ok(match name {
        "toolHidden" => json!(tool_hidden(str_of(p, "name"), &gate)),
        "toolCatalogNames" => json!(tool_catalog_names(provider, &gate)),
        "visibleToolDefinitions" => Value::Array(visible_tool_definitions(provider, &gate)),
        "visibleDynamicTools" => Value::Array(visible_dynamic_tools(provider, &gate)),
        "withCatalogTools" => Value::Array(with_catalog_tools(&arr("namespaces"), provider, &gate)),
        "withChannelTools" => Value::Array(with_channel_tools(&arr("namespaces"), &gate)),
        "claudeBridgedToolName" => json!(claude_bridged_tool_name(str_of(p, "name"), p.get("input").unwrap_or(&null))),
        "browserToolsPrimer" => browser_tools_primer(),
        "discoverTools" => match discover_tools(params, provider, &gate) {
            Ok(v) => json!({ "ok": v }),
            Err(e) => json!({ "error": e.message, "names": e.names }),
        },
        "givesBrowserSchemas" => json!(gives_browser_schemas(p.get("result").unwrap_or(&null))),
        "deferredCallArgumentsError" => opt(deferred_call_arguments_error(params.get("arguments").unwrap_or(&null), provider, &gate, p.get("note").and_then(Value::as_str))),
        "resolveDeferredTool" => resolve_deferred_tool(params, provider, &gate),
        "deferredNullValueError" => opt(deferred_null_value_error(p.get("resolved").unwrap_or(&null), provider, &gate)),
        "deferredCall" => deferred_call(params),
        "namesInSearch" => json!(names_in_search(params, &strings("names"))),
        "mayNameMcpTool" => json!(may_name_mcp_tool(&strings("names"))),
        _ => return None,
    }))
}

#[cfg(test)]
mod velm_tests {
    use super::*;

    fn file() -> Value {
        serde_json::from_str(include_str!("data/tool-catalog.json")).unwrap()
    }

    fn tools_of(catalog: &[Entry]) -> Vec<&str> {
        catalog.iter().map(|e| e.tool.as_str()).collect()
    }

    #[test]
    fn the_velm_entries_go_right_after_the_last_crm_tool() {
        let v = file();
        let mut catalog: Vec<Entry> = v["catalog"].as_array().unwrap().iter().map(entry_of).collect();
        assert!(catalog.iter().all(|e| !e.tool.starts_with("velm_")), "the data file keeps the Velm tools apart");
        let after = v["velm"]["after"].as_str().unwrap();
        assert!(after.starts_with("crm_"), "{after}");
        let at = catalog.iter().position(|e| e.tool == after).unwrap();
        let next = catalog[at + 1].tool.clone();
        let before = catalog.len();
        with_velm(&mut catalog, &v["velm"]);
        let names: Vec<String> =
            codebot_velm_tools::definitions().iter().map(|d| d["name"].as_str().unwrap().to_string()).collect();
        assert_eq!(catalog.len(), before + names.len());
        assert_eq!(tools_of(&catalog[at + 1..at + 1 + names.len()]), names.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(catalog[at + 1 + names.len()].tool, next, "the tools after them keep their place");
        assert!(catalog[at + 1..at + 1 + names.len()].iter().all(|e| e.namespace == CODEBOT && e.name == format!("codebot.{}", e.tool)));
    }

    #[test]
    fn without_the_anchor_they_end_the_codebot_namespace() {
        let v = file();
        let mut catalog: Vec<Entry> = v["catalog"].as_array().unwrap().iter().map(entry_of).collect();
        let last = catalog.iter().rposition(|e| e.namespace == CODEBOT).unwrap();
        let velm = json!({ "after": "no_such_tool", "catalog": v["velm"]["catalog"].clone() });
        with_velm(&mut catalog, &velm);
        assert_eq!(catalog[last + 1].tool, "velm_list_boards");
        assert!(catalog[last + 1 + codebot_velm_tools::TOOL_NAMES.len()].namespace != CODEBOT);
    }

    /// The data file holds what the TS advertises for the tools the crate defines (the vitest freshness check runs the
    /// generator; this one fails first when the crate's definitions change).
    #[test]
    fn the_velm_entries_are_the_crates_definitions_as_the_ts_advertises_them() {
        let v = file();
        let entries = v["velm"]["catalog"].as_array().unwrap();
        let definitions = codebot_velm_tools::definitions();
        assert_eq!(entries.len(), definitions.len());
        for (entry, definition) in entries.iter().zip(&definitions) {
            let name = definition["name"].as_str().unwrap();
            assert!(codebot_velm_tools::TOOL_NAMES.contains(&name), "{name}");
            assert_eq!(entry["tool"], definition["name"]);
            assert_eq!(entry["description"], definition["description"], "{name}");
            // `advertisedJsonSchema`: the same properties without validation keys, the same required names.
            let advertised = &entry["inputSchema"];
            let compacted = crate::schemas::compact(&definition["inputSchema"]).unwrap();
            assert_eq!(advertised["properties"], compacted["properties"], "{name}");
            let set = |x: &Value| -> HashSet<String> {
                x.as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
            };
            assert_eq!(set(&advertised["required"]), set(&definition["inputSchema"]["required"]), "{name}");
            assert_eq!(advertised["additionalProperties"], json!(false), "{name}");
        }
    }
}
