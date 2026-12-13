//! `slashCommands` (`IPC_ENDPOINTS.slashCommands`), owner CLIENT. Electron: `src/main/ipc/slash-command-handlers.ts`.
//!
//! The three requests are scoped: the local branch asks the agent service (`listSlashCommands`,
//! `listResumableSessions`, `resumeAgentSession`; RT-WIRE3), another server answers through its
//! `slash-commands-v1` routes. The event `slash-commands:changed` is sent by the agent service.
//!
//! Known gap: the remote answer of `resume-session` is checked for its shape (`{ task: { id }, importedMessages }`),
//! not with the whole `isAgentTask` (that check is private in `codebot_team::agent_events`; requested in
//! integration-health.md).
//!
//! How to add a channel: `docs/rust-migration/status/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use crate::agent_groups::inputs::{self, Checked, IDENTIFIER, LOCAL_SERVER_ID};
use codebot_app_services::RemoteRequestInit;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::{Map, Value, json};

pub const GROUP: Group = Group {
    name: "slashCommands",
    requests: &["slash-commands:list", "slash-commands:list-sessions", "slash-commands:resume-session"],
    remote: &["slash-commands:list", "slash-commands:list-sessions", "slash-commands:resume-session"],
    events: &["slash-commands:changed"],
    register,
};

/// `SLASH_COMMANDS_CAPABILITY` and `SLASH_COMMANDS_ROUTES`.
pub const CAPABILITY: &str = "slash-commands-v1";
pub const ROUTE_LIST: &str = "/v1/slash-commands/list";
pub const ROUTE_SESSIONS: &str = "/v1/slash-commands/sessions";
pub const ROUTE_RESUME: &str = "/v1/slash-commands/resume";
/// `error.slash.serverUnsupported`.
pub const TEXT_SERVER_UNSUPPORTED: &str = "This server cannot list slash commands. Update the server.";

const LIMIT_COMMANDS: usize = 2_000;
const LIMIT_NAME: usize = 200;
const LIMIT_DESCRIPTION: usize = 2_000;
const LIMIT_ARGUMENT_HINT: usize = 400;
const LIMIT_ALIASES: usize = 16;
const LIMIT_PLUGIN: usize = 200;
const LIMIT_ENGINE_VERSION: usize = 80;
const LIMIT_SESSIONS: usize = 200;
const LIMIT_SESSION_TITLE: usize = 400;
const LIMIT_PATH: usize = 4_096;
const SOURCES: &[&str] = &["builtin", "project", "user", "plugin", "mcp", "host", "unknown"];
const KINDS: &[&str] = &["command", "skill"];
const SCREENS: &[&str] = &["model", "effort", "resume"];
const ORIGINS: &[&str] = &["session", "saved", "none"];

fn register(registry: &mut Registry, context: &Context) {
    // `service.on("slashCommandsChanged", forwardSlashCommandsChanged)` (`src/main/index.ts`).
    let emitter = context.clone();
    context
        .services
        .agent_events()
        .subscribe(move |name, args| {
            if name == "slashCommandsChanged"
                && let Some(change) = args.get(0)
            {
                emitter.emit("slash-commands:changed", change.clone());
            }
        })
        .keep();
    for channel in GROUP.requests {
        let context = context.clone();
        registry.register(channel, move |call| {
            let context = context.clone();
            async move { handle(&context, channel, &call.params).await }
        });
    }
}

fn plain(message: impl Into<String>) -> RpcError {
    RpcError::from(crate::agent_groups::Failure::plain(message))
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn bounded(value: Option<&Value>, max: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| utf16_len(text) <= max)
}

fn nullable_bounded(value: Option<&Value>, max: usize) -> bool {
    matches!(value, Some(Value::Null)) || bounded(value, max)
}

/// `isIdentifier`.
fn identifier(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| !text.is_empty() && utf16_len(text) <= IDENTIFIER)
}

fn one_of(list: &[&str], value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| list.contains(&text))
}

/// `isAgentProviderRef`: a known provider or a foreign id (`/^[a-z][a-z0-9-]{0,63}$/u`).
fn provider_ref(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| {
        codebot_provider_admin::providers::is_agent_provider(text) || {
            let bytes = text.as_bytes();
            !bytes.is_empty()
                && bytes.len() <= 64
                && bytes[0].is_ascii_lowercase()
                && bytes.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        }
    })
}

fn only_keys(object: &Map<String, Value>, allowed: &[&str]) -> bool {
    object.keys().all(|key| allowed.contains(&key.as_str()))
}

