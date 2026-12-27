//! The current-shape event functions of the provider-aware base adapters (`encodeTeamProtocolV4BaseCurrentEvent` ...
//! `V8`): current agent keys to wire keys, the base event codec, then the marks that the frozen codec drops
//! (conversation plans, senders, ui blocks, subagents, video, memory changes, prompt multi select, browser secrets,
//! background work, context usage, usage windows, pending runtimes, queue hold, error link).
//! The decoding direction (`decodeTeamProtocolVNBaseCurrentEvent`, ends with `isAgentEvent` / `isTeamRealtimeEvent`),
//! the v1 current event functions and the WebRTC `createTeamProtocolVNEvent` / `decodeTeamProtocolVNCurrentEvent` are at
//! the end of this file.

use serde_json::{Map, Value};

use crate::conversation::{with_conversation_plans, with_conversation_senders};
use crate::error::ProtocolError;
use crate::events::https_origin;
use crate::ipc::{ident, num};
use crate::js::{stringify, utf16_len};
use crate::marks::{
    with_agent_pending_runtimes, with_conversation_memory_changes, with_conversation_prompt_multi_select, with_conversation_subagents,
    with_conversation_ui_blocks, with_conversation_video_generation, with_queue_hold, with_questions_multi_select, with_usage_groups,
    with_usage_read_failed, with_usage_tertiary,
};
use crate::v1_adapter::{downconvert_current_tags, to_wire_agent_keys, with_provider_display_names};
use crate::agent_events::{is_agent_event, is_safe_count, is_team_realtime_event};
use crate::framing::{decode_event_frame, decode_json};
use crate::v1_adapter::to_current_agent_keys;
use crate::v1_http::{events::{decode_event, encode_event, EventDecode}, Profile, V1, V4_BASE, V5_BASE, V6_BASE, V7_BASE, V8_BASE};

type Obj = Map<String, Value>;
type Res<T = Value> = Result<T, ProtocolError>;

fn err<T>(message: &str) -> Res<T> {
    Err(ProtocolError::new(message))
}

/// The protocol of the base adapter (what each one adds to the event functions).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Version {
    V4,
    V5,
    V6,
    V7,
    V8,
}

/// The options of `encodeTeamProtocolVNBaseCurrentEvent` (the ones a version has).
#[derive(Clone, Copy, Default)]
pub struct EventOptions {
    pub preserve_semantic_tags: bool,
    pub preserve_browser_secrets: bool,
    pub browser_sign_in: bool,
    pub browser_vault_skip: bool,
    pub ui_blocks: bool,
    pub subagents: bool,
    pub prompt_multi_select: bool,
    pub video_generation: bool,
    pub context_usage: bool,
    pub background_work: bool,
    pub subagent_turns: bool,
    pub usage_tertiary: bool,
    pub usage_groups: bool,
    pub usage_read_failed: bool,
    pub agent_pending_runtime: bool,
    pub memory_changes: bool,
    pub queue_hold: bool,
    pub queue_hold_sign_in: bool,
    pub error_link: bool,
}

fn rec(value: &Value) -> Option<&Obj> {
    value.as_object()
}

fn type_of(value: &Value) -> Option<&str> {
    value.get("type").and_then(Value::as_str)
}

fn conversation_key(kind: Option<&str>) -> Option<&'static str> {
    match kind {
        Some("conversation") => Some("snapshot"),
        Some("conversation-page") => Some("page"),
        _ => None,
    }
}

fn has_prompt_questions(kind: Option<&str>) -> bool {
    matches!(kind, Some("prompt" | "runtime-snapshot")) || conversation_key(kind).is_some()
}

fn with_key(projected: &Value, key: &str, value: Value) -> Value {
    let mut map = projected.as_object().cloned().unwrap_or_default();
    map.insert(key.into(), value);
    Value::Object(map)
}

// ---- helpers of the base adapter events -----------------------------------------------------------------------------

/// `withEventConversationPlans` of the base adapters: plans (and senders from v5 on) always, more per version and option.
fn with_event_conversation_plans(version: Version, options: &EventOptions, projected: &Value, wire: &Value, current: &Value) -> Res {
    let Some(projected_map) = rec(projected) else { return Ok(projected.clone()) };
    if !wire.is_object() {
        return Ok(projected.clone());
    }
    let Some(key) = conversation_key(projected_map.get("type").and_then(Value::as_str)) else { return Ok(projected.clone()) };
    let Some(conversation) = projected_map.get(key) else { return Ok(projected.clone()) };
    let source = wire.get(key).cloned().unwrap_or(Value::Null);
    let mut result = with_conversation_plans(conversation, &source)?;
    if version >= Version::V5 {
        result = with_conversation_senders(&result, &source)?;
    }
    let from_current = |flag: bool| flag.then(|| current.get(key).cloned().unwrap_or(Value::Null)).filter(|_| current.is_object());
    if version >= Version::V7 {
        if let Some(source) = from_current(options.ui_blocks) {
            result = with_conversation_ui_blocks(&result, &source)?;
        }
        if let Some(source) = from_current(options.subagents) {
            result = with_conversation_subagents(&result, &source)?;
        }
        if let Some(source) = from_current(options.video_generation) {
            result = with_conversation_video_generation(&result, &source)?;
        }
    }
    if version >= Version::V8
        && let Some(source) = from_current(options.memory_changes)
    {
        result = with_conversation_memory_changes(&result, &source)?;
    }
    Ok(with_key(projected, key, result))
}

