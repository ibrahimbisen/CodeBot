//! Shared helpers of the thread lifecycle port: dependency calls (Effect failures and defects), error values, the
//! client of a call, file paths and JSON in JavaScript property order.
//!
//! Failures and defects. TS separates an Effect failure (a dependency that answers an Effect, `threadIo`, `threadStep`)
//! from a defect (a synchronous dependency that throws in the body of an `Effect.fn`). `Effect.result`, `Effect.catch` and
//! `Effect.orElseSucceed` see only failures; a defect goes up to the caller unchanged. Here both are
//! [`TurnError::Port`] with the error JSON; a defect has `"defect": true` in it ([`sync`], [`throw`]). `threadStep` and
//! `Effect.catchDefect` turn a defect into a failure ([`as_failure`]).
use crate::turn_lifecycle::{PortError, TurnError, TurnPorts};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub type Res<T> = Result<T, TurnError>;

/// A dependency that answers an Effect, or the file system through `threadIo`: its failure is an Effect failure. Other
/// operations of the lifecycle may run while it waits, as at a `yield*`: read the state again after it.
pub fn effect(ports: &mut dyn TurnPorts, name: &str, args: &[Value]) -> Res<Value> {
    ports.call_waiting(name, args, &mut || {}).map_err(|PortError(text)| TurnError::Port(text))
}

/// A synchronous dependency called in the body of an `Effect.fn` (or of a plain method): a throw is a defect.
pub fn sync(ports: &mut dyn TurnPorts, name: &str, args: &[Value]) -> Res<Value> {
    ports.call(name, args).map_err(|PortError(text)| defect_of(&text))
}

/// The error JSON of a port failure text (`{kind, message, ...}`); a plain text is an `Error` with that message.
pub fn error_json(text: &str) -> Value {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(map)) if map.get("kind").is_some_and(Value::is_string) => Value::Object(map),
        _ => json!({ "kind": "Error", "message": text }),
    }
}

fn defect_of(text: &str) -> TurnError {
    let mut error = error_json(text);
    error["defect"] = Value::Bool(true);
    TurnError::Port(error.to_string())
}

/// `throw new Error(message)` in the body of an `Effect.fn`: a defect.
pub fn throw(message: &str) -> TurnError {
    TurnError::Port(json!({ "kind": "Error", "message": message, "defect": true }).to_string())
}

/// `Effect.fail(new ErrorClass(...))` of an error made here: `{kind, message, extra...}`.
pub fn failure(kind: &str, message: &str, extra: &[(&str, Value)]) -> TurnError {
    let mut error = Map::new();
    error.insert("kind".into(), json!(kind));
    error.insert("message".into(), json!(message));
    for (key, value) in extra {
        error.insert((*key).to_string(), value.clone());
    }
    TurnError::Port(Value::Object(error).to_string())
}

/// The text of an error as a port answers it: the error JSON, with the defect mark.
pub fn error_text(e: &TurnError) -> String {
    match e {
        TurnError::Port(text) => text.clone(),
        TurnError::Unsupported(reason) => json!({ "kind": "Error", "message": reason, "defect": true }).to_string(),
    }
}

pub fn is_defect(e: &TurnError) -> bool {
    match e {
        TurnError::Port(text) => error_json(text).get("defect") == Some(&Value::Bool(true)),
        TurnError::Unsupported(_) => true,
    }
}

/// `threadStep` / `Effect.catchDefect`: a defect becomes a failure with the same error.
pub fn as_failure(e: TurnError) -> TurnError {
    match e {
        TurnError::Port(text) => {
            let mut error = error_json(&text);
            match error.as_object_mut().and_then(|o| o.shift_remove("defect")) {
                Some(_) => TurnError::Port(error.to_string()),
                None => TurnError::Port(text),
            }
        }
        other => other,
    }
}

/// The error of a failure (the `cause` the TS code reads), without the defect mark.
pub fn error_of(e: &TurnError) -> Value {
    match e {
        TurnError::Port(text) => {
            let mut error = error_json(text);
            if let Some(o) = error.as_object_mut() {
                o.shift_remove("defect");
            }
            error
        }
        TurnError::Unsupported(reason) => json!({ "kind": "Error", "message": reason }),
    }
}

