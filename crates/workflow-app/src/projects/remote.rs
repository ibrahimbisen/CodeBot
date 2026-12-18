//! The other-server branch of the scoped project channels (`remote(serverId, operation, decoder, input?)` of
//! src/main/ipc/project-handlers.ts): the server must have `projects-v1` (and the capability of the operation, for
//! `setProviderUse`, `addAgent` and `setAgentWorkspace`), then a POST of `{ input }` (or `{}`) to the route of the
//! operation (`PROJECTS_V1_ROUTES`). The answer must pass the guard of the operation (`ipc-projects.ts`).
use super::Parsed;
use crate::contracts::{
    is_additional_folders, is_avatar_color, is_project_runtime, is_project_summary, limits, project_limits,
};
use crate::fail::{Failure, Outcome};
use crate::js::{bounded, identifier};
use crate::text::text;
use codebot_app_services::{Decoder, RemoteRequestInit, RemoteServers};
use serde_json::{Map, Value, json};

/// `PROJECTS_V1_CAPABILITY`.
pub const PROJECTS_V1_CAPABILITY: &str = "projects-v1";
/// `PROJECT_AGENT_PLACEMENT_CAPABILITY`.
pub const PROJECT_AGENT_PLACEMENT_CAPABILITY: &str = "project-agent-placement-v1";
/// `PROJECT_PROVIDER_USE_CAPABILITY`.
pub const PROJECT_PROVIDER_USE_CAPABILITY: &str = "project-provider-use-v1";
/// `PROJECT_SHARING_CAPABILITY`.
pub const PROJECT_SHARING_CAPABILITY: &str = "project-sharing-v1";

/// `INPUT_LIMITS.agentTaskTitle`.
const TASK_TITLE: usize = 120;
/// `INPUT_LIMITS.agentTaskError`.
const TASK_ERROR: usize = 2_000;
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
/// `AVATAR_HUES`.
const AVATAR_HUES: &[f64] = &[0.0, 30.0, 55.0, 100.0, 150.0, 185.0, 215.0, 245.0, 280.0, 320.0];
/// `AGENT_TASK_HOLDS`.
const AGENT_TASK_HOLDS: &[&str] =
    &["task-limit", "agent-restarting", "usage-limit", "server-busy", "agent-busy", "one-turn", "sign-in"];
/// `PROJECT_FOLDER_REFUSALS`.
const FOLDER_REFUSALS: &[&str] = &["protected", "missing", "limit", "contains-main", "main"];
/// `PROJECT_ACTIVITY_STATES`.
const ACTIVITY_STATES: &[&str] = &["idle", "working", "done", "needs-input", "error"];
/// `PROJECT_CHAT_STATES`.
const CHAT_STATES: &[&str] = &["idle", "queued", "running"];
/// `PROJECT_SHARE_LIMITS`: members, chats of one entry, started chats of one member, chats of a page.
const SHARE_MEMBERS: usize = 200;
const SHARE_CHATS_PER_ENTRY: usize = 2_000;
const SHARE_STARTED_PER_MEMBER: usize = 2_000;
const SHARE_CHATS_PAGE: usize = 200;
/// `PROJECT_CHAT_MATCH_KINDS`.
const MATCH_KINDS: &[&str] = &["title", "message"];

