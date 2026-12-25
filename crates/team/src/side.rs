//! Port of `side-routes.ts` with `channels-v1.ts`, `mcp-v1.ts`, `storage-v1.ts`, `attachment-preview-v1.ts`,
//! `channel-*-v1.ts`, `history-extent-v1.ts` (channel part), `storage-workflow-files-v1.ts`, `mcp-many-servers-v1.ts`,
//! `provider-many-accounts-v1.ts`, `routine-results-whatsapp-v1.ts` and `agent-task-ui-blocks-v1.ts` (HTTP part).

use std::collections::HashSet;

use regex::Regex;
use serde_json::{json, Value};

use crate::audit::{decode_audit_request, decode_audit_response};
use crate::framing::decode_json;
use crate::ipc::*;
use crate::js::{is_safe_integer, utf16_len};
use crate::marks::{with_conversation_ui_blocks};
use crate::routes::SERVER_AUDIT_READ;
use crate::v1_http::{self, pathname};
use crate::wire::{self, route_codec, route_codec_from_json, RouteCodec};

// ---- the small decoder kit of the three hand written files -------------------------------------------------------------

/// The failure texts of one file (`Invalid channel text.` ...).
struct Msgs {
    text: &'static str,
    ident: &'static str,
    num: &'static str,
    flag: &'static str,
    one_of: &'static str,
    list: &'static str,
    rec: &'static str,
}

const CH: Msgs = Msgs {
    text: "Invalid channel text.",
    ident: "Invalid channel identifier.",
    num: "Invalid channel sequence.",
    flag: "Invalid channel flag.",
    one_of: "Invalid channel state.",
    list: "Invalid channel list.",
    rec: "Invalid channel record.",
};
const MCP: Msgs = Msgs {
    text: "Invalid MCP text.",
    ident: "Invalid MCP identifier.",
    num: "Invalid MCP tool count.",
    flag: "Invalid MCP flag.",
    one_of: "Invalid MCP state.",
    list: "Invalid MCP list.",
    rec: "Invalid MCP record.",
};
const ST: Msgs = Msgs {
    text: "Invalid storage text.",
    ident: "Invalid storage identifier.",
    num: "Invalid storage size.",
    flag: "Invalid storage flag.",
    one_of: "Invalid storage value.",
    list: "Invalid storage list.",
    rec: "Invalid storage record.",
};