/// The JSON of an `Error` given to a hook (`logReleaseFailure(provider, error)`): `{"$error": message}`.
pub fn hook_error(error: &Value) -> Value {
    json!({ "$error": error.get("message").and_then(Value::as_str).unwrap_or("") })
}

/// `missingSessionFile(error)`: a file-system error with code `ENOENT`.
pub fn missing_file(e: &TurnError) -> bool {
    error_of(e).get("code").and_then(Value::as_str) == Some("ENOENT")
}

/// `isProviderTimeout(error)`: `CodexCliError` with code `timeout`, `TimeoutError` or `RequestTimeoutError`.
pub fn is_provider_timeout(error: &Value) -> bool {
    match error.get("kind").and_then(Value::as_str) {
        Some("CodexCliError") => error.get("code").and_then(Value::as_str) == Some("timeout"),
        Some("TimeoutError" | "RequestTimeoutError") => true,
        _ => false,
    }
}

// ---------------------------------------------------------------- clients

/// The `AgentClient` of a call: its id (TS compares clients with `===`) and the members the lifecycle reads. JSON
/// `{"$client": id, "provider", "turnContext", "methods"}`; `methods` lists the optional members it has
/// (`releaseThread`, `nameThread`, `holdsBackgroundWork`, `mcpToolsFixedAtStart`, `archiveThread`, `newestTurnId`,
/// `catalogAsMcpTools`, `sessionMcpServerName`, `readHistory`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    pub id: String,
    pub provider: String,
    pub turn_context: bool,
    pub methods: Vec<String>,
}

impl Client {
    pub fn from_json(value: &Value) -> Option<Client> {
        let id = value.get("$client")?.as_str()?.to_string();
        Some(Client {
            id,
            provider: value.get("provider").and_then(Value::as_str).unwrap_or("").to_string(),
            turn_context: value.get("turnContext").and_then(Value::as_bool) == Some(true),
            methods: value
                .get("methods")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default(),
        })
    }

    pub fn to_json(&self) -> Value {
        json!({ "$client": self.id, "provider": self.provider, "turnContext": self.turn_context, "methods": self.methods })
    }

    /// The client as a port argument.
    pub fn arg(&self) -> Value {
        json!({ "$client": self.id })
    }

    pub fn has(&self, method: &str) -> bool {
        self.methods.iter().any(|m| m == method)
    }

    pub fn is(&self, other: Option<&Client>) -> bool {
        other.is_some_and(|c| c.id == self.id)
    }
}

/// The id of a client in a port answer or a parameter: `{"$client": id, ...}`, `{"id": id}` or a bare id.
pub fn client_id_of(value: &Value) -> Option<&str> {
    match value {
        Value::String(id) => Some(id.as_str()),
        Value::Object(o) => o.get("$client").or_else(|| o.get("id")).and_then(Value::as_str),
        _ => None,
    }
}

/// `answer === client`: TS compares clients by identity, here by id.
pub fn same_client(answer: &Value, client: &Client) -> bool {
    client_id_of(answer) == Some(client.id.as_str())
}

/// A client in a port answer or a parameter; `None` for `undefined` / `null`. A full client JSON is read as it is; a
/// reference without `provider` (a bare id, `{"$client": id}`) is described by the host port `clients.describe [id]`,
/// which answers the full JSON. That port is not a TS call: the recordings send full clients.
pub fn resolve_client(ports: &mut dyn TurnPorts, value: &Value) -> Res<Option<Client>> {
    if value.is_null() {
        return Ok(None);
    }
    if value.get("provider").is_some()
        && let Some(client) = Client::from_json(value)
    {
        return Ok(Some(client));
    }
    let Some(id) = client_id_of(value) else { return Ok(None) };
    let described = sync(ports, "clients.describe", &[json!(id)])?;
    Ok(Client::from_json(&described))
}

// ---------------------------------------------------------------- values

pub fn gs<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// The elements of a JSON array (none for another value).
pub fn arr(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// An element of `Array.prototype.join` / `toString`: `undefined` and `null` are empty, the rest as `String(value)`.
pub fn join_text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        other => text_of(other),
    }
}