/// The route, the decoder and the extra capability of a scoped project channel.
pub fn route(channel: &str) -> Option<(&'static str, Decoder, Option<&'static str>)> {
    Some(match channel {
        "projects:list" => ("/v1/projects/list", decode_summaries, None),
        "projects:get" => ("/v1/projects/get", decode_detail, None),
        "projects:create" => ("/v1/projects/create", decode_detail, None),
        "projects:update" => ("/v1/projects/update", decode_detail, None),
        "projects:set-provider-use" => {
            ("/v1/projects/provider-use", decode_detail, Some(PROJECT_PROVIDER_USE_CAPABILITY))
        }
        "projects:archive" => ("/v1/projects/archive", decode_summary, None),
        "projects:restore" => ("/v1/projects/restore", decode_summary, None),
        "projects:delete" => ("/v1/projects/delete", decode_nothing, None),
        "projects:add-folder" => ("/v1/projects/folders/add", decode_folder_change, None),
        "projects:remove-folder" => ("/v1/projects/folders/remove", decode_folder_change, None),
        "projects:create-agent" => ("/v1/projects/agents/create", decode_detail, None),
        "projects:update-agent" => ("/v1/projects/agents/update", decode_detail, None),
        "projects:add-agent" => ("/v1/projects/agents/add", decode_detail, Some(PROJECT_AGENT_PLACEMENT_CAPABILITY)),
        "projects:set-agent-workspace" => {
            ("/v1/projects/agents/workspace", decode_detail, Some(PROJECT_AGENT_PLACEMENT_CAPABILITY))
        }
        "projects:remove-agent" => ("/v1/projects/agents/remove", decode_detail, None),
        "projects:list-chats" => ("/v1/projects/chats/list", decode_chats_page, None),
        "projects:get-chat" => ("/v1/projects/chats/get", decode_chat, None),
        "projects:search-chats" => ("/v1/projects/chats/search", decode_search_page, None),
        "projects:start-chat" => ("/v1/projects/chats/start", decode_chat, None),
        "projects:set-chat-archived" => ("/v1/projects/chats/archive", decode_chat, None),
        "projects:set-chat-pinned" => ("/v1/projects/chats/pin", decode_chat, None),
        "projects:set-chat-runtime" => ("/v1/projects/chats/runtime", decode_chat, None),
        "projects:list-activity" => ("/v1/projects/activity", decode_activity, None),
        "projects:get-sharing" => ("/v1/projects/sharing/get", decode_sharing, Some(PROJECT_SHARING_CAPABILITY)),
        "projects:set-sharing" => ("/v1/projects/sharing/set", decode_sharing, Some(PROJECT_SHARING_CAPABILITY)),
        "projects:list-share-chats" => {
            ("/v1/projects/sharing/chats", decode_share_chats, Some(PROJECT_SHARING_CAPABILITY))
        }
        "projects:leave" => ("/v1/projects/sharing/leave", decode_nothing, Some(PROJECT_SHARING_CAPABILITY)),
        _ => return None,
    })
}

/// The request body: `{ input }`, or `{}` for the channels without input (`list`, `listActivity`).
pub fn body(parsed: &Parsed) -> Value {
    match parsed {
        Parsed::Nothing => json!({}),
        Parsed::Id(id) => json!({ "input": id }),
        Parsed::Input(input) => json!({ "input": input }),
    }
}

/// The remote branch of a checked scoped project request.
pub async fn call(servers: &dyn RemoteServers, server_id: &str, channel: &str, parsed: &Parsed) -> Outcome<Value> {
    let Some((path, decoder, extra)) = route(channel) else {
        return Err(Failure::text(format!("Unknown project channel {channel}")));
    };
    let too_old = || Failure::text(text("error.project.serverTooOld"));
    if let Some(capability) = extra
        && !servers.supports_capability(server_id, capability).await
    {
        return Err(too_old());
    }
    if !servers.supports_capability(server_id, PROJECTS_V1_CAPABILITY).await {
        return Err(too_old());
    }
    let mut body = body(parsed);
    if matches!(channel, "projects:get-sharing" | "projects:leave")
        && let Parsed::Id(project_id) = parsed
    {
        body = json!({ "input": { "projectId": project_id } });
    }
    if channel == "projects:create"
        && let Some(input) = body.get_mut("input").and_then(Value::as_object_mut)
    {
        input.entry("operationId").or_insert_with(|| json!(uuid::Uuid::new_v4().to_string()));
    }
    servers.request_decoded(server_id, path, RemoteRequestInit::post(body), decoder).await.map_err(Failure::from)
}

// ---- the guards of ipc-projects.ts -----------------------------------------------------------------------------

fn record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

/// `object[key]`, `undefined` as `None`.
fn has<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    object.get(key)
}

fn field<'a>(object: &'a Map<String, Value>, key: &str) -> &'a Value {
    object.get(key).unwrap_or(&Value::Null)
}