/// `withEventPromptMultiSelect`.
fn with_event_prompt_multi_select(projected: &Value, source: &Value) -> Res {
    let (Some(projected_map), Some(_)) = (rec(projected), rec(source)) else { return Ok(projected.clone()) };
    match projected_map.get("type").and_then(Value::as_str) {
        Some("prompt") => match projected_map.get("questions") {
            Some(Value::Array(questions)) => Ok(with_key(projected, "questions", Value::Array(with_questions_multi_select(questions, source.get("questions"))?))),
            _ => Ok(projected.clone()),
        },
        Some("runtime-snapshot") => {
            let (Some(snapshot), Some(from_snapshot)) = (projected_map.get("snapshot").and_then(Value::as_object), source.get("snapshot").filter(|s| s.is_object())) else {
                return Ok(projected.clone());
            };
            let Some(Value::Array(prompts)) = snapshot.get("pendingPrompts") else { return Ok(projected.clone()) };
            let from_prompts: Vec<Value> = from_snapshot.get("pendingPrompts").and_then(Value::as_array).cloned().unwrap_or_default();
            let mut out = Vec::new();
            for (index, prompt) in prompts.iter().enumerate() {
                let from = from_prompts.get(index);
                match (prompt.as_object(), from.filter(|f| f.is_object()), prompt.get("questions")) {
                    (Some(fields), Some(from), Some(Value::Array(questions))) => {
                        let mut copy = fields.clone();
                        copy.insert("questions".into(), Value::Array(with_questions_multi_select(questions, from.get("questions"))?));
                        out.push(Value::Object(copy));
                    }
                    _ => out.push(prompt.clone()),
                }
            }
            let mut snapshot = snapshot.clone();
            snapshot.insert("pendingPrompts".into(), Value::Array(out));
            Ok(with_key(projected, "snapshot", Value::Object(snapshot)))
        }
        kind => {
            let Some(key) = conversation_key(kind) else { return Ok(projected.clone()) };
            let Some(conversation) = projected_map.get(key) else { return Ok(projected.clone()) };
            let result = with_conversation_prompt_multi_select(conversation, source.get(key).unwrap_or(&Value::Null))?;
            Ok(with_key(projected, key, result))
        }
    }
}

/// `===` of two JSON values read from objects (`undefined` is `None`).
fn same(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(Value::Number(a)), Some(Value::Number(b))) => a.as_f64() == b.as_f64(),
        (Some(Value::String(a)), Some(Value::String(b))) => a == b,
        (Some(Value::Bool(a)), Some(Value::Bool(b))) => a == b,
        (Some(Value::Null), Some(Value::Null)) => true,
        _ => false,
    }
}

/// `mapBrowserTakeoverRequests`.
fn map_browser_takeover_requests(projected: &Value, source: &Value, restore: &dyn Fn(&Value, Option<&Value>) -> Res) -> Res {
    let (Some(projected_map), Some(source_map)) = (rec(projected), rec(source)) else { return Ok(projected.clone()) };
    let kind = projected_map.get("type").and_then(Value::as_str);
    if kind == Some("browser-takeover-requested")
        && let Some(request) = projected_map.get("request")
    {
        return Ok(with_key(projected, "request", restore(request, source_map.get("request"))?));
    }
    if kind == Some("runtime-snapshot")
        && let (Some(snapshot), Some(from_snapshot)) = (projected_map.get("snapshot").and_then(Value::as_object), source_map.get("snapshot").and_then(Value::as_object))
        && let (Some(Value::Array(targets)), Some(Value::Array(originals))) = (snapshot.get("pendingBrowserTakeovers"), from_snapshot.get("pendingBrowserTakeovers"))
    {
        let mut out = Vec::new();
        for target in targets {
            if target.is_object() {
                let original = originals.iter().find(|item| item.is_object() && same(item.get("requestId"), target.get("requestId")));
                out.push(restore(target, original)?);
            } else {
                out.push(target.clone());
            }
        }
        let mut snapshot = snapshot.clone();
        snapshot.insert("pendingBrowserTakeovers".into(), Value::Array(out));
        return Ok(with_key(projected, "snapshot", Value::Object(snapshot)));
    }
    Ok(projected.clone())
}