/// `${value}` of a JSON value in a template string.
pub fn text_of(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) => "null".into(),
        Some(Value::Number(n)) => codebot_contracts::ui_blocks::js::json_number_text(n),
        Some(other) => other.to_string(),
    }
}

/// JS truthiness of a JSON value (`undefined` = `None`).
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `isDynamicRecord(value)`: an object, not an array.
pub fn is_record(v: &Value) -> bool {
    v.is_object()
}

/// `getRecord(record, key)`.
pub fn get_record<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    v.filter(|v| v.is_object()).and_then(|v| v.get(key)).filter(|v| v.is_object())
}

/// `getString(record, key)`.
pub fn get_string<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a str> {
    v.filter(|v| v.is_object()).and_then(|v| v.get(key)).and_then(Value::as_str)
}

/// `getArray(record, key)`.
pub fn get_array<'a>(v: Option<&'a Value>, key: &str) -> &'a [Value] {
    v.filter(|v| v.is_object()).and_then(|v| v.get(key)).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// A JS array index (`"0"`, `"12"`; not `"01"`): such keys come first in a JS object, in ascending order.
pub fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.parse::<u64>().ok().filter(|&n| n < u64::from(u32::MAX)).map(|n| n as u32)
}

/// The property order of a JS object with these keys: array indexes first (ascending), then the others in insertion
/// order.
pub fn js_order(map: Map<String, Value>) -> Map<String, Value> {
    if !map.keys().any(|k| array_index(k).is_some()) {
        return map;
    }
    let mut indexed: Vec<(u32, String, Value)> = Vec::new();
    let mut rest: Vec<(String, Value)> = Vec::new();
    for (k, v) in map {
        match array_index(&k) {
            Some(n) => indexed.push((n, k, v)),
            None => rest.push((k, v)),
        }
    }
    indexed.sort_by_key(|(n, _, _)| *n);
    let mut out = Map::new();
    for (_, k, v) in indexed {
        out.insert(k, v);
    }
    for (k, v) in rest {
        out.insert(k, v);
    }
    out
}

/// `{ ...a, ...b }`: the keys of `b` replace those of `a` in place, new keys follow (JS order).
pub fn spread_into(target: &mut Map<String, Value>, source: &Value) {
    if let Some(o) = source.as_object() {
        for (k, v) in o {
            target.insert(k.clone(), v.clone());
        }
    }
}

/// `Array.prototype.sort()` of strings: UTF-16 code-unit order.
pub fn js_sort(list: &mut [String]) {
    list.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
}

/// `JSON.stringify(value)` of a JSON value: numbers as JS prints them (`1e+21`, `0.000001`, `100000000000000000000`,
/// where `serde_json` writes `1e21`, `1e-6`, `1e20`), strings and keys as `serde_json` escapes them (the same escapes),
/// objects in their map order. For the texts that are hashed or stored (tool fingerprints, tool manifests), so that a
/// manifest that the TS app wrote still matches.
pub fn js_json(value: &Value) -> String {
    let mut out = String::new();
    write_js_json(value, &mut out);
    out
}