/// `isNullableBoundedString(object[key], max)` (`undefined` fails).
fn nullable_bounded(object: &Map<String, Value>, key: &str, max: usize) -> bool {
    has(object, key).is_some_and(|value| value.is_null() || bounded(value, max))
}

/// `object[key] === null || check(object[key])` (`undefined` fails).
fn nullable(object: &Map<String, Value>, key: &str, check: impl Fn(&Value) -> bool) -> bool {
    has(object, key).is_some_and(|value| value.is_null() || check(value))
}

fn one_of(values: &[&str], value: &Value) -> bool {
    value.as_str().is_some_and(|text| values.contains(&text))
}

/// `integerInRange(value, 0, Number.MAX_SAFE_INTEGER)`.
fn count(value: &Value) -> bool {
    value.as_f64().is_some_and(|number| number.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(&number))
}

fn list(value: &Value, max: usize, item: impl Fn(&Value) -> bool) -> bool {
    value.as_array().is_some_and(|items| items.len() <= max && items.iter().all(item))
}

/// `isAvatarSeed`: `^[a-z0-9:-]{1,128}$`.
fn is_avatar_seed(value: &Value) -> bool {
    value.as_str().is_some_and(|seed| {
        (1..=128).contains(&seed.len()) && seed.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b':' || b == b'-')
    })
}

fn is_avatar_hue(value: &Value) -> bool {
    value.as_f64().is_some_and(|hue| AVATAR_HUES.contains(&hue))
}

/// `isProjectSummaryList`.
pub fn is_project_summary_list(value: &Value) -> bool {
    list(value, project_limits::PROJECTS, is_project_summary)
}

/// `isProjectAgent`.
pub fn is_project_agent(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    identifier(field(object, "id"))
        && identifier(field(object, "projectId"))
        && bounded(field(object, "name"), project_limits::AGENT_NAME)
        && bounded(field(object, "role"), project_limits::AGENT_ROLE)
        && bounded(field(object, "instructions"), project_limits::AGENT_INSTRUCTIONS)
        && is_project_runtime(field(object, "runtime"))
        && is_avatar_seed(field(object, "avatarSeed"))
        && nullable(object, "avatarHue", is_avatar_hue)
        && nullable(object, "avatarColor", is_avatar_color)
        && count(field(object, "chatCount"))
}

fn is_folder_state(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    bounded(field(object, "path"), limits::PATH) && field(object, "main").is_boolean() && field(object, "found").is_boolean()
}

/// `isProjectDetail`.
pub fn is_project_detail(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    is_project_summary(field(object, "project"))
        && list(field(object, "agents"), project_limits::AGENTS, is_project_agent)
        && list(field(object, "folders"), project_limits::FOLDERS + 1, is_folder_state)
}

/// `isProjectFolderChange`.
pub fn is_project_folder_change(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    if !bounded(field(object, "path"), limits::PATH) || !is_project_detail(field(object, "detail")) {
        return false;
    }
    match field(object, "outcome").as_str() {
        Some("added") => is_additional_folders(field(object, "replaced")),
        Some("removed") => true,
        Some("covered") => bounded(field(object, "folder"), limits::PATH),
        Some("refused") => one_of(FOLDER_REFUSALS, field(object, "refusal")),
        _ => false,
    }
}

/// `isProjectChat`.
pub fn is_project_chat(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    identifier(field(object, "projectId"))
        && identifier(field(object, "agentId"))
        && identifier(field(object, "taskId"))
        && identifier(field(object, "threadId"))
        && bounded(field(object, "title"), TASK_TITLE)
        && one_of(CHAT_STATES, field(object, "state"))
        && one_of(ACTIVITY_STATES, field(object, "activity"))
        && nullable(object, "hold", |hold| one_of(AGENT_TASK_HOLDS, hold))
        && nullable_bounded(object, "error", TASK_ERROR)
        && count(field(object, "unreadCount"))
        && field(object, "archived").is_boolean()
        && field(object, "pinned").is_boolean()
        && nullable(object, "runtime", is_project_runtime)
        && bounded(field(object, "createdAt"), 160)
        && bounded(field(object, "updatedAt"), 160)
}