pub(crate) fn is_browser_secret_request(value: &Value) -> bool {
    let Some(map) = rec(value) else { return false };
    if map.get("requiresReload").is_some_and(|v| v != &Value::Bool(true)) {
        return false;
    }
    if !matches!(map.get("method").and_then(Value::as_str), Some("password" | "otp" | "authenticator")) {
        return false;
    }
    let digits_ok = matches!(map.get("digits"), Some(Value::Number(n)) if n.as_f64().is_some_and(|d| d.fract() == 0.0 && (4.0..=12.0).contains(&d)));
    let origin_ok = matches!(map.get("origin"), Some(Value::String(origin)) if utf16_len(origin) <= 2048 && https_origin(origin));
    digits_ok && origin_ok
}

/// `restoreBrowserSecretMetadata`.
fn restore_browser_secret_metadata(projected: &Value, source: &Value) -> Res {
    map_browser_takeover_requests(projected, source, &|target, request| {
        let (Some(fields), Some(request)) = (rec(target), request.and_then(Value::as_object)) else { return Ok(target.clone()) };
        let Some(secret) = request.get("secret") else { return Ok(target.clone()) };
        if !is_browser_secret_request(secret) {
            return err("Invalid secure authentication metadata.");
        }
        let mut meta = Obj::new();
        for key in ["method", "origin", "digits"] {
            meta.insert(key.into(), secret[key].clone());
        }
        if secret.get("requiresReload") == Some(&Value::Bool(true)) {
            meta.insert("requiresReload".into(), Value::Bool(true));
        }
        let mut copy = fields.clone();
        copy.insert("secret".into(), Value::Object(meta));
        Ok(Value::Object(copy))
    })
}