fn write_js_json(value: &Value, out: &mut String) {
    match value {
        Value::Number(n) => out.push_str(&codebot_contracts::ui_blocks::js::json_number_text(n)),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_js_json(item, out);
            }
            out.push(']');
        }
        Value::Object(entries) => {
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_js_json(item, out);
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

pub fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------- paths

/// `path.join(...parts)` of Node: `path.win32.join` when `windows`, else `path.posix.join`.
pub fn join(windows: bool, parts: &[&str]) -> String {
    if windows { join_win32(parts) } else { join_posix(parts) }
}

pub fn join_posix(parts: &[&str]) -> String {
    let joined = parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join("/");
    if joined.is_empty() {
        return ".".into();
    }
    normalize_posix(&joined)
}

/// `path.posix.normalize`.
pub fn normalize_posix(path: &str) -> String {
    let absolute = path.starts_with('/');
    let trailing = path.ends_with('/');
    let mut out: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|last| *last != "..") {
                    out.pop();
                } else if !absolute {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    let mut text = out.join("/");
    if text.is_empty() && !absolute {
        text = ".".into();
    }
    if trailing && !text.is_empty() && text != "." {
        text.push('/');
    } else if trailing && text == "." {
        text = "./".into();
    }
    if absolute { format!("/{text}") } else { text }
}

/// `normalizeString(path, allowAboveRoot, separator, isPathSeparator)` of Node's `path` module, over code points (the
/// separators are ASCII, so the indexes agree with the UTF-16 ones of JS).
fn normalize_string(path: &[char], allow_above_root: bool, separator: char, is_separator: fn(char) -> bool) -> String {
    let mut res: Vec<char> = Vec::new();
    let mut last_segment_length = 0usize;
    let mut last_slash: isize = -1;
    let mut dots: i32 = 0;
    let mut code = '\0';
    for i in 0..=path.len() {
        if i < path.len() {
            code = path[i];
        } else if is_separator(code) {
            break;
        } else {
            code = '/';
        }
        if is_separator(code) {
            if last_slash == i as isize - 1 || dots == 1 {
                // NOOP
            } else if dots == 2 {
                let ends_in_dots = res.len() >= 2 && last_segment_length == 2 && res[res.len() - 1] == '.' && res[res.len() - 2] == '.';
                if !ends_in_dots {
                    if res.len() > 2 {
                        match res.iter().rposition(|c| *c == separator) {
                            None => {
                                res.clear();
                                last_segment_length = 0;
                            }
                            Some(at) => {
                                res.truncate(at);
                                last_segment_length = (res.len() as isize - 1 - res.iter().rposition(|c| *c == separator).map_or(-1, |p| p as isize)) as usize;
                            }
                        }
                        last_slash = i as isize;
                        dots = 0;
                        continue;
                    } else if !res.is_empty() {
                        res.clear();
                        last_segment_length = 0;
                        last_slash = i as isize;
                        dots = 0;
                        continue;
                    }
                }
                if allow_above_root {
                    if !res.is_empty() {
                        res.push(separator);
                    }
                    res.extend(['.', '.']);
                    last_segment_length = 2;
                }
            } else {
                let segment = &path[(last_slash + 1) as usize..i];
                if !res.is_empty() {
                    res.push(separator);
                }
                res.extend_from_slice(segment);
                last_segment_length = (i as isize - last_slash - 1) as usize;
            }
            last_slash = i as isize;
            dots = 0;
        } else if code == '.' && dots != -1 {
            dots += 1;
        } else {
            dots = -1;
        }
    }
    res.into_iter().collect()
}

fn win32_separator(c: char) -> bool {
    c == '/' || c == '\\'
}

/// `isWindowsDeviceRoot(code)`: an ASCII letter.
fn win32_device_root(c: char) -> bool {
    c.is_ascii_alphabetic()
}

fn text(chars: &[char]) -> String {
    chars.iter().collect()
}

/// `path.win32.join` of Node 24. Not ported: the reserved device names (`CON:`, `COM1:`, ...), which no path of this
/// module can hold (Windows does not allow them as folder names).
fn join_win32(parts: &[&str]) -> String {
    let path: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    let Some(first) = path.first() else { return ".".into() };
    let first: Vec<char> = first.chars().collect();
    let mut joined: Vec<char> = path.join("\\").chars().collect();
    let mut needs_replace = true;
    let mut slash_count = 0;
    if first.first().copied().is_some_and(win32_separator) {
        slash_count += 1;
        if first.len() > 1 && win32_separator(first[1]) {
            slash_count += 1;
            if first.len() > 2 {
                if win32_separator(first[2]) {
                    slash_count += 1;
                } else {
                    // a UNC path in the first part
                    needs_replace = false;
                }
            }
        }
    }
    if needs_replace {
        while slash_count < joined.len() && win32_separator(joined[slash_count]) {
            slash_count += 1;
        }
        if slash_count >= 2 {
            joined = std::iter::once('\\').chain(joined[slash_count..].iter().copied()).collect();
        }
    }
    normalize_win32(&joined)
}

/// `path.win32.normalize` of Node 24 (without the reserved device names, see [`join_win32`]).
fn normalize_win32(path: &[char]) -> String {
    let len = path.len();
    if len == 0 {
        return ".".into();
    }
    if len == 1 {
        return if path[0] == '/' { "\\".into() } else { text(path) };
    }
    let mut root_end = 0;
    let mut device: Option<String> = None;
    let mut absolute = false;
    if win32_separator(path[0]) {
        absolute = true;
        if win32_separator(path[1]) {
            let mut j = 2;
            let mut last = j;
            while j < len && !win32_separator(path[j]) {
                j += 1;
            }
            if j < len && j != last {
                let first_part = text(&path[last..j]);
                last = j;
                while j < len && win32_separator(path[j]) {
                    j += 1;
                }
                if j < len && j != last {
                    last = j;
                    while j < len && !win32_separator(path[j]) {
                        j += 1;
                    }
                    if j == len || j != last {
                        if first_part == "." || first_part == "?" {
                            // a device root (`\\\\.\\PHYSICALDRIVE0`, `\\\\?\\C:\\...`)
                            device = Some(format!("\\\\{first_part}"));
                            root_end = 4;
                        } else if j == len {
                            // a UNC root only
                            return format!("\\\\{first_part}\\{}\\", text(&path[last..]));
                        } else {
                            device = Some(format!("\\\\{first_part}\\{}", text(&path[last..j])));
                            root_end = j;
                        }
                    }
                }
            }
        } else {
            root_end = 1;
        }
    } else if path.iter().position(|c| *c == ':') == Some(1) && win32_device_root(path[0]) {
        device = Some(text(&path[..2]));
        root_end = 2;
        if len > 2 && win32_separator(path[2]) {
            absolute = true;
            root_end = 3;
        }
    }
    let mut tail = if root_end < len { normalize_string(&path[root_end..], !absolute, '\\', win32_separator) } else { String::new() };
    if tail.is_empty() && !absolute {
        tail = ".".into();
    }
    if !tail.is_empty() && win32_separator(path[len - 1]) {
        tail.push('\\');
    }
    if !absolute && device.is_none() && path.contains(&':') {
        // CVE-2024-36139: a relative path must not turn into a drive path.
        let t: Vec<char> = tail.chars().collect();
        if t.len() >= 2 && win32_device_root(t[0]) && t[1] == ':' {
            return format!(".\\{tail}");
        }
        if path.iter().enumerate().any(|(index, c)| *c == ':' && (index == len - 1 || win32_separator(path[index + 1]))) {
            return format!(".\\{tail}");
        }
    }
    match device {
        None if absolute => format!("\\{tail}"),
        None => tail,
        Some(device) if absolute => format!("{device}\\{tail}"),
        Some(device) => format!("{device}{tail}"),
    }
}

/// `path.dirname` of Node 24 (`path.win32.dirname` when `windows`).
pub fn dirname(windows: bool, path: &str) -> String {
    let p: Vec<char> = path.chars().collect();
    let len = p.len();
    if len == 0 {
        return ".".into();
    }
    if !windows {
        let has_root = p[0] == '/';
        let end = (1..len).rev().scan(true, |matched_slash, i| {
            if p[i] == '/' {
                Some((!*matched_slash).then_some(i))
            } else {
                *matched_slash = false;
                Some(None)
            }
        });
        return match end.flatten().next() {
            None if has_root => "/".into(),
            None => ".".into(),
            Some(1) if has_root => "//".into(),
            Some(end) => text(&p[..end]),
        };
    }
    if len == 1 {
        return if win32_separator(p[0]) { path.to_string() } else { ".".into() };
    }
    let mut root_end: Option<usize> = None;
    let mut offset = 0;
    if win32_separator(p[0]) {
        root_end = Some(1);
        offset = 1;
        if win32_separator(p[1]) {
            let mut j = 2;
            let mut last = j;
            while j < len && !win32_separator(p[j]) {
                j += 1;
            }
            if j < len && j != last {
                last = j;
                while j < len && win32_separator(p[j]) {
                    j += 1;
                }
                if j < len && j != last {
                    last = j;
                    while j < len && !win32_separator(p[j]) {
                        j += 1;
                    }
                    if j == len {
                        // a UNC root only
                        return path.to_string();
                    }
                    if j != last {
                        root_end = Some(j + 1);
                        offset = j + 1;
                    }
                }
            }
        }
    } else if win32_device_root(p[0]) && p[1] == ':' {
        let end = if len > 2 && win32_separator(p[2]) { 3 } else { 2 };
        root_end = Some(end);
        offset = end;
    }
    let mut end: Option<usize> = None;
    let mut matched_slash = true;
    for i in (offset..len).rev() {
        if win32_separator(p[i]) {
            if !matched_slash {
                end = Some(i);
                break;
            }
        } else {
            matched_slash = false;
        }
    }
    match end.or(root_end) {
        None => ".".into(),
        Some(end) => text(&p[..end]),
    }
}

/// `path.basename(path)` of Node 24 (`path.win32.basename` when `windows`: a drive prefix is not a separator).
pub fn basename(windows: bool, path: &str) -> String {
    let p: Vec<char> = path.chars().collect();
    let is_separator = |c: char| if windows { win32_separator(c) } else { c == '/' };
    let mut start = if windows && p.len() >= 2 && win32_device_root(p[0]) && p[1] == ':' { 2 } else { 0 };
    let mut end: Option<usize> = None;
    let mut matched_slash = true;
    for i in (start..p.len()).rev() {
        if is_separator(p[i]) {
            if !matched_slash {
                start = i + 1;
                break;
            }
        } else if end.is_none() {
            matched_slash = false;
            end = Some(i + 1);
        }
    }
    end.map_or_else(String::new, |end| text(&p[start..end]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_paths() {
        assert_eq!(join_posix(&["/obc-user", "provider-work-steps/v2"]), "/obc-user/provider-work-steps/v2");
        assert_eq!(join_posix(&["/work/mia/", ".agents", "skills"]), "/work/mia/.agents/skills");
        assert_eq!(join_posix(&["/a/b", "../c"]), "/a/c");
        assert_eq!(join_posix(&["", "provider-handoffs"]), "provider-handoffs");
        assert_eq!(dirname(false, "/home/u/.codex/skills/pets/SKILL.md"), "/home/u/.codex/skills/pets");
        assert_eq!(basename(false, "/home/u/.codex/skills/pets"), "pets");
        assert_eq!(basename(false, "SKILL.md"), "SKILL.md");
        assert_eq!(dirname(false, "SKILL.md"), ".");
        assert_eq!(dirname(false, "/x"), "/");
        assert_eq!(join(true, &["C:\\Users\\u", "provider-handoffs", "ab"]), "C:\\Users\\u\\provider-handoffs\\ab");
        assert_eq!(basename(true, &dirname(true, "C:\\u\\skills\\pets\\SKILL.md")), "pets");
    }

    /// Expected values from Node 24 `path.win32` / `path.posix` (REV-THREADS; a 4000-case random comparison with Node
    /// also passed when this was written).
    #[test]
    fn node_path_flavours() {
        let win = [
            (&["C:\\Users\\Ünï\\AppData\\Roaming\\OpenBot Code", "provider-handoffs", "ab"][..], "C:\\Users\\Ünï\\AppData\\Roaming\\OpenBot Code\\provider-handoffs\\ab"),
            (&["C:\\Users\\u\\", "provider-work-steps", "v2", "x"][..], "C:\\Users\\u\\provider-work-steps\\v2\\x"),
            (&["C:/Users/u/proj", ".agents/skills"][..], "C:\\Users\\u\\proj\\.agents\\skills"),
            (&["C:\\proj\\..\\other", ".claude/skills"][..], "C:\\other\\.claude\\skills"),
            (&["\\\\server\\share\\proj", ".agents", "skills"][..], "\\\\server\\share\\proj\\.agents\\skills"),
            (&["\\\\server\\share", "x"][..], "\\\\server\\share\\x"),
            (&["//server/share/proj", "x"][..], "\\\\server\\share\\proj\\x"),
            (&["\\\\server\\share\\..\\x", "y"][..], "\\\\server\\share\\x\\y"),
            (&["C:", "x"][..], "C:\\x"),
            (&["C:\\", "x"][..], "C:\\x"),
            (&["", "x"][..], "x"),
            (&["proj", "..", "..", "x"][..], "..\\x"),
            (&["\\proj\\.\\a", "b"][..], "\\proj\\a\\b"),
            (&["C:\\a\\b\\", ".."][..], "C:\\a"),
            (&["C:\\a", "b\\"][..], "C:\\a\\b\\"),
            (&["D:\\work\\😀 dir", ".gemini/skills"][..], "D:\\work\\😀 dir\\.gemini\\skills"),
            (&["\\\\?\\C:\\long\\path", "x"][..], "\\\\?\\C:\\long\\path\\x"),
            (&["C:\\a\\..\\..\\b", "c"][..], "C:\\b\\c"),
        ];
        for (parts, want) in win {
            assert_eq!(join(true, parts), want, "win32.join {parts:?}");
        }
        let posix = [
            (&["/obc-user", "provider-work-steps/v2"][..], "/obc-user/provider-work-steps/v2"),
            (&["//a//b/", "./c/"][..], "/a/b/c/"),
            (&["a", "..", "..", "b"][..], "../b"),
            (&["/a/../..", "b"][..], "/b"),
            (&["/wörk/😀", ".agents/skills"][..], "/wörk/😀/.agents/skills"),
            (&["", ""][..], "."),
            (&["/a", ""][..], "/a"),
            (&["/a/", "/b"][..], "/a/b"),
        ];
        for (parts, want) in posix {
            assert_eq!(join(false, parts), want, "posix.join {parts:?}");
        }
        // `basename(dirname(path))` of the Codex skill paths (`codexPromptSettings`).
        let win_dirs = [
            ("C:\\Users\\u\\.codex\\skills\\pets\\SKILL.md", "C:\\Users\\u\\.codex\\skills\\pets", "pets"),
            ("C:\\SKILL.md", "C:\\", ""),
            ("C:/a/b/SKILL.md", "C:/a/b", "b"),
            ("\\\\server\\share\\x\\SKILL.md", "\\\\server\\share\\x", "x"),
            ("SKILL.md", ".", "."),
            ("C:", "C:", ""),
            ("pets\\SKILL.md", "pets", "pets"),
            ("/home/u/.codex/skills/pets/SKILL.md", "/home/u/.codex/skills/pets", "pets"),
            ("a/b/", "a", "a"),
        ];
        for (path, dir, base) in win_dirs {
            assert_eq!(dirname(true, path), dir, "win32.dirname {path}");
            assert_eq!(basename(true, &dirname(true, path)), base, "win32.basename of dirname {path}");
        }
        let posix_dirs = [
            ("/home/u/.codex/skills/pets/SKILL.md", "/home/u/.codex/skills/pets", "pets"),
            ("SKILL.md", ".", "."),
            ("/x", "/", ""),
            ("/", "/", ""),
            ("a/b/", "a", "a"),
            ("//a", "//", ""),
            ("/a//b//", "/a/", "a"),
            ("", ".", "."),
        ];
        for (path, dir, base) in posix_dirs {
            assert_eq!(dirname(false, path), dir, "posix.dirname {path}");
            assert_eq!(basename(false, &dirname(false, path)), base, "posix.basename of dirname {path}");
        }
    }

    /// `JSON.stringify` texts checked with Node 24.
    #[test]
    fn js_json_numbers() {
        let value: Value = serde_json::from_str(r#"{"a":[1e21,0.000001,1e20,1.5e300,5e-7,-0.0,30,1.25],"é\n":"x \u0001"}"#).unwrap();
        assert_eq!(js_json(&value), "{\"a\":[1e+21,0.000001,100000000000000000000,1.5e+300,5e-7,0,30,1.25],\"é\\n\":\"x\u{2028}\\u0001\"}");
        assert_eq!(text_of(Some(&json!(1e21))), "1e+21");
    }

    #[test]
    fn js_object_order() {
        let mut map = Map::new();
        map.insert("b".into(), json!(1));
        map.insert("10".into(), json!(2));
        map.insert("2".into(), json!(3));
        map.insert("01".into(), json!(4));
        let keys: Vec<String> = js_order(map).keys().cloned().collect();
        assert_eq!(keys, ["2", "10", "b", "01"]);
    }
}