/// `isProjectChatsPage`.
pub fn is_project_chats_page(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    list(field(object, "chats"), project_limits::CHATS_PAGE, is_project_chat)
        && nullable_bounded(object, "nextCursor", project_limits::CHAT_CURSOR)
}

fn is_project_chat_match(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    is_project_chat(field(object, "chat"))
        && one_of(MATCH_KINDS, field(object, "kind"))
        && nullable(object, "messageId", identifier)
        && bounded(field(object, "excerpt"), project_limits::SEARCH_EXCERPT)
        && nullable_bounded(object, "createdAt", 160)
}

/// `isProjectChatSearchPage`.
pub fn is_project_chat_search_page(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    list(field(object, "matches"), project_limits::CHATS_PAGE, is_project_chat_match)
        && nullable_bounded(object, "nextCursor", project_limits::CHAT_CURSOR)
}

fn is_project_activity(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    identifier(field(object, "projectId"))
        && one_of(ACTIVITY_STATES, field(object, "state"))
        && ["working", "done", "needsInput", "error"].iter().all(|key| count(field(object, key)))
}

/// `isProjectActivityList`.
pub fn is_project_activity_list(value: &Value) -> bool {
    list(value, project_limits::PROJECTS, is_project_activity)
}

fn is_share_level(value: &Value) -> bool {
    one_of(&["view", "chat", "manage"], value)
}

fn identifiers(value: &Value, max: usize) -> bool {
    list(value, max, identifier)
}

fn is_share_chats(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    match field(object, "all").as_bool() {
        Some(true) => true,
        Some(false) => identifiers(field(object, "main"), project_limits::AGENTS) && identifiers(field(object, "tasks"), SHARE_CHATS_PER_ENTRY),
        None => false,
    }
}

fn is_share_entry(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    is_share_level(field(object, "level")) && is_share_chats(field(object, "chats"))
}

fn is_share_member(value: &Value) -> bool {
    record(value).is_some_and(|object| identifier(field(object, "memberId"))) && is_share_entry(value)
}

fn is_share_started(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    identifier(field(object, "memberId"))
        && identifiers(field(object, "tasks"), SHARE_STARTED_PER_MEMBER)
        && identifiers(field(object, "hidden"), SHARE_STARTED_PER_MEMBER)
}

fn is_share_exposure(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    crate::contracts::is_project_access_level(field(object, "folderLock"))
        && count(field(object, "unlockedAgents"))
        && count(field(object, "autoApproveAgents"))
        && field(object, "needsTrust").is_boolean()
        && field(object, "remoteScreenAllMembers").is_boolean()
        && list(field(object, "otherAccess"), usize::MAX, |other| {
            let Some(other) = record(other) else { return false };
            (field(other, "memberId").is_null() || identifier(field(other, "memberId")))
                && count(field(other, "agents"))
                && is_share_level(field(other, "highest"))
        })
}

/// `isProjectSharing`.
pub fn is_project_sharing(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    identifier(field(object, "projectId"))
        && count(field(object, "revision"))
        && has(object, "damaged").is_none_or(|damaged| damaged == &Value::Bool(true))
        && (field(object, "everyone").is_null() || is_share_entry(field(object, "everyone")))
        && list(field(object, "members"), SHARE_MEMBERS, is_share_member)
        && list(field(object, "started"), usize::MAX, is_share_started)
        && field(object, "trustedFullAccess").is_boolean()
        && is_share_exposure(field(object, "exposure"))
}

fn is_share_chat(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    identifier(field(object, "agentId"))
        && (field(object, "taskId").is_null() || identifier(field(object, "taskId")))
        && bounded(field(object, "title"), 32_000)
        && nullable_bounded(object, "updatedAt", 160)
        && field(object, "archived").is_boolean()
        && one_of(&["user", "agent", "main"], field(object, "origin"))
        && identifiers(field(object, "startedBy"), usize::MAX)
}

/// `isProjectShareChatsPage`.
pub fn is_project_share_chats_page(value: &Value) -> bool {
    let Some(object) = record(value) else { return false };
    list(field(object, "chats"), SHARE_CHATS_PAGE, is_share_chat)
        && nullable_bounded(object, "nextCursor", project_limits::CHAT_CURSOR)
        && count(field(object, "total"))
}