fn restore_enum(projected: &Value, source: &Value, key: &'static str, allowed: &'static [&'static str], message: &'static str) -> Res {
    map_browser_takeover_requests(projected, source, &|target, request| {
        let (Some(fields), Some(request)) = (rec(target), request.and_then(Value::as_object)) else { return Ok(target.clone()) };
        let Some(value) = request.get(key) else { return Ok(target.clone()) };
        if !value.as_str().is_some_and(|s| allowed.contains(&s)) {
            return err(message);
        }
        let mut copy = fields.clone();
        copy.insert(key.into(), value.clone());
        Ok(Value::Object(copy))
    })
}

/// `restoreBrowserTakeoverReason`.
fn restore_browser_takeover_reason(projected: &Value, source: &Value) -> Res {
    restore_enum(projected, source, "reason", &["sign-in-blocked"], "Invalid browser takeover reason.")
}

/// `restoreBrowserVaultSkip`.
fn restore_browser_vault_skip(projected: &Value, source: &Value) -> Res {
    restore_enum(projected, source, "vaultSkip", &["agent-script", "field-kind", "login-choice", "no-secret", "vault-unreadable"], "Invalid browser vault skip reason.")
}

/// `withAgentErrorLink`.
fn with_agent_error_link(projected: &Value, source: &Value, sending: bool) -> Res {
    if type_of(projected) != Some("error") || !projected.is_object() {
        return Ok(projected.clone());
    }
    let Some(link) = rec(source).and_then(|m| m.get("link")) else { return Ok(projected.clone()) };
    let valid = matches!(link, Value::String(text) if utf16_len(text) <= 8192 && url::Url::parse(text).is_ok_and(|u| u.scheme() == "https"));
    if valid {
        return Ok(with_key(projected, "link", link.clone()));
    }
    if sending { Ok(projected.clone()) } else { err("Invalid agent error link.") }
}

fn pick_keys(value: &Obj, keys: &[&str]) -> Obj {
    let mut out = Obj::new();
    for key in keys {
        if let Some(item) = value.get(*key) {
            out.insert((*key).into(), item.clone());
        }
    }
    out
}

fn background_entries(entries: &Value, sending: bool) -> Res {
    let Value::Array(items) = entries else { return err("Invalid background work.") };
    let projected: Vec<Value> = items
        .iter()
        .map(|entry| match entry.as_object() {
            Some(map) => Value::Object(pick_keys(map, &["botId", "taskId", "since"])),
            None => entry.clone(),
        })
        .collect();
    if !sending {
        return Ok(Value::Array(projected));
    }
    let valid = |entry: &Value| {
        entry.is_object()
            && ident(entry.get("botId"))
            && (entry.get("taskId") == Some(&Value::Null) || ident(entry.get("taskId")))
            && matches!(entry.get("since"), Some(Value::Number(_)))
    };
    Ok(Value::Array(projected.into_iter().filter(valid).collect()))
}

/// `withRuntimeSnapshotBackgroundWork`. The commands themselves go along, so a joined computer can show them.
fn with_runtime_snapshot_background_work(projected: &Value, source: &Value, sending: bool) -> Res {
    if type_of(projected) != Some("runtime-snapshot") {
        return Ok(projected.clone());
    }
    let (Some(snapshot), Some(from_snapshot)) = (projected.get("snapshot").and_then(Value::as_object), source.get("snapshot").and_then(Value::as_object)) else {
        return Ok(projected.clone());
    };
    let (work, processes) = (from_snapshot.get("backgroundWork"), from_snapshot.get("backgroundProcesses"));
    if work.is_none() && processes.is_none() {
        return Ok(projected.clone());
    }
    let mut snapshot = snapshot.clone();
    if let Some(work) = work {
        snapshot.insert("backgroundWork".into(), background_entries(work, sending)?);
    }
    if let Some(processes) = processes {
        if !processes.is_array() {
            return err("Invalid background processes.");
        }
        snapshot.insert("backgroundProcesses".into(), processes.clone());
    }
    Ok(with_key(projected, "snapshot", Value::Object(snapshot)))
}

fn subagent_turn_entries(entries: &Value, sending: bool) -> Res {
    let Value::Array(items) = entries else { return err("Invalid subagent turns.") };
    let projected: Vec<Value> = items
        .iter()
        .map(|entry| match entry.as_object() {
            Some(map) => {
                let mut picked = pick_keys(map, &["botId", "turnId", "running", "since", "threads"]);
                if let Some(Value::Array(threads)) = picked.get_mut("threads") {
                    for thread in threads {
                        if let Some(map) = thread.as_object() {
                            *thread = Value::Object(pick_keys(map, &["threadId", "running"]));
                        }
                    }
                }
                Value::Object(picked)
            }
            None => entry.clone(),
        })
        .collect();
    if !sending {
        return Ok(Value::Array(projected));
    }
    let valid_threads = |threads: &Value| {
        threads.as_array().is_some_and(|threads| {
            threads.len() <= 100 && threads.iter().all(|thread| thread.is_object() && ident(thread.get("threadId")) && is_safe_count(thread.get("running")))
        })
    };
    let valid = |entry: &Value| {
        entry.is_object()
            && ident(entry.get("botId"))
            && ident(entry.get("turnId"))
            && entry.get("running").is_none_or(|running| is_safe_count(Some(running)))
            && matches!(entry.get("since"), None | Some(Value::Number(_)))
            && entry.get("threads").is_none_or(valid_threads)
    };
    Ok(Value::Array(projected.into_iter().filter(valid).collect()))
}

/// `withRuntimeSnapshotSubagentTurns`.
fn with_runtime_snapshot_subagent_turns(projected: &Value, source: &Value, sending: bool) -> Res {
    if type_of(projected) != Some("runtime-snapshot") {
        return Ok(projected.clone());
    }
    let (Some(snapshot), Some(from_snapshot)) = (projected.get("snapshot").and_then(Value::as_object), source.get("snapshot").and_then(Value::as_object)) else {
        return Ok(projected.clone());
    };
    let Some(turns) = from_snapshot.get("subagentTurns") else { return Ok(projected.clone()) };
    let mut snapshot = snapshot.clone();
    snapshot.insert("subagentTurns".into(), subagent_turn_entries(turns, sending)?);
    Ok(with_key(projected, "snapshot", Value::Object(snapshot)))
}

fn is_count(value: Option<&Value>) -> bool {
    num(value).is_some_and(|n| n.is_finite() && n >= 0.0)
}

fn is_optional_count(value: Option<&Value>) -> bool {
    value.is_none() || is_count(value)
}

const CONTEXT_CATEGORIES: &[&str] = &["systemPrompt", "memoryFiles", "tools", "skills", "toolResults", "messages", "other"];

fn context_usage(usage: &Value) -> Value {
    let Some(map) = rec(usage) else { return usage.clone() };
    let mut picked = pick_keys(map, &["usedTokens", "windowTokens", "autoCompactAt", "nativeManaged", "estimated"]);
    let Some(categories) = map.get("categories") else { return Value::Object(picked) };
    let value = match categories {
        Value::Array(rows) => Value::Array(
            rows.iter()
                .filter(|row| match row.as_object().and_then(|m| m.get("category")) {
                    Some(Value::String(name)) => CONTEXT_CATEGORIES.contains(&name.as_str()),
                    _ => true,
                })
                .map(|row| row.as_object().map_or_else(|| row.clone(), |m| Value::Object(pick_keys(m, &["category", "tokens"]))))
                .collect(),
        ),
        other => other.clone(),
    };
    picked.insert("categories".into(), value);
    Value::Object(picked)
}

fn context_compaction(compaction: &Value) -> Value {
    let Some(map) = rec(compaction) else { return compaction.clone() };
    let mut picked = pick_keys(map, &["id", "startedAt", "status", "beforeTokens", "afterTokens", "expectedMs", "reason"]);
    if picked.get("reason").is_some_and(|r| r.as_str() != Some("cacheExpiry")) {
        picked.shift_remove("reason");
    }
    Value::Object(picked)
}

fn is_context_state(state: &Value) -> bool {
    let Some(map) = rec(state) else { return false };
    if !ident(map.get("botId")) || !ident(map.get("threadId")) {
        return false;
    }
    let valid_usage = match map.get("usage") {
        Some(Value::Null) => true,
        Some(Value::Object(usage)) => {
            let categories_ok = match usage.get("categories") {
                None => true,
                Some(Value::Array(rows)) => {
                    let null = Value::Null;
                    let mut seen: Vec<Option<&Value>> = Vec::new();
                    for row in rows {
                        let key = if row.is_object() { row.get("category") } else { Some(&null) };
                        if !seen.contains(&key) {
                            seen.push(key);
                        }
                    }
                    seen.len() == rows.len() && rows.iter().all(|row| row.is_object() && is_count(row.get("tokens")))
                }
                Some(_) => false,
            };
            is_count(usage.get("usedTokens"))
                && is_count(usage.get("windowTokens"))
                && num(usage.get("windowTokens")).is_some_and(|n| n > 0.0)
                && matches!(usage.get("nativeManaged"), Some(Value::Bool(_)))
                && matches!(usage.get("estimated"), None | Some(Value::Bool(_)))
                && (usage.get("autoCompactAt") == Some(&Value::Null) || (is_count(usage.get("autoCompactAt")) && num(usage.get("autoCompactAt")).is_some_and(|n| n <= 1.0)))
                && categories_ok
        }
        _ => false,
    };
    let valid_compaction = match map.get("compaction") {
        Some(Value::Null) => true,
        Some(Value::Object(compaction)) => {
            ident(compaction.get("id"))
                && is_count(compaction.get("startedAt"))
                && matches!(compaction.get("status").and_then(Value::as_str), Some("running" | "completed" | "failed"))
                && is_optional_count(compaction.get("beforeTokens"))
                && is_optional_count(compaction.get("afterTokens"))
                && is_optional_count(compaction.get("expectedMs"))
        }
        _ => false,
    };
    valid_usage && valid_compaction
}

fn context_states(states: &Value, sending: bool) -> Res {
    let Value::Array(items) = states else { return err("Invalid context states.") };
    let projected: Vec<Value> = items
        .iter()
        .map(|state| {
            let Some(map) = rec(state) else { return state.clone() };
            let mut picked = pick_keys(map, &["botId", "threadId", "usage", "compaction"]);
            if let Some(usage) = map.get("usage") {
                picked.insert("usage".into(), context_usage(usage));
            }
            if let Some(compaction) = map.get("compaction") {
                picked.insert("compaction".into(), context_compaction(compaction));
            }
            Value::Object(picked)
        })
        .collect();
    Ok(Value::Array(if sending { projected.into_iter().filter(is_context_state).collect() } else { projected }))
}

/// `withRuntimeSnapshotContextUsage`.
fn with_runtime_snapshot_context_usage(projected: &Value, source: &Value, sending: bool) -> Res {
    if type_of(projected) != Some("runtime-snapshot") {
        return Ok(projected.clone());
    }
    let (Some(snapshot), Some(from_snapshot)) = (projected.get("snapshot").and_then(Value::as_object), source.get("snapshot").and_then(Value::as_object)) else {
        return Ok(projected.clone());
    };
    let mut result = snapshot.clone();
    for key in ["contextStates", "threadContextStates"] {
        if let Some(states) = from_snapshot.get(key) {
            result.insert(key.into(), context_states(states, sending)?);
        }
    }
    Ok(with_key(projected, "snapshot", Value::Object(result)))
}

fn with_usage_event(projected: &Value, source: &Value, sending: bool, apply: fn(&Value, &Value, bool) -> Res) -> Res {
    if type_of(projected) != Some("usage-changed") || !source.is_object() {
        return Ok(projected.clone());
    }
    let Some(usage) = projected.get("usage") else { return Ok(projected.clone()) };
    Ok(with_key(projected, "usage", apply(usage, source.get("usage").unwrap_or(&Value::Null), sending)?))
}

/// `withEventAgentPendingRuntimes`.
fn with_event_agent_pending_runtimes(projected: &Value, source: &Value, sending: bool) -> Res {
    if !projected.is_object() || !source.is_object() {
        return Ok(projected.clone());
    }
    let key = match type_of(projected) {
        Some("bots-changed") => "bots",
        Some("agents-changed") => "agents",
        _ => return Ok(projected.clone()),
    };
    let Some(list) = projected.get(key) else { return Ok(projected.clone()) };
    let from = source.get("bots").filter(|v| !v.is_null()).or_else(|| source.get("agents")).cloned().unwrap_or(Value::Null);
    Ok(with_key(projected, key, with_agent_pending_runtimes(list, &from, sending)?))
}

/// `withQueueEventHold`.
fn with_queue_event_hold(projected: &Value, source: &Value, sending: bool, sign_in: bool) -> Res {
    if type_of(projected) != Some("queue-changed") || !source.is_object() {
        return Ok(projected.clone());
    }
    let Some(snapshot) = projected.get("snapshot") else { return Ok(projected.clone()) };
    Ok(with_key(projected, "snapshot", with_queue_hold(snapshot, source.get("snapshot").unwrap_or(&Value::Null), sending, sign_in)?))
}

// ---- the event functions ----------------------------------------------------------------------------------------------

pub fn is_current_event_type(kind: &str) -> bool {
    match kind {
        "turn-progress" => true,
        "agents-changed" => crate::v1_http::events::is_event_type("bots-changed"),
        _ => crate::v1_http::events::is_event_type(kind),
    }
}

/// `encodeTeamProtocolVNBaseCurrentEvent`: the JSON text, `None` when the event is not known.
pub fn encode_current_event(version: Version, profile: &Profile, event: &Value, options: &EventOptions) -> Res<Option<String>> {
    let kind = type_of(event);
    if kind == Some("turn-progress") {
        return Ok(Some(stringify(&to_wire_agent_keys(event))));
    }
    let mut current = event.clone();
    if version == Version::V8 && kind == Some("status") && current.get("status").is_some() {
        let named = with_provider_display_names(&current["status"]);
        current = with_key(&current, "status", named);
    }
    let wire = to_wire_agent_keys(&current);
    let down = if options.preserve_semantic_tags { wire.clone() } else { downconvert_current_tags(&wire, "") };
    let Some(text) = encode_event(profile, &down)? else { return Ok(None) };
    let sending = true;
    let on = |flag: bool, expected: &str| flag && kind == Some(expected);
    let prompt_multi_select = version >= Version::V7 && options.prompt_multi_select && has_prompt_questions(kind);
    let context_usage = version >= Version::V8 && on(options.context_usage, "runtime-snapshot");
    let background_work = version >= Version::V8 && on(options.background_work, "runtime-snapshot");
    let subagent_turns = version >= Version::V8 && on(options.subagent_turns, "runtime-snapshot");
    let usage_tertiary = version >= Version::V8 && on(options.usage_tertiary, "usage-changed");
    let usage_groups = version >= Version::V8 && on(options.usage_groups, "usage-changed");
    let usage_read_failed = version >= Version::V8 && on(options.usage_read_failed, "usage-changed");
    let pending_runtime = version >= Version::V8 && on(options.agent_pending_runtime, "agents-changed");
    let queue_hold = version >= Version::V8 && on(options.queue_hold, "queue-changed");
    let error_link = version >= Version::V8 && on(options.error_link, "error");
    let browser_sign_in = version >= Version::V8 && options.browser_sign_in;
    let browser_vault_skip = version >= Version::V8 && options.browser_vault_skip;
    let nothing_more = !options.preserve_browser_secrets
        && !browser_sign_in
        && !browser_vault_skip
        && conversation_key(kind).is_none()
        && !prompt_multi_select
        && !context_usage
        && !background_work
        && !subagent_turns
        && !usage_tertiary
        && !usage_groups
        && !usage_read_failed
        && !pending_runtime
        && !queue_hold
        && !error_link;
    if nothing_more {
        return Ok(Some(text));
    }
    let parsed: Value = serde_json::from_str(&text).map_err(|e| ProtocolError::new(e.to_string()))?;
    let mut output = with_event_conversation_plans(version, options, &parsed, &wire, &current)?;
    if prompt_multi_select {
        output = with_event_prompt_multi_select(&output, &current)?;
    }
    if context_usage {
        output = with_runtime_snapshot_context_usage(&output, &wire, sending)?;
    }
    if background_work {
        output = with_runtime_snapshot_background_work(&output, &wire, sending)?;
    }
    if subagent_turns {
        output = with_runtime_snapshot_subagent_turns(&output, &wire, sending)?;
    }
    if usage_tertiary {
        output = with_usage_event(&output, &wire, sending, with_usage_tertiary)?;
    }
    if usage_groups {
        output = with_usage_event(&output, &wire, sending, with_usage_groups)?;
    }
    if usage_read_failed {
        output = with_usage_event(&output, &wire, sending, with_usage_read_failed)?;
    }
    if pending_runtime {
        output = with_event_agent_pending_runtimes(&output, &wire, sending)?;
    }
    if queue_hold {
        output = with_queue_event_hold(&output, &wire, sending, options.queue_hold_sign_in)?;
    }
    if options.preserve_browser_secrets {
        output = restore_browser_secret_metadata(&output, &wire)?;
    }
    if browser_sign_in {
        output = restore_browser_takeover_reason(&output, &wire)?;
    }
    if browser_vault_skip {
        output = restore_browser_vault_skip(&output, &wire)?;
    }
    if error_link {
        output = with_agent_error_link(&output, &current, true)?;
    }
    Ok(Some(stringify(&output)))
}

// ---- the decoding direction and the WebRTC event functions -------------------------------------------------------------

impl Version {
    /// The provider-aware profile of the base adapter.
    pub fn profile(self) -> &'static Profile {
        match self {
            Version::V4 => &V4_BASE,
            Version::V5 => &V5_BASE,
            Version::V6 => &V6_BASE,
            Version::V7 => &V7_BASE,
            Version::V8 => &V8_BASE,
        }
    }
}