enum D {
    Str(usize),
    Ident,
    /// An identifier that may be empty (`draftIdentifier` of mcp-v1).
    IdentOrEmpty,
    /// A safe integer from 0 up to the limit.
    Num(Option<f64>),
    Bool,
    OneOf(&'static [&'static str]),
    Null(Box<D>),
    List(Box<D>, usize),
    Rec(Vec<(&'static str, D)>),
    Fun(fn(Option<&Value>) -> Res),
}

impl D {
    fn dec(&self, m: &Msgs, value: Option<&Value>) -> Res {
        match self {
            D::Str(max) => match value {
                Some(Value::String(s)) if utf16_len(s) <= *max => Ok(value.cloned().unwrap_or_default()),
                _ => err(m.text),
            },
            D::Ident => match value {
                Some(Value::String(s)) if !s.is_empty() && utf16_len(s) <= 128 => Ok(value.cloned().unwrap_or_default()),
                _ => err(m.ident),
            },
            D::IdentOrEmpty => match value {
                Some(Value::String(s)) if utf16_len(s) <= 128 => Ok(value.cloned().unwrap_or_default()),
                _ => err(m.ident),
            },
            D::Num(max) => match num(value) {
                Some(n) if is_safe_integer(n) && n >= 0.0 && max.is_none_or(|limit| n <= limit) => Ok(value.cloned().unwrap_or_default()),
                _ => err(m.num),
            },
            D::Bool => match value {
                Some(Value::Bool(_)) => Ok(value.cloned().unwrap_or_default()),
                _ => err(m.flag),
            },
            D::OneOf(choices) => match value {
                Some(Value::String(s)) if choices.contains(&s.as_str()) => Ok(value.cloned().unwrap_or_default()),
                _ => err(m.one_of),
            },
            D::Null(inner) => match value {
                Some(Value::Null) => Ok(Value::Null),
                other => inner.dec(m, other),
            },
            D::List(inner, max) => match value {
                Some(Value::Array(items)) if items.len() <= *max => items.iter().map(|item| inner.dec(m, Some(item))).collect::<Res<Vec<_>>>().map(Value::Array),
                _ => err(m.list),
            },
            D::Rec(fields) => {
                let Some(map) = rec(value) else { return err(m.rec) };
                let mut out = Obj::new();
                for (key, decoder) in fields {
                    out.insert((*key).to_string(), decoder.dec(m, map.get(*key))?);
                }
                Ok(Value::Object(out))
            }
            D::Fun(run) => run(value),
        }
    }
}

fn spread(parts: &[&Value]) -> Value {
    let mut out = Obj::new();
    for part in parts {
        if let Some(map) = part.as_object() {
            for (key, value) in map.iter() {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(out)
}

fn object(entries: Vec<(&str, Value)>) -> Value {
    Value::Object(entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn null() -> Value {
    Value::Null
}

// ---- channels-v1.ts ----------------------------------------------------------------------------------------------------

pub const CHANNEL_LIST: &str = "/v1/channels";
pub const CHANNEL_READ: &str = "/v1/channels/read";
pub const CHANNEL_COMMAND: &str = "/v1/channels/commands";
const CHANNEL_DELETE: &str = "/v1/channels/delete";
const CHANNEL_MEMORIES: &str = "/v1/channels/memories";
const CHANNEL_MEMORY_CREATE: &str = "/v1/channels/memories/create";
const CHANNEL_MEMORY_UPDATE: &str = "/v1/channels/memories/update";
const CHANNEL_MEMORY_DELETE: &str = "/v1/channels/memories/delete";
const CHANNEL_MEMORY_CLEAR: &str = "/v1/channels/memories/clear";
const CHANNEL_ROUTINES: &str = "/v1/channels/routines";
const CHANNEL_ROUTINE_CREATE: &str = "/v1/channels/routines/create";
const CHANNEL_ROUTINE_UPDATE: &str = "/v1/channels/routines/update";
const CHANNEL_ROUTINE_DELETE: &str = "/v1/channels/routines/delete";
const CHANNEL_ROUTINE_TEST: &str = "/v1/channels/routines/test";
const CHANNEL_ROUTINE_RUNS: &str = "/v1/channels/routines/runs";
const CHANNEL_PATHS: &[&str] = &[
    CHANNEL_LIST,
    CHANNEL_READ,
    CHANNEL_COMMAND,
    CHANNEL_DELETE,
    CHANNEL_MEMORIES,
    CHANNEL_MEMORY_CREATE,
    CHANNEL_MEMORY_UPDATE,
    CHANNEL_MEMORY_DELETE,
    CHANNEL_MEMORY_CLEAR,
    CHANNEL_ROUTINES,
    CHANNEL_ROUTINE_CREATE,
    CHANNEL_ROUTINE_UPDATE,
    CHANNEL_ROUTINE_DELETE,
    CHANNEL_ROUTINE_TEST,
    CHANNEL_ROUTINE_RUNS,
];

pub fn is_channel_route(path: &str) -> bool {
    CHANNEL_PATHS.contains(&pathname(path).as_str())
}

fn is_channel_settings_route(name: &str) -> bool {
    CHANNEL_PATHS.contains(&name) && ![CHANNEL_LIST, CHANNEL_READ, CHANNEL_COMMAND].contains(&name)
}

fn ch(decoder: &D, value: Option<&Value>) -> Res {
    decoder.dec(&CH, value)
}

fn identifiers(value: Option<&Value>) -> Res {
    let result = ch(&D::List(Box::new(D::Ident), 100), value)?;
    let items = result.as_array().cloned().unwrap_or_default();
    let unique: HashSet<&str> = items.iter().filter_map(Value::as_str).collect();
    if unique.len() != items.len() {
        return err("Duplicate channel identifier.");
    }
    Ok(result)
}

fn draft_fields() -> Vec<(&'static str, D)> {
    vec![
        ("name", D::Str(80)),
        ("title", D::Str(120)),
        ("instructions", D::Str(2000)),
        ("members", D::List(Box::new(D::Rec(vec![("agentId", D::Ident)])), 100)),
        ("leadAgentId", D::Null(Box::new(D::Ident))),
    ]
}

fn channel_draft(value: Option<&Value>) -> Res {
    let source: Option<Value> = match value {
        Some(Value::Object(map)) if map.contains_key("purpose") => {
            let mut out = Obj::new();
            out.insert("title".into(), Value::String(String::new()));
            let purpose = map.get("purpose").and_then(Value::as_str).unwrap_or_default();
            out.insert("instructions".into(), Value::String(purpose.to_string()));
            for (key, item) in map {
                out.insert(key.clone(), item.clone());
            }
            Some(Value::Object(out))
        }
        other => other.cloned(),
    };
    let result = ch(&D::Rec(draft_fields()), source.as_ref())?;
    let name_ok = result.get("name").and_then(Value::as_str).is_some_and(has_text);
    let Some(members) = result.get("members").and_then(Value::as_array).filter(|_| name_ok) else { return err("Invalid channel draft.") };
    let ids: Vec<&Value> = members.iter().map(|item| item.get("agentId").unwrap_or(&Value::Null)).collect();
    let unique: HashSet<String> = ids.iter().map(|v| v.to_string()).collect();
    let lead = result.get("leadAgentId").unwrap_or(&Value::Null);
    if unique.len() != ids.len() || (!lead.is_null() && !ids.contains(&lead)) {
        return err("Invalid channel membership.");
    }
    Ok(result)
}

fn channel_fun(value: Option<&Value>) -> Res {
    let drafted = channel_draft(value)?;
    let first = ch(&D::Rec(draft_fields()), Some(&drafted))?;
    let second = ch(
        &D::Rec(vec![("id", D::Ident), ("archived", D::Bool), ("revision", D::Num(None)), ("createdAt", D::Str(80))]),
        value,
    )?;
    Ok(spread(&[&first, &second]))
}

fn id_list() -> D {
    D::Fun(identifiers)
}

fn task_decoder() -> D {
    let ident_or_null = || D::Null(Box::new(D::Ident));
    D::Rec(vec![
        ("id", D::Ident),
        ("channelId", D::Ident),
        ("parentTaskId", ident_or_null()),
        ("rootTaskId", D::Ident),
        ("ownerAgentId", ident_or_null()),
        ("requestMessageId", D::Ident),
        ("instruction", D::Str(100_000)),
        ("attachmentDraftIds", id_list()),
        ("expectedResult", D::Str(100_000)),
        ("sourceMessageIds", id_list()),
        ("dependencies", id_list()),
        ("resources", D::List(Box::new(D::Str(4096)), 64)),
        ("state", D::OneOf(&["queued", "running", "waiting", "paused", "completed", "failed", "cancelled"])),
        ("revision", D::Num(None)),
        ("assignmentCount", D::Num(None)),
        ("error", D::Null(Box::new(D::Str(100_000)))),
    ])
}

fn conversation_message(value: Option<&Value>) -> Res {
    let Some(map) = rec(value) else { return err("Invalid channel message.") };
    const FIELDS: [&str; 12] = ["id", "turnId", "author", "text", "createdAt", "status", "itemType", "source", "replyToMessageId", "attachments", "imageGeneration", "questionPrompt"];
    let mut projected = Obj::new();
    for key in FIELDS {
        if let Some(item) = map.get(key) {
            projected.insert(key.to_string(), item.clone());
        }
    }
    let snapshot = v1_http::decode_response(
        "GET",
        "/v1/agents/channel/conversation-page",
        200,
        &json!({
            "botId": "channel",
            "threadId": null,
            "activeTurnId": null,
            "revision": 0,
            "messages": [Value::Object(projected)],
            "references": {},
            "pageInfo": { "hasOlder": false, "olderCursor": null },
        }),
    )?;
    match snapshot.get("messages").and_then(Value::as_array).and_then(|m| m.first()) {
        Some(first) if snapshot.is_object() => decode_json(first),
        _ => err("Invalid channel message."),
    }
}

fn author_decoder() -> D {
    D::Rec(vec![("kind", D::OneOf(&["member", "agent", "coordinator"])), ("id", D::Ident), ("name", D::Str(120))])
}

fn message_decoder() -> D {
    D::Rec(vec![
        ("id", D::Ident),
        ("channelId", D::Ident),
        ("sequence", D::Num(None)),
        ("author", author_decoder()),
        ("taskId", D::Null(Box::new(D::Ident))),
        ("superseded", D::Bool),
        ("message", D::Fun(conversation_message)),
    ])
}

fn memory_decoder() -> D {
    D::Rec(vec![
        ("id", D::Ident),
        ("channelId", D::Ident),
        ("text", D::Str(500)),
        ("origin", D::OneOf(&["automatic", "manual"])),
        ("sourceTurnId", D::Null(Box::new(D::Ident))),
        ("createdAt", D::Str(80)),
        ("updatedAt", D::Str(80)),
    ])
}

fn schedule(value: Option<&Value>) -> Res {
    let projected = v1_http::decode_request(
        "POST",
        "/v1/agents/channel/routines",
        &json!({
            "botId": "channel",
            "name": "routine",
            "instruction": "routine",
            "active": true,
            "timezone": "UTC",
            "schedule": value.cloned(),
        }),
    )?;
    decode_json(projected.get("schedule").unwrap_or(&Value::Null))
}

fn trigger_decoder() -> D {
    D::Rec(vec![
        ("id", D::Ident),
        ("routineId", D::Ident),
        ("schedule", D::Fun(schedule)),
        ("nextRunAt", D::Str(80)),
        ("createdAt", D::Str(80)),
        ("updatedAt", D::Str(80)),
    ])
}

fn routine_decoder() -> D {
    D::Rec(vec![
        ("id", D::Ident),
        ("channelId", D::Ident),
        ("name", D::Str(80)),
        ("instruction", D::Str(100_000)),
        ("active", D::Bool),
        ("timezone", D::Str(128)),
        ("trigger", trigger_decoder()),
        ("createdAt", D::Str(80)),
        ("updatedAt", D::Str(80)),
    ])
}

fn routine_run_decoder() -> D {
    D::Rec(vec![
        ("id", D::Ident),
        ("channelId", D::Ident),
        ("routineId", D::Ident),
        ("triggerId", D::Null(Box::new(D::Ident))),
        ("kind", D::OneOf(&["scheduled", "manual"])),
        ("scheduledFor", D::Str(80)),
        ("routineName", D::Str(80)),
        ("instruction", D::Str(100_000)),
        ("requestMessageId", D::Null(Box::new(D::Ident))),
        ("status", D::OneOf(&["queued", "running", "needs-attention", "succeeded", "failed", "cancelled"])),
        ("error", D::Null(Box::new(D::Str(100_000)))),
        ("createdAt", D::Str(80)),
        ("updatedAt", D::Str(80)),
    ])
}

fn owner(value: Option<&Value>) -> Res {
    ch(&D::Rec(vec![("channelId", D::Ident)]), value)
}

fn named(value: Option<&Value>) -> Res {
    ch(&D::Rec(vec![("channelId", D::Ident), ("routineId", D::Ident)]), value)
}

fn channel_settings_request(name: &str, value: Option<&Value>) -> Res {
    match name {
        CHANNEL_MEMORIES | CHANNEL_MEMORY_CLEAR | CHANNEL_ROUTINES => owner(value),
        CHANNEL_MEMORY_CREATE => ch(&D::Rec(vec![("channelId", D::Ident), ("text", D::Str(500))]), value),
        CHANNEL_MEMORY_UPDATE => ch(&D::Rec(vec![("channelId", D::Ident), ("memoryId", D::Ident), ("text", D::Str(500))]), value),
        CHANNEL_MEMORY_DELETE => ch(&D::Rec(vec![("channelId", D::Ident), ("memoryId", D::Ident)]), value),
        CHANNEL_ROUTINE_CREATE => ch(
            &D::Rec(vec![
                ("channelId", D::Ident),
                ("name", D::Str(80)),
                ("instruction", D::Str(100_000)),
                ("active", D::Bool),
                ("timezone", D::Str(128)),
                ("schedule", D::Fun(schedule)),
            ]),
            value,
        ),
        CHANNEL_ROUTINE_UPDATE => {
            let Some(map) = rec(value) else { return err("Invalid channel routine update.") };
            let mut optional = Obj::new();
            if let Some(item) = map.get("name") {
                optional.insert("name".into(), ch(&D::Str(80), Some(item))?);
            }
            if let Some(item) = map.get("instruction") {
                optional.insert("instruction".into(), ch(&D::Str(100_000), Some(item))?);
            }
            if let Some(item) = map.get("active") {
                optional.insert("active".into(), ch(&D::Bool, Some(item))?);
            }
            if let Some(item) = map.get("schedule") {
                optional.insert("schedule".into(), schedule(Some(item))?);
            }
            if optional.is_empty() {
                return err("Invalid channel routine update.");
            }
            Ok(spread(&[&named(value)?, &Value::Object(optional)]))
        }
        CHANNEL_ROUTINE_DELETE | CHANNEL_ROUTINE_TEST => named(value),
        CHANNEL_ROUTINE_RUNS => {
            let base = named(value)?;
            let limit = ch(&D::Num(None), rec(value).and_then(|m| m.get("limit")))?;
            Ok(spread(&[&base, &object(vec![("limit", limit)])]))
        }
        _ => err("Unknown channel route."),
    }
}

/// `channelRequest`.
pub fn channel_request(path: &str, value: &Value) -> Res {
    let name = pathname(path);
    let value_opt = Some(value);
    if name == CHANNEL_LIST {
        return Ok(Value::Object(Obj::new()));
    }
    if name == CHANNEL_DELETE {
        return owner(value_opt);
    }
    if is_channel_settings_route(&name) {
        return channel_settings_request(&name, value_opt);
    }
    if name == CHANNEL_READ {
        let Some(map) = value.as_object() else { return err("Invalid channel read request.") };
        let base = owner(value_opt)?;
        return match map.get("beforeSequence") {
            None => Ok(spread(&[&base])),
            Some(before) => Ok(spread(&[&base, &object(vec![("beforeSequence", ch(&D::Num(None), Some(before))?)])])),
        };
    }
    let Some(map) = value.as_object().filter(|_| name == CHANNEL_COMMAND) else { return err("Invalid channel command.") };
    let common = ch(
        &D::Rec(vec![
            ("type", D::OneOf(&["save", "archive", "restore", "read", "send", "stop", "resume", "reassign", "cancel"])),
            ("operationId", D::Ident),
            ("channelId", D::Ident),
        ]),
        value_opt,
    )?;
    match map.get("type").and_then(Value::as_str) {
        Some("save") => {
            let mut parts = vec![common.clone(), object(vec![("draft", channel_draft(map.get("draft"))?)])];
            if map.get("update") == Some(&Value::Bool(true)) {
                parts.push(object(vec![("update", Value::Bool(true))]));
            }
            Ok(spread(&parts.iter().collect::<Vec<_>>()))
        }
        Some("archive" | "restore") => Ok(common),
        Some("read") => {
            let through = ch(&D::Num(None), map.get("throughSequence"))?;
            Ok(spread(&[&common, &object(vec![("throughSequence", through)])]))
        }
        Some("send") => {
            let result = ch(
                &D::Rec(vec![
                    ("text", D::Str(100_000)),
                    ("recipientAgentId", D::Null(Box::new(D::Ident))),
                    ("replyToMessageId", D::Null(Box::new(D::Ident))),
                    ("attachmentDraftIds", id_list()),
                ]),
                value_opt,
            )?;
            let text_blank = !result.get("text").and_then(Value::as_str).is_some_and(has_text);
            let no_drafts = result.get("attachmentDraftIds").and_then(Value::as_array).is_some_and(Vec::is_empty);
            if result.get("text").and_then(Value::as_str).is_none() || (text_blank && no_drafts) {
                return err("Provide a channel message.");
            }
            Ok(spread(&[&common, &result]))
        }
        _ => {
            let extra = ch(&D::Rec(vec![("taskId", D::Ident), ("recipientAgentId", D::Null(Box::new(D::Ident)))]), value_opt)?;
            Ok(spread(&[&common, &extra]))
        }
    }
}

fn channel_settings_response(name: &str, value: Option<&Value>) -> Res {
    match name {
        CHANNEL_MEMORIES => ch(&D::List(Box::new(memory_decoder()), 64), value),
        CHANNEL_MEMORY_CREATE | CHANNEL_MEMORY_UPDATE => ch(&memory_decoder(), value),
        CHANNEL_MEMORY_DELETE | CHANNEL_MEMORY_CLEAR | CHANNEL_ROUTINE_DELETE => Ok(null()),
        CHANNEL_ROUTINES => ch(&D::List(Box::new(routine_decoder()), 64), value),
        CHANNEL_ROUTINE_CREATE | CHANNEL_ROUTINE_UPDATE => ch(&routine_decoder(), value),
        CHANNEL_ROUTINE_TEST => ch(&routine_run_decoder(), value),
        CHANNEL_ROUTINE_RUNS => ch(&D::List(Box::new(routine_run_decoder()), 100), value),
        _ => err("Unknown channel route."),
    }
}

fn preview_decoder() -> D {
    D::Null(Box::new(D::Rec(vec![("authorName", D::Str(120)), ("text", D::Str(200)), ("at", D::Str(80))])))
}

fn channel_list_item(value: Option<&Value>) -> Res {
    let head = ch(&D::Rec(vec![("unreadCount", D::Num(None)), ("activeTasks", D::Num(None)), ("lastMessage", preview_decoder())]), value)?;
    let channel = channel_fun(value)?;
    let mut fields = draft_fields();
    fields.extend([("id", D::Ident), ("archived", D::Bool), ("revision", D::Num(None)), ("createdAt", D::Str(80))]);
    let tail = ch(&D::Rec(fields), Some(&channel))?;
    Ok(spread(&[&head, &tail]))
}

/// `channelResponse`.
pub fn channel_response(path: &str, status: u16, value: &Value) -> Res {
    if status >= 400 {
        return ch(&D::Rec(vec![("error", D::Str(100_000))]), Some(value));
    }
    let name = pathname(path);
    let value_opt = Some(value);
    if name == CHANNEL_DELETE {
        return Ok(null());
    }
    if is_channel_settings_route(&name) {
        return channel_settings_response(&name, value_opt);
    }
    if name == CHANNEL_LIST {
        return ch(&D::List(Box::new(D::Fun(channel_list_item)), usize::MAX), value_opt);
    }
    if name == CHANNEL_READ {
        return ch(
            &D::Rec(vec![
                ("channel", D::Fun(channel_fun)),
                ("messages", D::List(Box::new(message_decoder()), 100)),
                ("tasks", D::List(Box::new(task_decoder()), usize::MAX)),
                ("olderCursor", D::Null(Box::new(D::Num(None)))),
                ("throughSequence", D::Num(None)),
            ]),
            value_opt,
        );
    }
    if name == CHANNEL_COMMAND {
        return channel_fun(value_opt);
    }
    err("Unknown channel route.")
}

// ---- mcp-v1.ts ---------------------------------------------------------------------------------------------------------

const MCP_LIST: &str = "/v1/mcp-servers";
const MCP_SAVE: &str = "/v1/mcp-servers/save";
const MCP_REMOVE: &str = "/v1/mcp-servers/delete";
const MCP_TOGGLE: &str = "/v1/mcp-servers/toggle";
const MCP_TEST: &str = "/v1/mcp-servers/test";
const MCP_PATHS: &[&str] = &[MCP_LIST, MCP_SAVE, MCP_REMOVE, MCP_TOGGLE, MCP_TEST];

pub fn is_mcp_route(path: &str) -> bool {
    MCP_PATHS.contains(&pathname(path).as_str())
}

fn mcp_pair() -> D {
    D::Rec(vec![("key", D::Str(255)), ("value", D::Str(8_192))])
}

fn mcp_config_decoder() -> D {
    D::Rec(vec![
        ("id", D::IdentOrEmpty),
        ("name", D::Str(80)),
        ("transport", D::OneOf(&["stdio", "http"])),
        ("enabled", D::Bool),
        ("command", D::Str(4_096)),
        ("args", D::List(Box::new(D::Str(4_096)), 64)),
        ("env", D::List(Box::new(mcp_pair()), 64)),
        ("envPassthrough", D::List(Box::new(D::Str(255)), 64)),
        ("workingDirectory", D::Str(4_096)),
        ("url", D::Str(2_048)),
        ("headers", D::List(Box::new(mcp_pair()), 32)),
    ])
}

fn mcp_config_fun(value: Option<&Value>) -> Res {
    mcp_config_decoder().dec(&MCP, value)
}

fn mcp(decoder: &D, value: Option<&Value>) -> Res {
    decoder.dec(&MCP, value)
}

/// `mcpRequest`.
pub fn mcp_request(path: &str, value: &Value) -> Res {
    let name = pathname(path);
    let v = Some(value);
    match name.as_str() {
        MCP_LIST => Ok(Value::Object(Obj::new())),
        MCP_SAVE | MCP_TEST => mcp(&D::Rec(vec![("config", D::Fun(mcp_config_fun))]), v),
        MCP_REMOVE => mcp(&D::Rec(vec![("mcpServerId", D::Ident)]), v),
        MCP_TOGGLE => mcp(&D::Rec(vec![("mcpServerId", D::Ident), ("enabled", D::Bool)]), v),
        _ => err("Unknown MCP route."),
    }
}

/// `mcpResponse`.
pub fn mcp_response(path: &str, status: u16, value: &Value) -> Res {
    if status >= 400 {
        return mcp(&D::Rec(vec![("error", D::Str(100_000))]), Some(value));
    }
    let name = pathname(path);
    if name == MCP_TEST {
        return mcp(&D::Rec(vec![("toolCount", D::Num(Some(10_000.0))), ("error", D::Null(Box::new(D::Str(2_000))))]), Some(value));
    }
    if MCP_PATHS.contains(&name.as_str()) {
        return mcp(&D::List(Box::new(D::Fun(mcp_config_fun)), 32), Some(value));
    }
    err("Unknown MCP route.")
}

// ---- storage-v1.ts -----------------------------------------------------------------------------------------------------

const STORAGE_USAGE: &str = "/v1/storage/usage";
const STORAGE_DELETE_FILE: &str = "/v1/storage/delete-file";
const STORAGE_CLEAR: &str = "/v1/storage/clear";

pub fn is_storage_route(path: &str) -> bool {
    [STORAGE_USAGE, STORAGE_DELETE_FILE, STORAGE_CLEAR].contains(&pathname(path).as_str())
}

fn st(decoder: &D, value: Option<&Value>) -> Res {
    decoder.dec(&ST, value)
}

fn storage_usage_decoder() -> D {
    let count = || D::Num(None);
    let nullable = |d: D| D::Null(Box::new(d));
    D::Rec(vec![
        ("scope", D::OneOf(&["host", "agent", "conversation"])),
        ("agentId", nullable(D::Ident)),
        ("conversationId", nullable(D::Ident)),
        ("scannedAt", D::Str(64)),
        ("freeBytes", nullable(count())),
        (
            "breakdown",
            D::List(
                Box::new(D::Rec(vec![
                    ("category", D::OneOf(&["workspaces", "attachments", "generated", "chats", "downloads", "caches", "runtimes", "logs"])),
                    ("bytes", count()),
                    ("removable", D::Bool),
                ])),
                8,
            ),
        ),
        (
            "agents",
            D::List(Box::new(D::Rec(vec![("agentId", D::Ident), ("bytes", count()), ("fileCount", count()), ("conversationCount", count())])), 500),
        ),
        (
            "conversations",
            D::List(
                Box::new(D::Rec(vec![("id", D::Ident), ("title", D::Str(255)), ("agentId", D::Ident), ("bytes", count()), ("fileCount", count()), ("messageCount", count())])),
                200,
            ),
        ),
        (
            "files",
            D::List(
                Box::new(D::Rec(vec![
                    ("id", D::Ident),
                    ("name", D::Str(255)),
                    ("size", count()),
                    ("kind", D::OneOf(&["image", "file"])),
                    ("mimeType", D::Str(255)),
                    ("previewKind", D::OneOf(&["image", "pdf", "text", "none"])),
                    ("previewUrl", nullable(D::Str(2_048))),
                    ("source", D::OneOf(&["attachment", "generated"])),
                    ("agentId", nullable(D::Ident)),
                    ("conversation", nullable(D::Rec(vec![("id", D::Ident), ("title", D::Str(255))]))),
                    ("messageId", nullable(D::Ident)),
                    ("createdAt", D::Str(64)),
                    ("status", D::OneOf(&["available", "missing"])),
                    ("deletable", D::Bool),
                ])),
                2_000,
            ),
        ),
        ("truncated", D::Bool),
    ])
}

/// `storageRequest`.
pub fn storage_request(path: &str, value: &Value) -> Res {
    let name = pathname(path);
    let v = Some(value);
    match name.as_str() {
        STORAGE_USAGE => {
            let mut decoded = st(&D::Rec(vec![("scope", D::OneOf(&["host", "agent", "conversation"]))]), v)?;
            let map = value.as_object().expect("a record decoded");
            let out = decoded.as_object_mut().expect("an object");
            for (key, decoder) in [("agentId", D::Ident), ("conversationId", D::Ident), ("force", D::Bool)] {
                if let Some(item) = map.get(key) {
                    out.insert(key.to_string(), st(&decoder, Some(item))?);
                }
            }
            Ok(decoded)
        }
        STORAGE_DELETE_FILE => st(&D::Rec(vec![("fileId", D::Ident)]), v),
        STORAGE_CLEAR => st(&D::Rec(vec![("category", D::OneOf(&["caches", "logs"]))]), v),
        _ => err("Unknown storage route."),
    }
}

/// `storageResponse`.
pub fn storage_response(path: &str, status: u16, value: &Value) -> Res {
    if status >= 400 {
        return st(&D::Rec(vec![("error", D::Str(100_000))]), Some(value));
    }
    match pathname(path).as_str() {
        STORAGE_USAGE => st(&storage_usage_decoder(), Some(value)),
        STORAGE_DELETE_FILE | STORAGE_CLEAR => st(&D::Rec(vec![]), Some(value)),
        _ => err("Unknown storage route."),
    }
}

// ---- channel feature helpers (channel-*-v1.ts, history-extent-v1.ts) -----------------------------------------------------

fn is_record(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_object)
}

/// `{ ...projected, key: inner }` (the key keeps its place when present).
fn with_key(projected: &Value, key: &str, inner: Value) -> Value {
    let mut out = projected.as_object().cloned().unwrap_or_default();
    out.insert(key.to_string(), inner);
    Value::Object(out)
}

fn map_by_index(projected: &Value, source: &Value, each: impl Fn(&Value, &Value) -> Res) -> Res {
    match (projected.as_array(), source.as_array()) {
        (Some(items), Some(sources)) => items
            .iter()
            .enumerate()
            .map(|(index, item)| each(item, sources.get(index).unwrap_or(&Value::Null)))
            .collect::<Res<Vec<_>>>()
            .map(Value::Array),
        _ => Ok(projected.clone()),
    }
}

/// The shared shape of isolation, picture and browser: the command and image answers carry the fields themselves, the
/// read answer in `channel`, the list answer in every summary.
fn with_channel_fields(
    name: &str,
    projected: &Value,
    source: &Value,
    on_command: bool,
    with: &dyn Fn(&Value, &Value) -> Res,
) -> Res {
    if name == CHANNEL_COMMAND || (on_command && name == CHANNEL_IMAGE) {
        return with(projected, source);
    }
    if name == CHANNEL_READ {
        let (Some(_), Some(source_map)) = (projected.as_object(), source.as_object()) else { return Ok(projected.clone()) };
        let current = projected.get("channel").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
        let inner = with(&current, source_map.get("channel").unwrap_or(&Value::Null))?;
        return Ok(with_key(projected, "channel", inner));
    }
    if name != CHANNEL_LIST {
        return Ok(projected.clone());
    }
    map_by_index(projected, source, |summary, item| with(summary, item))
}

fn isolation_fields(source: &Value) -> Res {
    let Some(map) = source.as_object() else { return Ok(Value::Object(Obj::new())) };
    match map.get("isolated") {
        None => Ok(Value::Object(Obj::new())),
        Some(Value::Bool(flag)) => Ok(object(vec![("isolated", Value::Bool(*flag))])),
        Some(_) => err("Invalid channel isolation."),
    }
}

/// `withX(projected, source)`: the fields are only read when the answer is a record.
fn merge_lazy(projected: &Value, fields: impl FnOnce() -> Res) -> Res {
    if projected.is_object() { Ok(spread(&[projected, &fields()?])) } else { Ok(projected.clone()) }
}

fn draft_save(name: &str, projected: &Value) -> bool {
    name == CHANNEL_COMMAND && projected.is_object() && projected.get("type") == Some(&Value::String("save".into()))
}

pub fn with_channel_draft_isolation(path: &str, projected: &Value, source: &Value) -> Res {
    if !draft_save(&pathname(path), projected) || !source.is_object() || projected.get("draft").is_none() {
        return Ok(projected.clone());
    }
    let draft = projected.get("draft").unwrap_or(&Value::Null);
    let inner = merge_lazy(draft, || isolation_fields(source.get("draft").unwrap_or(&Value::Null)))?;
    Ok(with_key(projected, "draft", inner))
}

pub fn with_channel_isolation(path: &str, projected: &Value, source: &Value) -> Res {
    with_channel_fields(&pathname(path), projected, source, false, &|p, s| merge_lazy(p, || isolation_fields(s)))
}

const CHANNEL_IMAGE: &str = "/v1/channels/image";

fn picture_icon(value: &Value) -> Res {
    static NAME: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    if value.is_null() {
        return Ok(Value::Null);
    }
    let name = NAME.get_or_init(|| Regex::new(r"^[a-z][a-z0-9-]{0,39}$").expect("pattern"));
    let ok = value.as_object().is_some_and(|map| {
        map.get("name").and_then(Value::as_str).is_some_and(|n| name.is_match(n))
            && num(map.get("hue")).is_some_and(|hue| is_integer(hue) && (0.0..360.0).contains(&hue))
    });
    if !ok {
        return err("Invalid channel icon.");
    }
    Ok(object(vec![("name", value["name"].clone()), ("hue", value["hue"].clone())]))
}

fn picture_image_url(value: &Value) -> Res {
    if value.is_null() {
        return Ok(Value::Null);
    }
    match value.as_str() {
        Some(text) if utf16_len(text) <= 2048 && text.starts_with("codebot-avatar://channel/") => Ok(value.clone()),
        _ => err("Invalid channel image."),
    }
}

fn picture(source: &Value, with_image: bool) -> Res {
    let Some(map) = source.as_object() else { return Ok(Value::Object(Obj::new())) };
    let mut out = Obj::new();
    if let Some(icon) = map.get("icon") {
        out.insert("icon".into(), picture_icon(icon)?);
    }
    if let Some(url) = map.get("imageUrl").filter(|_| with_image) {
        out.insert("imageUrl".into(), picture_image_url(url)?);
    }
    Ok(Value::Object(out))
}

pub fn with_channel_draft_picture(path: &str, projected: &Value, source: &Value) -> Res {
    if !draft_save(&pathname(path), projected) || !source.is_object() || !is_record(projected.get("draft")) {
        return Ok(projected.clone());
    }
    let draft = projected.get("draft").unwrap_or(&Value::Null);
    let extra = picture(source.get("draft").unwrap_or(&Value::Null), false)?;
    Ok(with_key(projected, "draft", spread(&[draft, &extra])))
}

pub fn with_channel_picture(path: &str, projected: &Value, source: &Value) -> Res {
    with_channel_fields(&pathname(path), projected, source, true, &|p, s| merge_lazy(p, || picture(s, true)))
}

fn browser_fields(source: &Value) -> Res {
    let Some(map) = source.as_object() else { return Ok(Value::Object(Obj::new())) };
    let Some(value) = map.get("browser") else { return Ok(Value::Object(Obj::new())) };
    if let Some(inner) = value.as_object() {
        let kind = inner.get("kind").and_then(Value::as_str);
        if matches!(kind, Some("members" | "none")) && inner.len() == 1 {
            return Ok(object(vec![("browser", object(vec![("kind", inner["kind"].clone())]))]));
        }
        if kind == Some("member") && ident(inner.get("agentId")) && inner.len() == 2 {
            return Ok(object(vec![("browser", object(vec![("kind", "member".into()), ("agentId", inner["agentId"].clone())]))]));
        }
    }
    err("Invalid channel browser setting.")
}

pub fn with_channel_draft_browser(path: &str, projected: &Value, source: &Value) -> Res {
    if !draft_save(&pathname(path), projected) || !source.is_object() || !is_record(projected.get("draft")) {
        return Ok(projected.clone());
    }
    let draft = projected.get("draft").unwrap_or(&Value::Null);
    let inner = merge_lazy(draft, || browser_fields(source.get("draft").unwrap_or(&Value::Null)))?;
    Ok(with_key(projected, "draft", inner))
}

pub fn with_channel_browser(path: &str, projected: &Value, source: &Value) -> Res {
    with_channel_fields(&pathname(path), projected, source, false, &|p, s| {
        merge_lazy(p, || {
            // The view of a member empties the choice of an agent that the member cannot see.
            if s.get("browser").is_some_and(Value::is_null) {
                return Ok(object(vec![("browser", object(vec![("kind", "none".into())]))]));
            }
            browser_fields(s)
        })
    })
}

fn id_set(value: &Value) -> Option<Vec<&str>> {
    let items = value.as_array()?;
    items.iter().map(|id| id.as_str().filter(|s| !s.is_empty() && utf16_len(s) <= 128)).collect()
}

pub fn with_channel_seen_subtasks(path: &str, projected: &Value, source: &Value) -> Res {
    if pathname(path) != CHANNEL_READ {
        return Ok(projected.clone());
    }
    let (Some(tasks), Some(source_map)) = (projected.get("tasks").and_then(Value::as_array), source.as_object()) else { return Ok(projected.clone()) };
    let Some(originals) = source_map.get("tasks").and_then(Value::as_array) else { return Ok(projected.clone()) };
    let mut out = Vec::new();
    for (index, task) in tasks.iter().enumerate() {
        let seen = originals.get(index).and_then(|o| o.get("seenDependencies"));
        let Some(seen) = seen.filter(|_| task.is_object()) else {
            out.push(task.clone());
            continue;
        };
        let invalid = || err("Invalid channel seen dependencies.");
        let ids = match id_set(seen) {
            Some(ids) if ids.len() <= 100 && ids.iter().collect::<HashSet<_>>().len() == ids.len() => ids,
            _ => return invalid(),
        };
        let dependencies: Vec<&str> = task.get("dependencies").and_then(Value::as_array).map(|d| d.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        if task.get("state") != Some(&Value::String("waiting".into())) || !ids.iter().all(|id| dependencies.contains(id)) {
            return invalid();
        }
        out.push(with_key(task, "seenDependencies", seen.clone()));
    }
    Ok(with_key(projected, "tasks", Value::Array(out)))
}

pub fn with_channel_task_waits(path: &str, projected: &Value, source: &Value) -> Res {
    if pathname(path) != CHANNEL_READ {
        return Ok(projected.clone());
    }
    let Some(waits) = source.as_object().and_then(|m| m.get("waits")).filter(|_| projected.is_object()) else { return Ok(projected.clone()) };
    let invalid = || err("Invalid channel task waits.");
    let tasks: Vec<&Value> = projected.get("tasks").and_then(Value::as_array).map(|t| t.iter().filter(|v| v.is_object()).collect()).unwrap_or_default();
    let Some(waits) = waits.as_array().filter(|w| w.len() <= tasks.len()) else { return invalid() };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for wait in waits {
        let (task_id, agent_id) = (wait.get("taskId"), wait.get("agentId"));
        if !wait.is_object() || !ident(task_id) || !ident(agent_id) || !seen.insert(task_id.and_then(Value::as_str).unwrap_or_default().to_string()) {
            return invalid();
        }
        let task = tasks.iter().find(|item| item.get("id") == task_id);
        if !task.is_some_and(|t| t.get("state") == Some(&Value::String("queued".into())) && t.get("ownerAgentId") == agent_id) {
            return invalid();
        }
        let (task_id, agent_id) = (task_id.cloned().unwrap_or_default(), agent_id.cloned().unwrap_or_default());
        if wait.get("reason") == Some(&Value::String("channel-full".into())) {
            out.push(object(vec![("taskId", task_id), ("agentId", agent_id), ("reason", "channel-full".into())]));
            continue;
        }
        let name_ok = wait.get("channelName").and_then(Value::as_str).is_some_and(|n| !n.is_empty() && utf16_len(n) <= 80);
        if wait.get("reason") != Some(&Value::String("agent-busy".into())) || !ident(wait.get("channelId")) || !name_ok {
            return invalid();
        }
        out.push(object(vec![
            ("taskId", task_id),
            ("agentId", agent_id),
            ("reason", "agent-busy".into()),
            ("channelId", wait["channelId"].clone()),
            ("channelName", wait["channelName"].clone()),
        ]));
    }
    Ok(with_key(projected, "waits", Value::Array(out)))
}

fn history_extent(source: &Value) -> Res<Obj> {
    let Some(map) = source.as_object() else { return Ok(Obj::new()) };
    let count = map.get("olderCount");
    if count.is_some() && !num(count).is_some_and(|n| is_safe_integer(n) && n >= 0.0) {
        return err("Invalid history olderCount.");
    }
    let at = map.get("oldestAt");
    if at.is_some() && !bounded(at, 64) {
        return err("Invalid history oldestAt.");
    }
    let mut out = Obj::new();
    if let Some(count) = count {
        out.insert("olderCount".into(), count.clone());
    }
    if let Some(at) = at {
        out.insert("oldestAt".into(), at.clone());
    }
    Ok(out)
}

pub fn with_channel_history_extent(projected: &Value, source: &Value) -> Res {
    if !projected.is_object() {
        return Ok(projected.clone());
    }
    let extent = history_extent(source)?;
    if extent.is_empty() { Ok(projected.clone()) } else { Ok(spread(&[projected, &Value::Object(extent)])) }
}

fn attention_threads(value: Option<&Value>) -> Res {
    let Some(items) = value.and_then(Value::as_array).filter(|a| a.len() <= 100) else { return err("Invalid channel threads.") };
    items
        .iter()
        .map(|item| {
            let Some(map) = item.as_object() else { return err("Invalid channel thread.") };
            if !ident(map.get("agentId")) {
                return err("Invalid channel agent.");
            }
            if !ident(map.get("threadId")) {
                return err("Invalid channel thread.");
            }
            Ok(object(vec![("agentId", map["agentId"].clone()), ("threadId", map["threadId"].clone())]))
        })
        .collect::<Res<Vec<_>>>()
        .map(Value::Array)
}

fn with_summary_attention(projected: &Value, source: &Value) -> Res {
    let (Some(_), Some(source_map)) = (projected.as_object(), source.as_object()) else { return Ok(projected.clone()) };
    let mut result = projected.as_object().cloned().unwrap_or_default();
    if let Some(threads) = source_map.get("threads") {
        result.insert("threads".into(), attention_threads(Some(threads))?);
    }
    if let Some(open) = source_map.get("openTasks") {
        if !num(Some(open)).is_some_and(|n| is_safe_integer(n) && n >= 0.0) {
            return err("Invalid channel open tasks.");
        }
        result.insert("openTasks".into(), open.clone());
    }
    let preview = source_map.get("lastMessage");
    if !is_record(result.get("lastMessage")) || !is_record(preview) {
        return Ok(Value::Object(result));
    }
    let preview = preview.and_then(Value::as_object).expect("a record");
    let mut added = Obj::new();
    if let Some(author) = preview.get("author").filter(|a| !a.is_null()) {
        let kind = author.get("kind").and_then(Value::as_str);
        if !author.is_object() || !kind.is_some_and(|k| ["member", "agent", "coordinator"].contains(&k)) {
            return err("Invalid channel preview author.");
        }
        if !ident(author.get("id")) {
            return err("Invalid channel author.");
        }
        added.insert("author".into(), object(vec![("kind", author["kind"].clone()), ("id", author["id"].clone())]));
    }
    if let Some(status) = preview.get("status") {
        if !status.as_str().is_some_and(|s| ["streaming", "completed", "failed", "interrupted"].contains(&s)) {
            return err("Invalid channel preview status.");
        }
        added.insert("status".into(), status.clone());
    }
    if preview.get("mentionsReader") == Some(&Value::Bool(true)) {
        added.insert("mentionsReader".into(), Value::Bool(true));
    }
    let last = result.get("lastMessage").cloned().unwrap_or_default();
    result.insert("lastMessage".into(), spread(&[&last, &Value::Object(added)]));
    Ok(Value::Object(result))
}

fn with_page_ui_blocks(projected: &Value, source: &Value) -> Res {
    let (Some(messages), Some(source_map)) = (projected.get("messages").and_then(Value::as_array), source.as_object()) else { return Ok(projected.clone()) };
    let Some(source_messages) = source_map.get("messages").and_then(Value::as_array) else { return Ok(projected.clone()) };
    let inner = |entry: &Value| entry.as_object().map_or(Value::Null, |m| m.get("message").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null));
    let projected_inner = Value::Array(messages.iter().map(inner).collect());
    let source_inner = Value::Array(source_messages.iter().map(|e| e.as_object().and_then(|m| m.get("message")).cloned().unwrap_or(Value::Null)).collect());
    let blocks = with_conversation_ui_blocks(&object(vec![("messages", projected_inner)]), &object(vec![("messages", source_inner)]))?;
    let Some(blocked) = blocks.get("messages").and_then(Value::as_array) else { return Ok(projected.clone()) };
    let mapped: Vec<Value> = messages
        .iter()
        .enumerate()
        .map(|(index, entry)| match (entry.as_object(), blocked.get(index)) {
            (Some(_), Some(message)) => with_key(entry, "message", message.clone()),
            _ => entry.clone(),
        })
        .collect();
    Ok(with_key(projected, "messages", Value::Array(mapped)))
}

pub fn with_channel_attention(path: &str, projected: &Value, source: &Value) -> Res {
    let name = pathname(path);
    if name == CHANNEL_READ {
        return with_page_ui_blocks(projected, source);
    }
    if name != CHANNEL_LIST {
        return Ok(projected.clone());
    }
    map_by_index(projected, source, with_summary_attention)
}

pub fn with_storage_workflow_files(path: &str, projected: &Value, source: &Value) -> Res {
    if pathname(path) != STORAGE_USAGE {
        return Ok(projected.clone());
    }
    let (Some(files), Some(source_files)) = (
        projected.get("files").and_then(Value::as_array).filter(|_| projected.is_object() && source.is_object()),
        source.get("files").and_then(Value::as_array),
    ) else {
        return Ok(projected.clone());
    };
    let mut workflows: std::collections::HashMap<&str, &Value> = std::collections::HashMap::new();
    let mut any = false;
    for file in source_files {
        if let Some(tag) = file.as_object().and_then(|m| m.get("workflow")) {
            any = true;
            if let Some(id) = file.get("id").and_then(Value::as_str) {
                workflows.insert(id, tag);
            }
        }
    }
    if !any {
        return Ok(projected.clone());
    }
    let invalid = || err("Invalid storage workflow file.");
    let name = |value: Option<&Value>| -> Res { if bounded(value, 255) { Ok(value.cloned().unwrap_or_default()) } else { invalid() } };
    let identifier = |value: Option<&Value>| -> Res { if ident(value) { Ok(value.cloned().unwrap_or_default()) } else { invalid() } };
    let mut out = Vec::new();
    for file in files {
        let tag = file.get("id").and_then(Value::as_str).and_then(|id| workflows.get(id));
        let (Some(tag), true) = (tag, file.is_object()) else {
            out.push(file.clone());
            continue;
        };
        let Some(tag_map) = tag.as_object() else { return invalid() };
        let folder = match tag_map.get("folder") {
            Some(Value::Null) => Value::Null,
            Some(Value::Object(folder)) => object(vec![("id", identifier(folder.get("id"))?), ("name", name(folder.get("name"))?)]),
            _ => return invalid(),
        };
        let workflow = object(vec![("id", identifier(tag_map.get("id"))?), ("name", name(tag_map.get("name"))?), ("folder", folder)]);
        out.push(with_key(file, "workflow", workflow));
    }
    Ok(with_key(projected, "files", Value::Array(out)))
}

// ---- group-chat-v1.ts ---------------------------------------------------------------------------------------------------

pub const GROUP_CHAT_PEOPLE_LIMIT: usize = 200;
pub const GROUP_CHAT_MENTION_LIMIT: usize = 50;

fn admin_ident(value: Option<&Value>) -> Res {
    match value {
        Some(Value::String(text)) if !text.is_empty() && utf16_len(text) <= 128 => Ok(value.cloned().unwrap_or_default()),
        _ => err("Invalid admin identifier."),
    }
}

fn group_chat_since(value: &Value) -> Res {
    match value {
        Value::String(text) if text == "start" => Ok(value.clone()),
        other => match num(Some(other)) {
            Some(n) if is_safe_integer(n) && n >= 0.0 => Ok(other.clone()),
            _ => err("Invalid chat position."),
        },
    }
}

pub fn group_chat_people(value: Option<&Value>) -> Res {
    let Some(items) = value.and_then(Value::as_array).filter(|items| items.len() <= GROUP_CHAT_PEOPLE_LIMIT) else {
        return err("Invalid admin list.");
    };
    let mut out = Vec::new();
    let mut ids: Vec<Value> = Vec::new();
    for item in items {
        let Some(map) = item.as_object() else { return err("Invalid admin record.") };
        let member = admin_ident(map.get("memberId"))?;
        let mut person = Obj::new();
        person.insert("memberId".into(), member.clone());
        if let Some(since) = map.get("since") {
            person.insert("since".into(), group_chat_since(since)?);
        }
        ids.push(member);
        out.push(Value::Object(person));
    }
    let unique: HashSet<&str> = ids.iter().filter_map(Value::as_str).collect();
    if unique.len() != ids.len() {
        return err("Duplicate chat person.");
    }
    Ok(Value::Array(out))
}

fn group_chat_talk(value: &Value) -> Res {
    match value.as_str() {
        Some("agents" | "people") => Ok(value.clone()),
        _ => err("Invalid admin value."),
    }
}

fn group_chat_present(source: &Value, keys: &[&str]) -> Res {
    let Some(map) = source.as_object() else { return Ok(Value::Object(Obj::new())) };
    let mut out = Obj::new();
    for key in keys {
        let Some(value) = map.get(*key) else { continue };
        let decoded = match *key {
            "people" => group_chat_people(Some(value))?,
            "talk" => group_chat_talk(value)?,
            "agentsAnswer" => match value.as_str() {
                Some("auto" | "mention") => value.clone(),
                _ => return err("Invalid admin value."),
            },
            _ => admin_ident(Some(value))?,
        };
        out.insert((*key).to_string(), decoded);
    }
    Ok(Value::Object(out))
}

fn group_chat_stored(source: &Value) -> Res {
    let result = group_chat_present(source, &["people"])?;
    let missing = result
        .get("people")
        .and_then(Value::as_array)
        .is_some_and(|people| people.iter().any(|person| person.get("since").is_none()));
    if missing {
        return err("A stored chat person has no position.");
    }
    Ok(result)
}

fn group_chat_channel(projected: &Value, source: &Value) -> Res {
    if !source.is_object() {
        return Ok(projected.clone());
    }
    let people = group_chat_stored(source)?;
    let rest = group_chat_present(source, &["talk", "projectId", "agentsAnswer"])?;
    if projected.is_object() { Ok(spread(&[projected, &people, &rest])) } else { Ok(projected.clone()) }
}

pub fn with_channel_group_chat(path: &str, projected: &Value, source: &Value) -> Res {
    let name = pathname(path);
    let shown = with_channel_fields(&name, projected, source, false, &group_chat_channel)?;
    match source.get("agentStates").filter(|_| name == CHANNEL_READ && shown.is_object()) {
        Some(states) => Ok(with_key(&shown, "agentStates", group_chat_agent_states(states)?)),
        None => Ok(shown),
    }
}

const AGENT_STATE_LIMIT: usize = 200;
const AGENT_STATE_REASON_LIMIT: usize = 500;

fn group_chat_agent_states(value: &Value) -> Res {
    let invalid = || err("Invalid chat agent states.");
    let Some(states) = value.as_array().filter(|states| states.len() <= AGENT_STATE_LIMIT) else { return invalid() };
    let mut out = Vec::new();
    for state in states {
        let name_ok = state.get("name").and_then(Value::as_str).is_some_and(|name| !name.is_empty() && utf16_len(name) <= 200);
        let kind_ok = state.get("state").and_then(Value::as_str).is_some_and(|kind| matches!(kind, "working" | "approval" | "failed"));
        let reason_ok = match state.get("reason") {
            None | Some(Value::Null) => true,
            Some(reason) => reason.as_str().is_some_and(|reason| utf16_len(reason) <= AGENT_STATE_REASON_LIMIT),
        };
        let retry_ok = state.get("retry").is_none_or(Value::is_boolean) && state.get("stop").is_none_or(Value::is_boolean);
        if !ident(state.get("taskId")) || !ident(state.get("agentId")) || !name_ok || !kind_ok || !reason_ok || !retry_ok {
            return invalid();
        }
        let mut shown = Obj::new();
        for key in ["taskId", "agentId", "name", "state", "reason", "retry", "stop"] {
            if let Some(field) = state.get(key) {
                shown.insert(key.to_string(), field.clone());
            }
        }
        out.push(Value::Object(shown));
    }
    Ok(Value::Array(out))
}

pub fn with_channel_draft_group_chat(path: &str, projected: &Value, source: &Value) -> Res {
    if pathname(path) != CHANNEL_COMMAND || !projected.is_object() || !source.is_object() {
        return Ok(projected.clone());
    }
    match projected.get("type").and_then(Value::as_str) {
        Some("save") => {
            let (Some(draft), Some(source_draft)) = (projected.get("draft").filter(|d| d.is_object()), source.get("draft").filter(|d| d.is_object())) else {
                return Ok(projected.clone());
            };
            let extra = group_chat_present(source_draft, &["people", "talk", "agentsAnswer"])?;
            Ok(with_key(projected, "draft", spread(&[draft, &extra])))
        }
        Some("send") => {
            let mut extra = Obj::new();
            if let Some(mentions) = source.get("mentionMemberIds") {
                extra.insert("mentionMemberIds".into(), group_chat_mentions(mentions)?);
            }
            if let Some(ask) = source.get("askAgents") {
                if !ask.is_boolean() {
                    return err("Invalid admin flag.");
                }
                extra.insert("askAgents".into(), ask.clone());
            }
            Ok(spread(&[projected, &Value::Object(extra)]))
        }
        _ => Ok(projected.clone()),
    }
}

fn group_chat_mentions(value: &Value) -> Res {
    let Some(items) = value.as_array().filter(|items| items.len() <= GROUP_CHAT_MENTION_LIMIT) else {
        return err("Invalid admin list.");
    };
    let decoded = items.iter().map(|item| admin_ident(Some(item))).collect::<Res<Vec<_>>>()?;
    let unique: HashSet<&str> = decoded.iter().filter_map(Value::as_str).collect();
    if unique.len() != decoded.len() {
        return err("Duplicate mention.");
    }
    Ok(Value::Array(decoded))
}

// ---- side-routes.ts ----------------------------------------------------------------------------------------------------

/// `TeamSideRouteOptions` (every capability the peer announced).
#[derive(Clone, Copy, Default)]
pub struct SideOptions {
    pub history_extent: bool,
    pub channel_attention: bool,
    pub agent_task_ui_blocks: bool,
    pub channel_isolation: bool,
    pub channel_picture: bool,
    pub channel_browser: bool,
    pub channel_seen_subtasks: bool,
    pub channel_task_waits: bool,
    pub mcp_many_servers: bool,
    pub provider_many_accounts: bool,
    pub provider_account_usage_details: bool,
    pub routine_results_whatsapp: bool,
    pub storage_workflow_files: bool,
    pub group_chat: bool,
}

/// Admin codecs with the limits of the "many" capabilities (`mcp-many-servers-v1`, `provider-many-accounts-v1`,
/// `routine-results-whatsapp-v1`), derived from the ported frozen trees.
struct Many {
    accounts: RouteCodec,
    models: RouteCodec,
    pool: RouteCodec,
    usage_reset: RouteCodec,
    pool_update: RouteCodec,
    sign_ins: RouteCodec,
    sign_out: RouteCodec,
    results_options: RouteCodec,
    results_destination: RouteCodec,
    results_set_destination: RouteCodec,
    usage_details: RouteCodec,
}

/// `provider-account-usage-details-v1.ts`.
fn usage_details_schema() -> Value {
    let base = wire::route_json("/v1/admin/providers/accounts/usage").expect("the account usage codec").pointer("/response/required/limits/inner/required");
    let base = base.cloned().unwrap_or_default();
    let window = base["secondary"].clone();
    let name = json!({ "op": "string", "max": 128 });
    let yes = json!({ "op": "check", "kind": "true", "message": "Invalid admin flag." });
    let group = json!({
        "op": "fields",
        "required": { "name": name, "models": { "op": "list", "inner": name, "max": 16 }, "primary": window, "secondary": window },
        "optional": {},
    });
    let optional = json!({
        "tertiary": window["inner"],
        "groups": { "op": "list", "inner": group, "max": 16 },
        "readFailed": yes,
        "signInRequired": yes,
        "readAt": { "op": "count" },
        "accountKey": { "op": "string", "max": 16 },
    });
    let sign_in = json!({ "id": base["id"], "primary": window, "secondary": window });
    let mut account = sign_in.clone();
    account["accountId"] = base["accountId"].clone();
    let rows = |required: Value, max: usize| json!({ "op": "list", "inner": { "op": "fields", "required": required, "optional": optional }, "max": max });
    json!({ "limits": rows(account, 64 * 20), "signIns": rows(sign_in, 64) })
}

fn derived(path: &str, edits: &[(&str, Value)]) -> RouteCodec {
    let mut entry = wire::route_json(path).unwrap_or_else(|| panic!("{path}: no ported codec")).clone();
    for (pointer, value) in edits {
        *entry.pointer_mut(pointer).unwrap_or_else(|| panic!("{path}: {pointer}")) = value.clone();
    }
    route_codec_from_json(&entry).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn many() -> &'static Many {
    static MANY: std::sync::OnceLock<Many> = std::sync::OnceLock::new();
    const ACCOUNTS_LIST: &str = "/response/required/providers/inner/required/accounts/max";
    const PLATFORMS: [&str; 4] = ["slack", "discord", "telegram", "whatsapp"];
    MANY.get_or_init(|| Many {
        accounts: derived("/v1/admin/providers/accounts/list", &[(ACCOUNTS_LIST, json!(20))]),
        models: derived("/v1/admin/providers/accounts/models", &[(ACCOUNTS_LIST, json!(20))]),
        pool: derived(
            "/v1/admin/providers/accounts/pool",
            &[
                ("/response/required/pools/inner/required/leftOut/max", json!(20)),
                ("/response/required/pools/inner/optional/order/max", json!(20)),
                ("/response/required/pools/inner/optional/payPerUse/max", json!(20)),
            ],
        ),
        usage_details: derived("/v1/admin/providers/accounts/usage", &[("/response/required", usage_details_schema())]),
        usage_reset: derived("/v1/admin/providers/usage-reset/list", &[("/response/required/accounts/max", json!(20))]),
        pool_update: derived(
            "/v1/admin/providers/accounts/pool/update",
            &[("/request/required/leftOut/max", json!(20)), ("/request/optional/order/max", json!(20))],
        ),
        sign_ins: derived("/v1/admin/mcp-servers/sign-ins", &[("/response/max", json!(100))]),
        sign_out: derived("/v1/admin/mcp-servers/sign-out", &[("/response/max", json!(100))]),
        results_options: derived("/v1/admin/routine-results/options", &[("/response/required/connections/inner/required/platform/choices", json!(PLATFORMS))]),
        results_destination: derived(
            "/v1/admin/routine-results/destination",
            &[("/response/required/destination/inner/required/platform/choices", json!(PLATFORMS))],
        ),
        results_set_destination: derived(
            "/v1/admin/routine-results/destination/update",
            &[("/response/required/destination/inner/required/platform/choices", json!(PLATFORMS))],
        ),
    })
}

fn many_accounts_response(name: &str) -> Option<&'static RouteCodec> {
    let many = many();
    match name {
        "/v1/admin/providers/accounts/list" => Some(&many.accounts),
        "/v1/admin/providers/accounts/models" => Some(&many.models),
        "/v1/admin/providers/accounts/pool" => Some(&many.pool),
        "/v1/admin/providers/usage-reset/list" => Some(&many.usage_reset),
        _ => None,
    }
}

fn results_response(name: &str) -> Option<&'static RouteCodec> {
    let many = many();
    match name {
        "/v1/admin/routine-results/options" => Some(&many.results_options),
        "/v1/admin/routine-results/destination" => Some(&many.results_destination),
        "/v1/admin/routine-results/destination/update" => Some(&many.results_set_destination),
        _ => None,
    }
}

fn is_attachment_preview_route(path: &str) -> bool {
    static PATTERN: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"^/v1/attachments/[^/]+/preview$").expect("pattern")).is_match(&pathname(path))
}

/// One entry of `teamSideRouteCodec(path)`.
#[derive(Clone, Copy)]
pub enum SideCodec {
    Channel,
    ChannelPicture,
    Mcp,
    Storage,
    AttachmentPreview,
    /// The audit log of the server. Its codec is written by hand and is not in `wire-schemas.json`.
    Audit,
    Admin(&'static RouteCodec),
}

/// `teamSideRouteCodec`.
pub fn team_side_route_codec(path: &str) -> Option<SideCodec> {
    if is_channel_route(path) {
        return Some(SideCodec::Channel);
    }
    if pathname(path) == CHANNEL_IMAGE {
        return Some(SideCodec::ChannelPicture);
    }
    if is_mcp_route(path) {
        return Some(SideCodec::Mcp);
    }
    if is_storage_route(path) {
        return Some(SideCodec::Storage);
    }
    if is_attachment_preview_route(path) {
        return Some(SideCodec::AttachmentPreview);
    }
    if pathname(path) == SERVER_AUDIT_READ {
        return Some(SideCodec::Audit);
    }
    route_codec(&pathname(path)).map(SideCodec::Admin)
}

fn error_envelope(status: u16, value: &Value) -> Option<Res> {
    // `adminRoute`: a status of 400 and above is `{ error, code? }`.
    (status >= 400).then(|| {
        let codec = route_codec("/v1/admin/host/appearance").expect("a ported route");
        codec.decode_response(status, value)
    })
}

impl SideCodec {
    /// `request(path, value, options)`.
    pub fn request(&self, path: &str, value: &Value, options: &SideOptions) -> Res {
        match self {
            SideCodec::Channel => {
                let projected = channel_request(path, value)?;
                let isolated = if options.channel_isolation { with_channel_draft_isolation(path, &projected, value)? } else { projected };
                let pictured = if options.channel_picture { with_channel_draft_picture(path, &isolated, value)? } else { isolated };
                let browser = if options.channel_browser { with_channel_draft_browser(path, &pictured, value)? } else { pictured };
                if options.group_chat { with_channel_draft_group_chat(path, &browser, value) } else { Ok(browser) }
            }
            SideCodec::ChannelPicture => Ok(Value::Null),
            SideCodec::Mcp => mcp_request(path, value),
            SideCodec::Storage => storage_request(path, value),
            SideCodec::AttachmentPreview => {
                let empty = value.is_null() || value.as_object().is_some_and(Obj::is_empty);
                if empty { Ok(Value::Null) } else { err("Invalid attachment preview request.") }
            }
            SideCodec::Audit => decode_audit_request(value),
            SideCodec::Admin(admin) => {
                if options.provider_many_accounts && pathname(path) == "/v1/admin/providers/accounts/pool/update" {
                    return many().pool_update.decode_request(value);
                }
                admin.decode_request(value)
            }
        }
    }

    /// `response(path, status, value, options)`.
    pub fn response(&self, path: &str, status: u16, value: &Value, options: &SideOptions) -> Res {
        let ok = status < 400;
        match self {
            SideCodec::Channel => {
                let projected = channel_response(path, status, value)?;
                let extended = if options.history_extent && ok && pathname(path) == CHANNEL_READ {
                    with_channel_history_extent(&projected, value)?
                } else {
                    projected
                };
                let isolated = if options.channel_isolation && ok { with_channel_isolation(path, &extended, value)? } else { extended };
                let pictured = if options.channel_picture && ok { with_channel_picture(path, &isolated, value)? } else { isolated };
                let browser = if options.channel_browser && ok { with_channel_browser(path, &pictured, value)? } else { pictured };
                let seen = if options.channel_seen_subtasks && ok { with_channel_seen_subtasks(path, &browser, value)? } else { browser };
                let waits = if options.channel_task_waits && ok { with_channel_task_waits(path, &seen, value)? } else { seen };
                let name = pathname(path);
                let attention = if options.channel_attention && ok && (name == CHANNEL_LIST || name == CHANNEL_READ) {
                    with_channel_attention(path, &waits, value)?
                } else {
                    waits
                };
                if options.group_chat && ok { with_channel_group_chat(path, &attention, value) } else { Ok(attention) }
            }
            SideCodec::ChannelPicture => {
                let projected = channel_response(CHANNEL_COMMAND, status, value)?;
                if !ok {
                    return Ok(projected);
                }
                let isolated = if options.channel_isolation { with_channel_isolation(CHANNEL_COMMAND, &projected, value)? } else { projected };
                let pictured = if options.channel_picture { with_channel_picture(path, &isolated, value)? } else { isolated };
                if options.channel_browser { with_channel_browser(CHANNEL_COMMAND, &pictured, value) } else { Ok(pictured) }
            }
            SideCodec::Mcp => {
                if options.mcp_many_servers && ok && is_mcp_route(path) && pathname(path) != MCP_TEST {
                    return mcp(&D::List(Box::new(D::Fun(mcp_config_fun)), 100), Some(value)).or_else(|e| {
                        // the admin list text, `list(mcpServerConfigWire, 100)` of `admin-wire.ts`
                        if value.as_array().is_some_and(|a| a.len() <= 100) { Err(e) } else { err("Invalid admin list.") }
                    });
                }
                mcp_response(path, status, value)
            }
            SideCodec::Storage => {
                let projected = storage_response(path, status, value)?;
                if options.storage_workflow_files && ok { with_storage_workflow_files(path, &projected, value) } else { Ok(projected) }
            }
            SideCodec::AttachmentPreview => error_envelope(status, value).unwrap_or_else(|| err("Invalid attachment preview response.")),
            SideCodec::Audit => decode_audit_response(status, value),
            SideCodec::Admin(admin) => {
                let name = pathname(path);
                let mut codec: Option<&RouteCodec> = None;
                if options.provider_many_accounts && ok {
                    codec = many_accounts_response(&name);
                }
                if options.provider_account_usage_details && ok && name == "/v1/admin/providers/accounts/usage" {
                    codec = Some(&many().usage_details);
                }
                if codec.is_none() && options.mcp_many_servers && ok {
                    codec = match name.as_str() {
                        "/v1/admin/mcp-servers/sign-ins" => Some(&many().sign_ins),
                        "/v1/admin/mcp-servers/sign-out" => Some(&many().sign_out),
                        _ => None,
                    };
                }
                if codec.is_none() && options.routine_results_whatsapp && ok {
                    codec = results_response(&name);
                }
                let projected = codec.unwrap_or(admin).decode_response(status, value)?;
                if options.agent_task_ui_blocks && ok && name == "/v1/agent-tasks/read" {
                    with_conversation_ui_blocks(&projected, value)
                } else {
                    Ok(projected)
                }
            }
        }
    }
}