/// `guardedDecoder(guard, label)`: the value when the guard passes, else `Invalid <label>.`.
fn guarded(value: &Value, guard: fn(&Value) -> bool, label: &str) -> Result<Value, String> {
    if guard(value) { Ok(value.clone()) } else { Err(format!("Invalid {label}.")) }
}

fn decode_summary(value: &Value) -> Result<Value, String> {
    guarded(value, is_project_summary, "project response")
}

fn decode_summaries(value: &Value) -> Result<Value, String> {
    guarded(value, is_project_summary_list, "projects response")
}

fn decode_detail(value: &Value) -> Result<Value, String> {
    guarded(value, is_project_detail, "project detail response")
}

fn decode_folder_change(value: &Value) -> Result<Value, String> {
    guarded(value, is_project_folder_change, "project folder response")
}

fn decode_chat(value: &Value) -> Result<Value, String> {
    guarded(value, is_project_chat, "project chat response")
}

fn decode_chats_page(value: &Value) -> Result<Value, String> {
    guarded(value, is_project_chats_page, "project chats response")
}

fn decode_search_page(value: &Value) -> Result<Value, String> {
    guarded(value, is_project_chat_search_page, "project chat search response")
}

fn decode_sharing(value: &Value) -> Result<Value, String> {
    guarded(value, is_project_sharing, "project sharing response")
}

fn decode_share_chats(value: &Value) -> Result<Value, String> {
    guarded(value, is_project_share_chats_page, "project share chats response")
}

fn decode_activity(value: &Value) -> Result<Value, String> {
    guarded(value, is_project_activity_list, "project activity response")
}