/// The marks that a version puts back when it decodes (`withEventConversationPlans(..., value, value, ...)`).
const DECODE_OPTIONS: EventOptions = EventOptions {
    preserve_semantic_tags: false,
    preserve_browser_secrets: false,
    browser_sign_in: false,
    browser_vault_skip: false,
    ui_blocks: true,
    subagents: true,
    prompt_multi_select: false,
    video_generation: true,
    context_usage: false,
    background_work: false,
    subagent_turns: false,
    usage_tertiary: false,
    usage_groups: false,
    usage_read_failed: false,
    agent_pending_runtime: false,
    memory_changes: true,
    queue_hold: false,
    queue_hold_sign_in: false,
    error_link: false,
};

/// The helper chain of `decodeTeamProtocolVNBaseCurrentEvent` after the base decoder accepted the event.
fn decode_chain(version: Version, decoded: &Value, wire: &Value) -> Res {
    let mut current = decoded.clone();
    if version >= Version::V8 {
        current = with_agent_error_link(&current, wire, false)?;
        current = with_runtime_snapshot_context_usage(&current, wire, false)?;
        current = with_runtime_snapshot_background_work(&current, wire, false)?;
        current = with_runtime_snapshot_subagent_turns(&current, wire, false)?;
        current = with_usage_event(&current, wire, false, with_usage_tertiary)?;
        current = with_usage_event(&current, wire, false, with_usage_groups)?;
        current = with_usage_event(&current, wire, false, with_usage_read_failed)?;
        current = with_event_agent_pending_runtimes(&current, wire, false)?;
        current = with_queue_event_hold(&current, wire, false, true)?;
    }
    current = to_current_agent_keys(&current);
    current = restore_browser_secret_metadata(&current, wire)?;
    if version >= Version::V8 {
        current = restore_browser_takeover_reason(&current, wire)?;
        current = restore_browser_vault_skip(&current, wire)?;
    }
    current = with_event_conversation_plans(version, &DECODE_OPTIONS, &current, wire, wire)?;
    if version >= Version::V7 {
        current = with_event_prompt_multi_select(&current, wire)?;
    }
    Ok(current)
}