/// `parseSlashCommandChatInput`.
pub fn parse_chat_input(value: &Value) -> Checked<Value> {
    let invalid = || "Invalid slash command request.".to_owned();
    let object = value.as_object().ok_or_else(invalid)?;
    if !only_keys(object, &["agentId", "taskId"]) || !identifier(object.get("agentId")) {
        return Err(invalid());
    }
    match object.get("taskId") {
        None => Ok(json!({ "agentId": object["agentId"] })),
        Some(task) if identifier(Some(task)) => Ok(json!({ "agentId": object["agentId"], "taskId": task })),
        Some(_) => Err(invalid()),
    }
}

/// `parseResumeSessionInput`.
pub fn parse_resume_input(value: &Value) -> Checked<Value> {
    let invalid = || "Invalid resume request.".to_owned();
    let object = value.as_object().ok_or_else(invalid)?;
    if !only_keys(object, &["agentId", "sessionId"])
        || !identifier(object.get("agentId"))
        || !identifier(object.get("sessionId"))
    {
        return Err(invalid());
    }
    Ok(json!({ "agentId": object["agentId"], "sessionId": object["sessionId"] }))
}

fn is_entry(value: &Value) -> bool {
    let Some(entry) = value.as_object() else { return false };
    bounded(entry.get("name"), LIMIT_NAME)
        && entry.get("name").and_then(Value::as_str).is_some_and(|name| !name.is_empty())
        && bounded(entry.get("description"), LIMIT_DESCRIPTION)
        && bounded(entry.get("argumentHint"), LIMIT_ARGUMENT_HINT)
        && entry.get("aliases").and_then(Value::as_array).is_some_and(|aliases| {
            aliases.len() <= LIMIT_ALIASES
                && aliases.iter().all(|alias| bounded(Some(alias), LIMIT_NAME) && alias.as_str() != Some(""))
        })
        && one_of(SOURCES, entry.get("source"))
        && nullable_bounded(entry.get("plugin"), LIMIT_PLUGIN)
        && one_of(KINDS, entry.get("kind"))
        && entry.get("terminalOnly").is_some_and(Value::is_boolean)
        && (matches!(entry.get("screen"), Some(Value::Null)) || one_of(SCREENS, entry.get("screen")))
}

/// `isSlashCommandList`.
pub fn is_list(value: &Value) -> bool {
    let Some(list) = value.as_object() else { return false };
    identifier(list.get("agentId"))
        && (matches!(list.get("taskId"), Some(Value::Null)) || identifier(list.get("taskId")))
        && provider_ref(list.get("provider"))
        && one_of(ORIGINS, list.get("origin"))
        && nullable_bounded(list.get("engineVersion"), LIMIT_ENGINE_VERSION)
        && list
            .get("commands")
            .and_then(Value::as_array)
            .is_some_and(|commands| commands.len() <= LIMIT_COMMANDS && commands.iter().all(is_entry))
}

fn is_session(value: &Value) -> bool {
    let Some(session) = value.as_object() else { return false };
    identifier(session.get("sessionId"))
        && bounded(session.get("title"), LIMIT_SESSION_TITLE)
        && nullable_bounded(session.get("firstPrompt"), LIMIT_SESSION_TITLE)
        && bounded(session.get("updatedAt"), 160)
        && nullable_bounded(session.get("createdAt"), 160)
        && nullable_bounded(session.get("gitBranch"), 400)
        && (matches!(session.get("taskId"), Some(Value::Null)) || identifier(session.get("taskId")))
        && session.get("current").is_some_and(Value::is_boolean)
}

/// `isResumableSessionList`.
pub fn is_session_list(value: &Value) -> bool {
    let Some(list) = value.as_object() else { return false };
    identifier(list.get("agentId"))
        && bounded(list.get("folder"), LIMIT_PATH)
        && list
            .get("sessions")
            .and_then(Value::as_array)
            .is_some_and(|sessions| sessions.len() <= LIMIT_SESSIONS && sessions.iter().all(is_session))
}

/// `isResumeSessionResult`, with the task checked for its shape only (see the module doc).
pub fn is_resume_result(value: &Value) -> bool {
    let Some(result) = value.as_object() else { return false };
    result.get("task").is_some_and(|task| task.is_object() && identifier(task.get("id")))
        && result.get("importedMessages").and_then(Value::as_f64).is_some_and(|count| count >= 0.0 && count.fract() == 0.0)
}

fn guarded(value: &Value, label: &str, guard: fn(&Value) -> bool) -> Result<Value, String> {
    if guard(value) { Ok(value.clone()) } else { Err(format!("Invalid {label}.")) }
}

fn decode_list(value: &Value) -> Result<Value, String> {
    guarded(value, "slash command list response", is_list)
}