/// `decodeNothing`: `undefined` (`null` on the wire).
fn decode_nothing(_value: &Value) -> Result<Value, String> {
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary() -> Value {
        json!({
            "id": "p1", "name": "Alpha", "color": null, "mainFolder": "/w", "additionalFolders": [],
            "accessLevel": "normal", "defaultRuntime": null, "replyRule": null, "instructions": "",
            "agentIds": ["a1"], "ownerId": null, "createdAt": "x", "updatedAt": "x", "archivedAt": null
        })
    }

    fn chat() -> Value {
        json!({
            "projectId": "p1", "agentId": "a1", "taskId": "t1", "threadId": "th1", "title": "Hi", "state": "idle",
            "activity": "done", "hold": null, "error": null, "unreadCount": 2, "archived": false, "pinned": true,
            "runtime": null, "createdAt": "x", "updatedAt": "x"
        })
    }

    #[test]
    fn the_guards_keep_the_contract_rules() {
        let agent = json!({
            "id": "a1", "projectId": "p1", "name": "Ann", "role": "", "instructions": "",
            "runtime": { "provider": "codex", "model": "gpt-5", "reasoningEffort": "high" },
            "avatarSeed": "seed-1", "avatarHue": 30, "avatarColor": null, "chatCount": 0
        });
        let detail = json!({ "project": summary(), "agents": [agent], "folders": [{ "path": "/w", "main": true, "found": true }] });
        assert!(is_project_detail(&detail));
        let mut bad = detail.clone();
        bad["agents"][0]["avatarHue"] = json!(31);
        assert!(!is_project_detail(&bad));
        let mut missing = detail.clone();
        missing["agents"][0].as_object_mut().unwrap().remove("avatarColor");
        assert!(!is_project_detail(&missing));
        assert!(is_project_chat(&chat()));
        let mut no_error = chat();
        no_error.as_object_mut().unwrap().remove("error");
        assert!(!is_project_chat(&no_error));
        let mut fraction = chat();
        fraction["unreadCount"] = json!(1.5);
        assert!(!is_project_chat(&fraction));
        assert!(is_project_chats_page(&json!({ "chats": [chat()], "nextCursor": null })));
        assert!(!is_project_chats_page(&json!({ "chats": [chat()] })));
        let found = json!({ "chat": chat(), "kind": "message", "messageId": "m1", "excerpt": "e", "createdAt": null });
        assert!(is_project_chat_search_page(&json!({ "matches": [found], "nextCursor": "c" })));
        let change = json!({ "outcome": "covered", "path": "/w/a", "folder": "/w", "detail": detail });
        assert!(is_project_folder_change(&change));
        let refused = json!({ "outcome": "refused", "path": "/w/a", "refusal": "nope", "detail": detail });
        assert!(!is_project_folder_change(&refused));
        let activity = json!([{ "projectId": "p1", "state": "idle", "working": 0, "done": 1, "needsInput": 0, "error": 0 }]);
        assert!(is_project_activity_list(&activity));
        assert!(!is_project_activity_list(&json!([{ "projectId": "p1", "state": "idle" }])));
        assert!(is_project_summary_list(&json!([summary()])));
        assert_eq!(decode_nothing(&json!({ "x": 1 })), Ok(Value::Null));
        assert_eq!(decode_summary(&json!(null)), Err("Invalid project response.".to_owned()));
    }

    fn sharing() -> Value {
        json!({
            "projectId": "p1", "revision": 2, "everyone": null,
            "members": [{ "memberId": "m1", "level": "chat", "chats": { "all": false, "main": ["a1"], "tasks": ["t1"] } }],
            "started": [{ "memberId": "m1", "tasks": ["t2"], "hidden": [] }], "trustedFullAccess": false,
            "exposure": {
                "folderLock": "normal", "unlockedAgents": 0, "autoApproveAgents": 0, "needsTrust": false,
                "remoteScreenAllMembers": false, "otherAccess": [{ "memberId": null, "agents": 1, "highest": "view" }]
            }
        })
    }

    #[test]
    fn the_sharing_channels_go_to_the_sharing_routes_with_the_capability() {
        for (channel, path) in [
            ("projects:get-sharing", "/v1/projects/sharing/get"),
            ("projects:set-sharing", "/v1/projects/sharing/set"),
            ("projects:list-share-chats", "/v1/projects/sharing/chats"),
            ("projects:leave", "/v1/projects/sharing/leave"),
        ] {
            let (found, _, extra) = route(channel).unwrap();
            assert_eq!((found, extra), (path, Some(PROJECT_SHARING_CAPABILITY)), "{channel}");
        }
        for channel in super::super::SHARING_METHODS {
            assert!(route(channel).is_some(), "{channel}");
        }
    }

    #[test]
    fn the_sharing_guards_keep_the_contract_rules() {
        assert!(is_project_sharing(&sharing()));
        let mut damaged = sharing();
        damaged["damaged"] = json!(true);
        assert!(is_project_sharing(&damaged));
        damaged["damaged"] = json!(false);
        assert!(!is_project_sharing(&damaged));
        let mut level = sharing();
        level["members"][0]["level"] = json!("admin");
        assert!(!is_project_sharing(&level));
        let mut no_exposure = sharing();
        no_exposure.as_object_mut().unwrap().remove("exposure");
        assert!(!is_project_sharing(&no_exposure));
        assert_eq!(decode_sharing(&json!({})), Err("Invalid project sharing response.".to_owned()));
        let chat = json!({ "agentId": "a1", "taskId": null, "title": "Main", "updatedAt": null, "archived": false, "origin": "main", "startedBy": [] });
        assert!(is_project_share_chats_page(&json!({ "chats": [chat.clone()], "nextCursor": null, "total": 1 })));
        let mut origin = chat;
        origin["origin"] = json!("robot");
        assert!(!is_project_share_chats_page(&json!({ "chats": [origin], "nextCursor": null, "total": 1 })));
        assert_eq!(decode_nothing(&json!(null)), Ok(Value::Null));
    }

    #[test]
    fn the_body_holds_the_input() {
        assert_eq!(body(&Parsed::Nothing), json!({}));
        assert_eq!(body(&Parsed::Id("p1".to_owned())), json!({ "input": "p1" }));
        assert_eq!(body(&Parsed::Input(json!({ "projectId": "p1" }))), json!({ "input": { "projectId": "p1" } }));
        for channel in super::super::METHODS {
            assert!(route(channel).is_some(), "{channel}");
        }
    }
}