/// `decodeTeamProtocolV4BaseCurrentEvent` ... `V8`.
pub fn decode_current_event(version: Version, value: &Value) -> Res<EventDecode> {
    if value.is_object() && type_of(value) == Some("turn-progress") {
        let current = to_current_agent_keys(value);
        return Ok(if is_agent_event(&current) { EventDecode::Known(current) } else { EventDecode::Invalid(Some("turn-progress".into())) });
    }
    let EventDecode::Known(decoded) = decode_event(version.profile(), value)? else { return decode_event(version.profile(), value) };
    let kind = type_of(&decoded).map(str::to_string);
    Ok(match decode_chain(version, &decoded, value) {
        Ok(current) if is_agent_event(&current) || is_team_realtime_event(&current) => EventDecode::Known(current),
        _ => EventDecode::Invalid(kind),
    })
}

/// `JSON.stringify` of a `decodeTeamProtocolVNBaseCurrentEvent` / `decodeTeamProtocolV1CurrentEvent` result.
pub fn decode_result_text(result: &EventDecode) -> String {
    let mut out = Obj::new();
    match result {
        EventDecode::Known(event) => {
            out.insert("kind".into(), "known".into());
            out.insert("event".into(), event.clone());
        }
        EventDecode::Unknown(kind) => {
            out.insert("kind".into(), "unknown".into());
            out.insert("type".into(), kind.clone().into());
        }
        EventDecode::Invalid(kind) => {
            out.insert("kind".into(), "invalid".into());
            out.insert("type".into(), kind.clone().map_or(Value::Null, Value::from));
        }
    }
    stringify(&Value::Object(out))
}

