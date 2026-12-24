//! Builds the exact command line, environment and `initialize` request that the Node SDK
//! (`@anthropic-ai/claude-agent-sdk` 0.3.309, `query()`) builds from its `Options`, so a Rust-launched
//! session gets the same flags and env as the TS one. The input is the options object that
//! `claude-client.ts` passes to `query()`, serialized by the TS adapter with these changes: functions are
//! replaced by markers (`canUseTool: true`, `hooks` with pre-assigned `hookCallbackIds`), SDK MCP servers
//! that have an in-process `instance` are listed in `sdkMcpServers` instead of `mcpServers`.
//! Key order is kept (JS object order) because it shows up in the command line.
//! Differences from the SDK that are left out on purpose: OpenTelemetry trace headers, the SDK debug file.
use serde::{
    Deserialize, Serialize, Serializer,
    de::{self, MapAccess, SeqAccess, Visitor},
    ser::{SerializeMap, SerializeSeq},
};
use serde_json::{Number, Value};
use std::fmt;

/// JSON value whose objects keep insertion order.
#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Num(Number),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl<'de> Deserialize<'de> for J {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = J;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E>(self, v: bool) -> Result<J, E> {
                Ok(J::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<J, E> {
                Ok(J::Num(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<J, E> {
                Ok(J::Num(v.into()))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<J, E> {
                Number::from_f64(v).map(J::Num).ok_or_else(|| E::custom("non-finite number"))
            }
            fn visit_str<E>(self, v: &str) -> Result<J, E> {
                Ok(J::Str(v.to_string()))
            }
            fn visit_string<E>(self, v: String) -> Result<J, E> {
                Ok(J::Str(v))
            }
            fn visit_unit<E>(self) -> Result<J, E> {
                Ok(J::Null)
            }
            fn visit_none<E>(self) -> Result<J, E> {
                Ok(J::Null)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<J, A::Error> {
                let mut v = Vec::new();
                while let Some(x) = a.next_element()? {
                    v.push(x);
                }
                Ok(J::Arr(v))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<J, A::Error> {
                let mut v: Vec<(String, J)> = Vec::new();
                while let Some((k, x)) = a.next_entry::<String, J>()? {
                    // a repeated key keeps its first position and the last value, like a JS object
                    match v.iter_mut().find(|(e, _)| *e == k) {
                        Some(slot) => slot.1 = x,
                        None => v.push((k, x)),
                    }
                }
                Ok(J::Obj(v))
            }
        }
        d.deserialize_any(V)
    }
}

impl Serialize for J {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            J::Null => s.serialize_unit(),
            J::Bool(b) => s.serialize_bool(*b),
            J::Num(n) => n.serialize(s),
            J::Str(t) => s.serialize_str(t),
            J::Arr(a) => {
                let mut q = s.serialize_seq(Some(a.len()))?;
                for x in a {
                    q.serialize_element(x)?;
                }
                q.end()
            }
            J::Obj(o) => {
                let mut m = s.serialize_map(Some(o.len()))?;
                for (k, v) in o {
                    m.serialize_entry(k, v)?;
                }
                m.end()
            }
        }
    }
}

impl J {
    pub fn parse(text: &str) -> Result<J, serde_json::Error> {
        serde_json::from_str(text)
    }
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
    pub fn get(&self, key: &str) -> Option<&J> {
        match self {
            J::Obj(o) => o.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn get_mut(&mut self, key: &str) -> Option<&mut J> {
        match self {
            J::Obj(o) => o.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub(crate) fn set(&mut self, key: &str, value: J) {
        if let J::Obj(o) = self {
            match o.iter_mut().find(|(k, _)| k == key) {
                Some(slot) => slot.1 = value,
                None => o.push((key.to_string(), value)),
            }
        }
    }
    fn remove(&mut self, key: &str) {
        if let J::Obj(o) = self {
            o.retain(|(k, _)| k != key);
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            J::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            J::Bool(b) => Some(*b),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[J]> {
        match self {
            J::Arr(a) => Some(a),
            _ => None,
        }
    }
    fn is_obj(&self) -> bool {
        matches!(self, J::Obj(_))
    }
    /// JS truthiness for the values the SDK tests with `if (x)`.
    fn truthy(&self) -> bool {
        match self {
            J::Null => false,
            J::Bool(b) => *b,
            J::Num(n) => n.as_f64().is_some_and(|f| f != 0.0),
            J::Str(s) => !s.is_empty(),
            _ => true,
        }
    }
    /// Text as JS `String(x)` gives it for strings and numbers.
    fn js_string(&self) -> String {
        match self {
            J::Str(s) => s.clone(),
            J::Num(n) => n.to_string(),
            J::Bool(b) => b.to_string(),
            other => other.to_json(),
        }
    }
}

fn opt<'a>(o: &'a J, key: &str) -> Option<&'a J> {
    o.get(key).filter(|v| !matches!(v, J::Null))
}

/// The SDK's `--flag=value` form.
fn ke(flag: &str, v: &J) -> String {
    format!("{flag}={}", v.js_string())
}

/// The SDK's `Cy`: two arguments, or one `--flag=value` when the value starts with `-`.
fn cy(flag: &str, v: &J) -> Vec<String> {
    let n = v.js_string();
    if n.chars().count() > 1 && n.starts_with('-') { vec![format!("{flag}={n}")] } else { vec![flag.to_string(), n] }
}

const DEEP_ARRAYS: [&str; 5] =
    ["filesystem.denyRead", "filesystem.denyWrite", "network.deniedDomains", "credentials.files", "credentials.envVars"];
const REPLACE_OBJECTS: [&str; 2] = ["ripgrep", "network.tlsTerminate"];
const PROXY_PORTS: [&str; 2] = ["httpProxyPort", "socksProxyPort"];

fn dedupe(items: Vec<J>) -> Vec<J> {
    let mut out: Vec<J> = Vec::new();
    for i in items {
        if !out.contains(&i) {
            out.push(i);
        }
    }
    out
}

/// The SDK's `C9`: deep merge of the sandbox option into the settings file's `sandbox` object.
fn merge_sandbox(existing: Option<&J>, extra: &J, path: &str) -> J {
    let mut r = match existing {
        Some(e @ J::Obj(_)) => e.clone(),
        _ => J::Obj(Vec::new()),
    };
    let J::Obj(entries) = extra else { return r };
    for (k, v) in entries {
        if matches!(k.as_str(), "__proto__" | "constructor" | "prototype") {
            continue;
        }
        let full = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
        let a = r.get(k).cloned();
        let merged = match (&a, v) {
            (Some(J::Arr(x)), J::Arr(y)) if DEEP_ARRAYS.contains(&full.as_str()) => {
                J::Arr(dedupe(x.iter().chain(y.iter()).cloned().collect()))
            }
            (Some(x @ J::Obj(_)), y @ J::Obj(_)) if !REPLACE_OBJECTS.contains(&full.as_str()) => {
                merge_sandbox(Some(x), y, &full)
            }
            _ => v.clone(),
        };
        r.set(k, merged);
    }
    r
}

/// The SDK's `A9`: returns the `settings` text after the sandbox option is merged in.
pub(crate) fn settings_with_sandbox(settings: Option<&J>, sandbox: &J) -> Result<String, String> {
    let text = settings.and_then(J::as_str).map(str::to_string);
    if let Some(t) = &text {
        let t = t.trim();
        if !(t.starts_with('{') && t.ends_with('}')) {
            return Err("Cannot use both a settings file path and the sandbox option. Include the sandbox configuration in your settings file instead.".into());
        }
    }
    let mut base = text.and_then(|t| J::parse(&t).ok()).unwrap_or(J::Obj(Vec::new()));
    if !base.is_obj() {
        base = J::Obj(Vec::new());
    }
    let mut merged = merge_sandbox(base.get("sandbox"), sandbox, "");
    let cred_deny = sandbox
        .get("credentials")
        .and_then(|c| c.get("files"))
        .and_then(J::as_arr)
        .is_some_and(|f| f.iter().any(|x| x.get("mode").and_then(J::as_str) == Some("deny")));
    let fs_given = sandbox.get("filesystem").is_some() || cred_deny;
    if fs_given
        && sandbox.get("filesystem").and_then(|f| f.get("disabled")).is_none()
        && merged.get("filesystem").and_then(|f| f.get("disabled")).and_then(J::as_bool) == Some(true)
        && let Some(f) = merged.get_mut("filesystem")
    {
        f.remove("disabled");
    }
    let net = sandbox.get("network");
    let net_given = net.is_some_and(|n| {
        n.get("allowedDomains").is_some()
            || n.get("deniedDomains").and_then(J::as_arr).is_some_and(|d| !d.is_empty())
            || n.get("strictAllowlist").and_then(J::as_bool) == Some(true)
    });
    if net_given && let Some(pn) = merged.get_mut("network").filter(|n| n.is_obj()) {
        for port in PROXY_PORTS {
            if net.and_then(|n| n.get(port)).is_none() {
                pn.remove(port);
            }
        }
    }
    if sandbox.get("enabled").and_then(J::as_bool) == Some(true) && merged.get("failIfUnavailable").is_none() {
        merged.set("failIfUnavailable", J::Bool(true));
    }
    base.set("sandbox", merged);
    Ok(base.to_json())
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SpawnPlan {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    /// Ordered, complete environment of the CLI process.
    pub env: Vec<(String, String)>,
    /// The body of the `initialize` control request.
    pub initialize: Value,
    /// Names of the in-process MCP servers served over the control channel.
    pub sdk_mcp_servers: Vec<String>,
    pub executable: String,
    pub native: bool,
}

fn env_has(env: &[(String, String)], name: &str) -> bool {
    env.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
}

fn env_set(env: &mut Vec<(String, String)>, name: &str, value: &str) {
    match env.iter_mut().find(|(k, _)| k == name) {
        Some(slot) => slot.1 = value.to_string(),
        None => env.push((name.to_string(), value.to_string())),
    }
}

/// `options` is the object described in the module doc; `process_env` is used when `options.env` is absent.
pub fn plan(options: &J, process_env: &[(String, String)]) -> Result<SpawnPlan, String> {
    let get = |k: &str| opt(options, k);
    let empty = J::Obj(Vec::new());
    let sdk_version = "0.3.309";

    // ---- environment (Tv + cv.initialize) ----
    let explicit_env = matches!(get("env"), Some(J::Obj(_)));
    let mut env: Vec<(String, String)> = match get("env") {
        Some(J::Obj(o)) => o.iter().map(|(k, v)| (k.clone(), v.js_string())).collect(),
        _ => process_env.to_vec(),
    };
    if !env.iter().any(|(k, v)| k == "CLAUDE_CODE_ENTRYPOINT" && !v.is_empty()) {
        env_set(&mut env, "CLAUDE_CODE_ENTRYPOINT", "sdk-ts");
    }
    if !env.iter().any(|(k, v)| k == "CLAUDE_AGENT_SDK_VERSION" && !v.is_empty()) {
        env_set(&mut env, "CLAUDE_AGENT_SDK_VERSION", sdk_version);
    }
    if get("enableFileCheckpointing").is_some_and(J::truthy) {
        env_set(&mut env, "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "true");
    }
    if !env_has(&env, "CLAUDE_CODE_SDK_READS_SESSION_STATE") {
        env_set(&mut env, "CLAUDE_CODE_SDK_READS_SESSION_STATE", "1");
    }
    if !explicit_env {
        for name in
            ["CLAUDE_CODE_QUESTION_EXTENDED", "CLAUDE_CODE_QUESTION_OPTIONAL_DESCRIPTIONS", "CLAUDE_CODE_AGENT_PROGRESS_SUMMARIES"]
        {
            env.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        }
    }
    if let Some(dir) = get("resumeConfigDir").and_then(J::as_str) {
        env_set(&mut env, "CLAUDE_CONFIG_DIR", dir);
    }
    env.retain(|(k, _)| k != "NODE_OPTIONS");
    let debug_on = env.iter().any(|(k, v)| k == "DEBUG_CLAUDE_AGENT_SDK" && !matches!(v.as_str(), "" | "0" | "false"));
    if debug_on {
        env_set(&mut env, "DEBUG", "1");
    } else {
        env.retain(|(k, _)| k != "DEBUG");
    }

    // ---- arguments (cv.initialize) ----
    let mut w: Vec<String> =
        ["--output-format", "stream-json", "--verbose", "--input-format", "stream-json"].map(String::from).to_vec();
    let thinking = match (get("thinking"), get("maxThinkingTokens")) {
        (Some(t), _) => Some(t.clone()),
        (None, Some(J::Num(n))) if n.as_f64() == Some(0.0) => Some(J::Obj(vec![("type".into(), J::Str("disabled".into()))])),
        (None, Some(n)) => Some(J::Obj(vec![("type".into(), J::Str("enabled".into())), ("budgetTokens".into(), n.clone())])),
        _ => None,
    };
    if let Some(t) = &thinking {
        match t.get("type").and_then(J::as_str) {
            Some("enabled") => match opt(t, "budgetTokens") {
                None => w.push("--thinking=adaptive".into()),
                Some(b) => w.push(ke("--max-thinking-tokens", b)),
            },
            Some("disabled") => w.push("--thinking=disabled".into()),
            Some("adaptive") => w.push("--thinking=adaptive".into()),
            _ => {}
        }
        if t.get("type").and_then(J::as_str) != Some("disabled")
            && let Some(d) = opt(t, "display").filter(|d| d.truthy())
        {
            w.push(ke("--thinking-display", d));
        }
    }
    if let Some(v) = get("effort").filter(|v| v.truthy()) {
        w.push(ke("--effort", v));
    }
    if let Some(v) = get("maxTurns").filter(|v| v.truthy()) {
        w.push(ke("--max-turns", v));
    }
    if let Some(v) = get("maxBudgetUsd") {
        w.push(ke("--max-budget-usd", v));
    }
    if let Some(v) = get("taskBudget").and_then(|t| t.get("total")).filter(|_| get("taskBudget").is_some_and(J::truthy)) {
        w.push(ke("--task-budget", v));
    }
    let model = get("model").filter(|v| v.truthy());
    if let Some(v) = model {
        w.push(ke("--model", v));
    }
    if let Some(v) = get("agent").filter(|v| v.truthy()) {
        w.push(ke("--agent", v));
    }
    if let Some(b) = get("betas").and_then(J::as_arr).filter(|b| !b.is_empty()) {
        w.push(format!("--betas={}", b.iter().map(J::js_string).collect::<Vec<_>>().join(",")));
    }
    let json_schema = match get("outputFormat") {
        Some(f) if f.get("type").and_then(J::as_str) == Some("json_schema") => f.get("schema").cloned(),
        _ => None,
    };
    if let Some(s) = &json_schema {
        w.push(format!("--json-schema={}", s.to_json()));
    }
    if let Some(v) = get("debugFile").filter(|v| v.truthy()) {
        w.push(ke("--debug-file", v));
    } else if get("debug").is_some_and(J::truthy) {
        w.push("--debug".into());
    }
    let permission_prompt_name = get("permissionPromptToolName").filter(|v| v.truthy());
    if get("canUseTool").is_some_and(J::truthy) {
        if permission_prompt_name.is_some() {
            return Err("canUseTool callback cannot be used with permissionPromptToolName. Please use one or the other.".into());
        }
        w.push("--permission-prompt-tool=stdio".into());
    } else if let Some(n) = permission_prompt_name {
        w.push(ke("--permission-prompt-tool", n));
    }
    if let Some(v) = get("permissionPrompts").filter(|v| v.truthy()) {
        w.push(ke("--permission-prompts", v));
    }
    if get("continue").is_some_and(J::truthy) && get("sessionStore").is_none() {
        w.push("--continue".into());
    }
    let resume = get("resume").filter(|v| v.truthy());
    if let Some(v) = resume {
        w.push(ke("--resume", v));
    }
    if let Some(c) = get("channels").and_then(J::as_arr) {
        for ch in c {
            w.push(ke("--channels", ch));
        }
    }
    let mut allowed: Vec<String> = get("allowedTools").and_then(J::as_arr).map(|a| a.iter().map(J::js_string).collect()).unwrap_or_default();
    if let Some(sk) = get("skills") {
        let add: Vec<String> = match sk {
            J::Str(s) if s == "all" => vec!["Skill".into()],
            J::Arr(a) => a.iter().map(|n| format!("Skill({})", n.js_string())).collect(),
            _ => vec![],
        };
        for a in add {
            if !allowed.contains(&a) {
                allowed.push(a);
            }
        }
    }
    if !allowed.is_empty() {
        w.push(format!("--allowedTools={}", allowed.join(",")));
    }
    if let Some(d) = get("disallowedTools").and_then(J::as_arr).filter(|d| !d.is_empty()) {
        w.push(format!("--disallowedTools={}", d.iter().map(J::js_string).collect::<Vec<_>>().join(",")));
    }
    match get("tools") {
        Some(J::Arr(a)) => w.push(format!("--tools={}", a.iter().map(J::js_string).collect::<Vec<_>>().join(","))),
        Some(_) => w.push("--tools=default".into()),
        None => {}
    }
    let mut sdk_servers: Vec<String> = get("sdkMcpServers")
        .and_then(J::as_arr)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    if let Some(m @ J::Obj(servers)) = get("mcpServers").filter(|m| matches!(m, J::Obj(o) if !o.is_empty())) {
        // servers of type "sdk" without an instance go to the CLI config; the TS adapter lists instance ones separately
        let _ = servers;
        w.extend(cy("--mcp-config", &J::Str(J::Obj(vec![("mcpServers".into(), m.clone())]).to_json())));
    }
    sdk_servers.dedup();
    if let Some(s) = get("settingSources").and_then(J::as_arr) {
        w.push(format!("--setting-sources={}", s.iter().map(J::js_string).collect::<Vec<_>>().join(",")));
    }
    if get("strictMcpConfig").is_some_and(J::truthy) {
        w.push("--strict-mcp-config".into());
    }
    if let Some(v) = get("permissionMode").filter(|v| v.truthy()) {
        w.push(ke("--permission-mode", v));
    }
    if get("allowDangerouslySkipPermissions").is_some_and(J::truthy) {
        w.push("--allow-dangerously-skip-permissions".into());
    }
    if let Some(f) = get("fallbackModel").filter(|v| v.truthy()) {
        if model.is_some_and(|m| m == f) {
            return Err("Fallback model cannot be the same as the main model. Please specify a different model for fallbackModel option.".into());
        }
        w.push(ke("--fallback-model", f));
    }
    if get("includeHookEvents").is_some_and(J::truthy) {
        w.push("--include-hook-events".into());
    }
    if get("includePartialMessages").is_some_and(J::truthy) {
        w.push("--include-partial-messages".into());
    }
    if get("sessionMirror").is_some_and(J::truthy) {
        w.push("--session-mirror".into());
    }
    if let Some(v) = get("projectConfigRoot") {
        w.push(ke("--project-config-root", v));
    }
    if let Some(d) = get("additionalDirectories").and_then(J::as_arr) {
        for dir in d {
            w.push(ke("--add-dir", dir));
        }
    }
    if get("pluginsViaInitialize").is_some_and(J::truthy) {
        w.push("--await-initialize".into());
    } else if let Some(p) = get("plugins").and_then(J::as_arr) {
        for plugin in p {
            if plugin.get("type").and_then(J::as_str) != Some("local") {
                return Err(format!("Unsupported plugin type: {}", plugin.get("type").map(J::js_string).unwrap_or_default()));
            }
            let path = plugin.get("path").cloned().unwrap_or(J::Null);
            let flag = if plugin.get("skipMcpDiscovery").is_some_and(J::truthy) { "--plugin-dir-no-mcp" } else { "--plugin-dir" };
            w.push(ke(flag, &path));
        }
    }
    if get("forkSession").is_some_and(J::truthy) {
        w.push("--fork-session".into());
    }
    if let Some(v) = get("resumeSessionAt").filter(|v| v.truthy()) {
        w.push(ke("--resume-session-at", v));
    }
    if let Some(v) = get("resumeDropsTurn") {
        w.push(ke("--resume-drops-turn", v));
    }
    if let Some(v) = get("sessionId").filter(|v| v.truthy()) {
        w.push(ke("--session-id", v));
    }
    if get("persistSession").and_then(J::as_bool) == Some(false) {
        w.push("--no-session-persistence".into());
    }
    if let Some(m) = get("managedSettings").filter(|v| v.truthy()) {
        let text = match m {
            J::Str(s) => J::Str(s.clone()),
            other => J::Str(other.to_json()),
        };
        w.extend(cy("--managed-settings", &text));
    }
    // extraArgs (ordered pairs or an object), then `settings`, then the sandbox merge
    let mut extra: Vec<(String, J)> = match get("extraArgs") {
        Some(J::Obj(o)) => o.clone(),
        Some(J::Arr(a)) => a
            .iter()
            .filter_map(|p| match p.as_arr() {
                Some([k, v]) => Some((k.js_string(), v.clone())),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let settings = get("settings").filter(|v| v.truthy()).map(|s| match s {
        J::Str(_) => s.clone(),
        other => J::Str(other.to_json()),
    });
    if let Some(s) = &settings {
        match extra.iter_mut().find(|(k, _)| k == "settings") {
            Some(slot) => slot.1 = s.clone(),
            None => extra.push(("settings".into(), s.clone())),
        }
    }
    if let Some(sb) = get("sandbox") {
        let current = extra.iter().find(|(k, _)| k == "settings").map(|(_, v)| v.clone());
        let merged = settings_with_sandbox(current.as_ref(), sb)?;
        match extra.iter_mut().find(|(k, _)| k == "settings") {
            Some(slot) => slot.1 = J::Str(merged),
            None => extra.push(("settings".into(), J::Str(merged))),
        }
    }
    for (k, v) in &extra {
        match v {
            J::Null => w.push(format!("--{k}")),
            other => w.extend(cy(&format!("--{k}"), other)),
        }
    }

    // ---- command ----
    let executable = get("executable").and_then(J::as_str).unwrap_or("node").to_string();
    let exe_args: Vec<String> = get("executableArgs").and_then(J::as_arr).map(|a| a.iter().map(J::js_string).collect()).unwrap_or_default();
    let path = get("pathToClaudeCodeExecutable").and_then(J::as_str).ok_or("pathToClaudeCodeExecutable is required")?.to_string();
    let script = [".js", ".mjs", ".tsx", ".ts", ".jsx"].iter().any(|e| path.ends_with(e));
    let executable_path = path.clone();
    let (command, args) = if script {
        let mut a = exe_args;
        a.push(path);
        a.extend(w);
        (executable, a)
    } else {
        let mut a = exe_args;
        a.extend(w);
        (path, a)
    };

    // ---- initialize request (buildInitializeRequest) ----
    let mut init: Vec<(String, J)> = vec![("subtype".into(), J::Str("initialize".into()))];
    if let Some(h @ J::Obj(events)) = get("hooks")
        && !events.is_empty()
    {
        init.push(("hooks".into(), h.clone()));
    }
    if !sdk_servers.is_empty() {
        init.push(("sdkMcpServers".into(), J::Arr(sdk_servers.iter().cloned().map(J::Str).collect())));
    }
    for key in ["sdkMcpServerConfigs", "sdkMcpServerManifests"] {
        if let Some(v) = get(key) {
            init.push((key.into(), v.clone()));
        }
    }
    if let Some(s) = &json_schema {
        init.push(("jsonSchema".into(), s.clone()));
    }
    // systemPrompt: string -> [string], array as is, preset/custom objects as in Tv
    let (system_prompt, append, exclude_dynamic, snapshot): (Option<J>, Option<J>, Option<J>, Option<J>) = match get("systemPrompt") {
        None => (Some(J::Arr(vec![J::Str(String::new())])), None, None, None),
        Some(J::Str(s)) => (Some(J::Arr(vec![J::Str(s.clone())])), None, None, None),
        Some(a @ J::Arr(_)) => (Some(a.clone()), None, None, None),
        Some(o) if o.get("type").and_then(J::as_str) == Some("custom") => {
            (Some(J::Arr(vec![o.get("prompt").cloned().unwrap_or(J::Null)])), None, None, o.get("snapshot").cloned())
        }
        Some(o) => (None, o.get("append").cloned(), o.get("excludeDynamicSections").cloned(), o.get("snapshot").cloned()),
    };
    if let Some(v) = system_prompt {
        init.push(("systemPrompt".into(), v));
    }
    let mut push_opt = |key: &str, v: Option<&J>| {
        if let Some(v) = v.filter(|v| !matches!(v, J::Null)) {
            init.push((key.into(), v.clone()));
        }
    };
    push_opt("appendSystemPrompt", append.as_ref());
    push_opt("planModeInstructions", get("planModeInstructions"));
    push_opt("systemPromptSnapshot", snapshot.as_ref());
    for key in ["appendSubagentSystemPrompt", "toolAliases", "codeRunningMcpTools"] {
        push_opt(key, get(key));
    }
    push_opt("excludeDynamicSections", exclude_dynamic.as_ref());
    for key in ["agents", "title"] {
        push_opt(key, get(key));
    }
    if let Some(s @ J::Arr(_)) = get("skills") {
        push_opt("skills", Some(s));
    }
    for key in [
        "webSearchIsolationExemptMcpServers",
        "promptSuggestions",
        "agentProgressSummaries",
        "forwardSubagentText",
        "supportedDialogKinds",
        "perTaskStopAffordance",
        "rapidFollowupPreempt",
        "forwardNestedSubagentToolCalls",
        "workspaceTrust",
    ] {
        push_opt(key, get(key));
    }
    let _ = &empty;

    Ok(SpawnPlan {
        command,
        args,
        cwd: get("cwd").and_then(J::as_str).map(str::to_string),
        env,
        initialize: J::Obj(init).to_value(),
        sdk_mcp_servers: sdk_servers,
        executable: executable_path,
        native: !script,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(json: &str) -> SpawnPlan {
        plan(&J::parse(json).expect("json"), &[]).expect("plan")
    }

    #[test]
    fn keeps_object_order_and_cy_form() {
        let plan = p(r#"{"pathToClaudeCodeExecutable":"/bin/claude","extraArgs":{"b":"-x","a":null,"c":"1"},"env":{}}"#);
        assert_eq!(&plan.args[5..], ["--b=-x", "--a", "--c", "1"]);
    }

    #[test]
    fn sandbox_merges_into_settings_json() {
        let plan = p(r#"{"pathToClaudeCodeExecutable":"/bin/claude","env":{},"settings":{"env":{"A":"1"},"sandbox":{"filesystem":{"denyRead":["a"]}}},"sandbox":{"enabled":true,"filesystem":{"denyRead":["a","b"]}}}"#);
        let last = plan.args.last().expect("arg");
        assert_eq!(last, r#"{"env":{"A":"1"},"sandbox":{"filesystem":{"denyRead":["a","b"]},"enabled":true,"failIfUnavailable":true}}"#);
    }
}