fn decode_sessions(value: &Value) -> Result<Value, String> {
    guarded(value, "saved chat list response", is_session_list)
}

fn decode_resumed(value: &Value) -> Result<Value, String> {
    guarded(value, "resume response", is_resume_result)
}

async fn remote(
    context: &Context,
    server: &str,
    route: &str,
    decode: codebot_app_services::servers::Decoder,
    input: Value,
) -> Result<Value, RpcError> {
    let servers = context.services.servers();
    if !servers.supports_capability(server, CAPABILITY).await {
        return Err(plain(TEXT_SERVER_UNSUPPORTED));
    }
    let init = RemoteRequestInit::post(json!({ "input": input }));
    servers.request_decoded(server, route, init, decode).await.map_err(RpcError::from)
}

async fn handle(context: &Context, channel: &str, params: &Value) -> Result<Value, RpcError> {
    let agents = context.services.agents();
    match channel {
        "slash-commands:list" => {
            let (server, input) = inputs::agent_request(params, parse_chat_input).map_err(plain)?;
            if server == LOCAL_SERVER_ID {
                return agents.list_slash_commands(input).await.map_err(RpcError::from);
            }
            remote(context, &server, ROUTE_LIST, decode_list, input).await
        }
        "slash-commands:list-sessions" => {
            let (server, agent) = inputs::agent_request(params, inputs::agent_id).map_err(plain)?;
            if server == LOCAL_SERVER_ID {
                return agents.list_resumable_sessions(&agent).await.map_err(RpcError::from);
            }
            remote(context, &server, ROUTE_SESSIONS, decode_sessions, json!({ "agentId": agent })).await
        }
        "slash-commands:resume-session" => {
            let (server, input) = inputs::agent_request(params, parse_resume_input).map_err(plain)?;
            if server == LOCAL_SERVER_ID {
                return agents.resume_agent_session(input).await.map_err(RpcError::from);
            }
            remote(context, &server, ROUTE_RESUME, decode_resumed, input).await
        }
        _ => Err(plain(format!("No handler registered for '{channel}'"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_are_checked_like_the_contract() {
        assert_eq!(parse_chat_input(&json!({"agentId": "a"})).unwrap(), json!({"agentId": "a"}));
        assert_eq!(
            parse_chat_input(&json!({"agentId": "a", "taskId": "t"})).unwrap(),
            json!({"agentId": "a", "taskId": "t"})
        );
        for bad in [json!(null), json!({"agentId": ""}), json!({"agentId": "a", "x": 1}), json!({"agentId": "a", "taskId": 3})] {
            assert_eq!(parse_chat_input(&bad).unwrap_err(), "Invalid slash command request.");
        }
        assert_eq!(
            parse_resume_input(&json!({"agentId": "a", "sessionId": "s"})).unwrap(),
            json!({"agentId": "a", "sessionId": "s"})
        );
        assert_eq!(parse_resume_input(&json!({"agentId": "a"})).unwrap_err(), "Invalid resume request.");
        let list = json!({"agentId": "a", "taskId": null, "provider": "claude", "origin": "session", "engineVersion": null,
            "commands": [{"name": "x", "description": "", "argumentHint": "", "aliases": [], "source": "builtin", "plugin": null,
            "kind": "command", "terminalOnly": false, "screen": null}]});
        assert!(is_list(&list));
        assert!(!is_list(&json!({"agentId": "a"})));
        assert_eq!(decode_list(&json!(1)).unwrap_err(), "Invalid slash command list response.");
    }

    /// Recorded by `crates/providers/tests/ts/record-client-channels.ts`.
    #[test]
    fn parsers_and_checks_match_ts() {
        let cases: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/client-channels.cases.json")).unwrap();
        let outcome = |result: Checked<Value>| match result {
            Ok(value) => json!({ "ok": value }),
            Err(error) => json!({ "error": error }),
        };
        for (group, parse) in [("chat", parse_chat_input as fn(&Value) -> Checked<Value>), ("resume", parse_resume_input)] {
            for case in cases[group].as_array().unwrap() {
                let mut expected = case.clone();
                let input = expected.as_object_mut().unwrap().remove("input").unwrap();
                assert_eq!(outcome(parse(&input)), expected, "{group} {input}");
            }
        }
        for case in cases["lists"].as_array().unwrap() {
            assert_eq!(is_list(&case["value"]), case["valid"] == json!(true), "{}", case["value"]);
        }
        for case in cases["sessionLists"].as_array().unwrap() {
            assert_eq!(is_session_list(&case["value"]), case["valid"] == json!(true), "{}", case["value"]);
        }
    }
}