/// `decodeTeamProtocolV1CurrentEvent`.
pub fn decode_v1_current_event(value: &Value) -> Res<EventDecode> {
    if value.is_object() && type_of(value) == Some("turn-progress") {
        let current = to_current_agent_keys(value);
        return Ok(if is_agent_event(&current) { EventDecode::Known(current) } else { EventDecode::Invalid(Some("turn-progress".into())) });
    }
    Ok(match decode_event(&V1, value)? {
        EventDecode::Known(event) => EventDecode::Known(to_current_agent_keys(&event)),
        other => other,
    })
}

/// `encodeTeamProtocolV1CurrentEvent`: the JSON text, `None` when the event is not known.
pub fn encode_v1_current_event(event: &Value, preserve_semantic_tags: bool) -> Res<Option<String>> {
    if type_of(event) == Some("turn-progress") {
        return Ok(Some(stringify(&to_wire_agent_keys(event))));
    }
    let wire = to_wire_agent_keys(event);
    let down = if preserve_semantic_tags { wire } else { downconvert_current_tags(&wire, "") };
    encode_event(&V1, &down)
}

fn event_frame(sequence: &Value, payload: Value) -> Value {
    let mut frame = Obj::new();
    frame.insert("version".into(), Value::from(2));
    frame.insert("type".into(), "event".into());
    frame.insert("sequence".into(), sequence.clone());
    frame.insert("payload".into(), payload);
    Value::Object(frame)
}

fn parse_text(text: &str) -> Res {
    serde_json::from_str(text).map_err(|e| ProtocolError::new(e.to_string()))
}

/// `createTeamProtocolV2Event` (also used for v3).
pub fn create_v2_event(sequence: &Value, value: &Value, preserve_semantic_tags: bool) -> Res {
    let unsupported = || ProtocolError::new("The event is not supported by Team protocol v2.");
    let EventDecode::Known(current) = decode_v1_current_event(value)? else { return Err(unsupported()) };
    let Some(encoded) = encode_v1_current_event(&current, preserve_semantic_tags)? else { return Err(unsupported()) };
    let payload = decode_json(&parse_text(&encoded)?).map_err(|e| ProtocolError::new(e.0))?;
    let frame = decode_event_frame(&event_frame(sequence, payload)).map_err(|e| ProtocolError::new(e.0))?;
    Ok(frame.to_value())
}

/// `createTeamProtocolV4Event` ... `V8`.
pub fn create_event(version: Version, sequence: &Value, value: &Value, options: &EventOptions) -> Res {
    let number = match version {
        Version::V4 => 4,
        Version::V5 => 5,
        Version::V6 => 6,
        Version::V7 => 7,
        Version::V8 => 8,
    };
    let invalid = || ProtocolError::new(format!("Invalid Team protocol v{number} event."));
    let EventDecode::Known(current) = decode_current_event(version, value)? else { return Err(invalid()) };
    let Some(encoded) = encode_current_event(version, version.profile(), &current, options)? else { return Err(invalid()) };
    let payload = decode_json(&parse_text(&encoded)?).map_err(|e| ProtocolError::new(e.0))?;
    Ok(event_frame(sequence, payload))
}

/// `{ status }` of `decodeTeamProtocolVNCurrentEvent`: `status` is `known` (with `event`), `unknown` or `invalid`.
fn frame_status(result: &EventDecode, payload: Option<&Value>) -> Value {
    let mut out = Obj::new();
    match result {
        EventDecode::Known(event) => {
            out.insert("status".into(), "known".into());
            out.insert("event".into(), event.clone());
        }
        EventDecode::Invalid(_) if !payload.and_then(Value::as_object).is_some_and(|m| m.get("type").is_some_and(Value::is_string)) => {
            out.insert("status".into(), "unknown".into());
        }
        EventDecode::Invalid(_) => {
            out.insert("status".into(), "invalid".into());
        }
        EventDecode::Unknown(_) => {
            out.insert("status".into(), "unknown".into());
        }
    }
    Value::Object(out)
}

/// `decodeTeamProtocolV4CurrentEvent` ... `V8` (the frame is read as it is, without the frame decoder).
pub fn decode_current_event_frame(version: Version, frame: &Value) -> Res {
    if frame.get("type").and_then(Value::as_str) != Some("event") {
        let mut out = Obj::new();
        out.insert("status".into(), "invalid".into());
        return Ok(Value::Object(out));
    }
    let payload = frame.get("payload");
    let result = decode_current_event(version, payload.unwrap_or(&Value::Null))?;
    Ok(frame_status(&result, payload))
}

/// `decodeTeamProtocolV2CurrentEvent` (also used for v3): the frame is decoded first.
pub fn decode_v2_current_event_frame(frame: &Value) -> Res {
    let decoded = decode_event_frame(frame).map_err(|e| ProtocolError::new(e.0))?.to_value();
    if decoded.get("type").and_then(Value::as_str) != Some("event") {
        let mut out = Obj::new();
        out.insert("status".into(), "invalid".into());
        return Ok(Value::Object(out));
    }
    let payload = decoded.get("payload");
    let result = decode_v1_current_event(payload.unwrap_or(&Value::Null))?;
    Ok(frame_status(&result, payload))
}
