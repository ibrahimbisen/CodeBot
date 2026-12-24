//! Two app settings that an agent changes after the owner's card: `set_commit_co_author` (commit-co-author-tool.ts) and
//! `set_browser_profile` (browser-profile-tool.ts). The app's own settings requests do the change.
use super::env::{Res, ToolEnv};
use super::host_env::HostEnv;
use super::request::ToolRequest;
use crate::host::AgentHost;
use crate::texts::{Param, text_with};
use codebot_runtime::tools::{ToolError, tool_failure, tool_result};
use serde_json::{Value, json};

const CODEBOT_COMMIT_TRAILER: &str = "Co-authored-by: CodeBot <codebot@users.noreply.invalid>";
const SETTING_PLACE: &str = "Server settings > Agent defaults > Git commits > Credit CodeBot in commits";
const AGENTS_LIMIT: usize = 100;
const IDENTIFIER_LIMIT: usize = 200;
const BROWSER_PROFILE_NAME_MAX: usize = 60;
const BROWSER_PROFILE_LIMIT: usize = 100;

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn app_failed(message: String) -> ToolError {
    ToolError::Failed(message)
}

fn not_approved(decision: &str, cancelled: &str, declined: &str) -> Option<Value> {
    match decision {
        "accept" | "acceptForSession" => None,
        "cancel" => Some(tool_result(&json!({ "status": "cancelled", "next": cancelled }))),
        _ => Some(tool_result(&json!({ "status": "declined", "next": declined }))),
    }
}

fn requested(env: &HostEnv, params: &Value, sender: &str) -> Res<bool> {
    super::turn::requested_by_person_in(env, sender, text(params, "turnId"), text(params, "threadId"))
}

/// `handleSetCommitCoAuthorTool`.
pub async fn set_commit_co_author(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str) -> Res<Value> {
    let args = params.get("arguments").unwrap_or(&Value::Null);
    let enabled = match args.as_object() {
        Some(object) if object.keys().all(|key| key == "enabled") => match object.get("enabled") {
            Some(Value::Bool(enabled)) => *enabled,
            _ => return Ok(tool_failure("enabled: Invalid input: expected boolean. Correct the arguments and retry.")),
        },
        _ => return Ok(tool_failure("set_commit_co_author takes only: enabled. Correct the arguments and retry.")),
    };
    let host = env.host();
    let overview = super::app::call_local(host, "agent:admin:get-agent-defaults", json!({})).await.map_err(app_failed)?;
    let current = overview.pointer("/defaults/commitCoAuthor").and_then(Value::as_bool).unwrap_or(true);
    if current == enabled {
        return Ok(tool_result(&json!({ "status": "unchanged", "enabled": enabled })));
    }
    if !requested(env, params, sender)? {
        return Ok(tool_failure(&format!(
            "Only a message from the owner of this CodeBot, in your chat or a thread they opened, can change this setting. When a person asked for it, tell them that the owner can change it in {SETTING_PLACE}."
        )));
    }
    let reason = crate::texts::text(if enabled { "status.agent.commitCoAuthorOn" } else { "status.agent.commitCoAuthorOff" });
    let decision = super::cards::owner_approval(env, request, params, sender, &reason).await?;
    if let Some(answer) = not_approved(
        &decision,
        "Nobody answered the card, so the setting did not change.",
        "The user selected Deny, so the setting did not change. Do not ask again for this request.",
    ) {
        return Ok(answer);
    }
    super::app::call_local(host, "agent:admin:update-agent-defaults", json!({ "commitCoAuthor": enabled }))
        .await
        .map_err(app_failed)?;
    let next = if enabled {
        format!("Agents add the trailer to the commits that they make from their next turn. The user can change it in {SETTING_PLACE}.")
    } else {
        format!(
            "Agents no longer add the trailer. Do not add it in this turn either: \"{CODEBOT_COMMIT_TRAILER}\". The commits made before keep it; change them only when the user asks. The user can change it in {SETTING_PLACE}."
        )
    };
    Ok(tool_result(&json!({ "status": "changed", "enabled": enabled, "next": next })))
}

/// `agentBrowserProfile(agent)`.
fn agent_profile(agent: &Value) -> Value {
    if let Some(id) = agent.get("browserProfileId").and_then(Value::as_str) {
        return json!({ "kind": "profile", "profileId": id });
    }
    json!({ "kind": if agent.get("ownBrowserSession") == Some(&Value::Bool(true)) { "agent" } else { "shared" } })
}

/// `#agentBrowserProfile(agent)`: the browser profile of the agent and the names that `set_browser_profile` can use.
pub(super) async fn browser_profile_view(host: &AgentHost, agent: &Value) -> Option<(Value, Vec<Value>)> {
    if !super::app::has(host, "agent:admin:list-browser-profiles") {
        return None;
    }
    let listed = super::app::call_local(host, "agent:admin:list-browser-profiles", json!({})).await.ok()?;
    let profiles = listed.get("profiles").and_then(Value::as_array).cloned().unwrap_or_default();
    let own = agent_profile(agent);
    let view = match text(&own, "kind") {
        "profile" => match profiles.iter().find(|profile| text(profile, "id") == text(&own, "profileId")) {
            Some(profile) => json!({ "kind": "named", "name": text(profile, "name") }),
            None => json!({ "kind": "deleted" }),
        },
        "agent" => json!({ "kind": "own" }),
        _ => json!({ "kind": "shared" }),
    };
    Some((view, profiles.iter().filter_map(|profile| profile.get("name").cloned()).collect()))
}

struct Args {
    ids: Vec<String>,
    profile: String,
    name: Option<String>,
}

fn browser_args(args: &Value) -> Result<Args, String> {
    let retry = " Correct the arguments and retry.";
    let Some(object) = args.as_object() else {
        return Err(format!("Invalid input: expected object.{retry}"));
    };
    if let Some(extra) = object.keys().find(|key| !matches!(key.as_str(), "agentIds" | "profile" | "name")) {
        return Err(format!("Unrecognized key: \"{extra}\". set_browser_profile takes only: agentIds, profile, name.{retry}"));
    }
    let Some(list) = object.get("agentIds").and_then(Value::as_array) else {
        return Err(format!("agentIds: Invalid input: expected array.{retry}"));
    };
    if list.is_empty() || list.len() > AGENTS_LIMIT {
        return Err(format!("agentIds must have 1 to {AGENTS_LIMIT} ids.{retry}"));
    }
    let mut ids: Vec<String> = Vec::new();
    for item in list {
        let id = item.as_str().map(super::schema::js_trim).unwrap_or_default();
        if id.is_empty() || id.encode_utf16().count() > IDENTIFIER_LIMIT {
            return Err(format!("agentIds: each id is an agent id from list_agents.{retry}"));
        }
        if ids.iter().any(|known| known == id) {
            return Err(format!("agentIds: Pass each agent id once.{retry}"));
        }
        ids.push(id.to_string());
    }
    let profile = match object.get("profile").and_then(Value::as_str) {
        Some(profile @ ("shared" | "own" | "named")) => profile.to_string(),
        _ => return Err(format!("profile: Invalid option: expected one of \"shared\"|\"own\"|\"named\".{retry}")),
    };
    let name = match object.get("name") {
        None => None,
        Some(Value::String(name)) => {
            let name = super::schema::js_trim(name);
            if name.is_empty() || name.chars().count() > BROWSER_PROFILE_NAME_MAX {
                return Err(format!("name must have 1 to {BROWSER_PROFILE_NAME_MAX} characters.{retry}"));
            }
            Some(name.to_string())
        }
        Some(_) => return Err(format!("name: Invalid input: expected string.{retry}")),
    };
    Ok(Args { ids, profile, name })
}

/// `handleSetBrowserProfileTool`.
pub async fn set_browser_profile(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str) -> Res<Value> {
    let Args { ids, profile, name } = match browser_args(params.get("arguments").unwrap_or(&Value::Null)) {
        Ok(args) => args,
        Err(message) => return Ok(tool_failure(&message)),
    };
    if (profile == "named") != name.is_some() {
        return Ok(tool_failure("Pass name with profile named, and only then."));
    }
    let host = env.host();
    if !super::app::has(host, "agent:admin:list-browser-profiles") {
        return Ok(tool_failure("This CodeBot has no browser profiles."));
    }
    if !requested(env, params, sender)? {
        let mut can_administer = true;
        for person in super::turn::turn_requesters_in(env, sender, text(params, "turnId"))? {
            can_administer &= env.person_can_administer(&person)?;
        }
        return Ok(tool_failure(if can_administer {
            "Only a person's message, in your CodeBot chat or a thread they opened, can change a browser profile. Tell the user that they can change it in the agent's settings, Advanced, Browser profile."
        } else {
            "A server member who is not an owner or admin sent this request. Only an owner or admin can change a browser profile or its proxy, and a member does not see the Browser profile setting. Tell the user to ask an owner or admin of the server to change it."
        }));
    }
    let agents = env.store_list()?;
    let mut targets: Vec<Value> = Vec::new();
    for id in &ids {
        match agents.iter().find(|agent| text(agent, "id") == id) {
            Some(agent) => targets.push(agent.clone()),
            None => return Ok(tool_failure(&text_with("error.agent.unknown", &[("id", Param::Text(id))]))),
        }
    }
    let listed = super::app::call_local(host, "agent:admin:list-browser-profiles", json!({})).await.map_err(app_failed)?;
    let named: Vec<Value> = listed.get("profiles").and_then(Value::as_array).cloned().unwrap_or_default();
    let existing = name.as_deref().and_then(|wanted| {
        named.iter().find(|profile| text(profile, "name").to_lowercase() == wanted.to_lowercase()).cloned()
    });
    let creating = name.is_some() && existing.is_none();
    if creating && named.len() >= BROWSER_PROFILE_LIMIT {
        return Ok(tool_failure(&text_with("error.backend.browserProfileLimit", &[("limit", Param::Number(BROWSER_PROFILE_LIMIT as f64))])));
    }
    let next = match &existing {
        Some(profile) => json!({ "kind": "profile", "profileId": text(profile, "id") }),
        None if creating => Value::Null,
        None => json!({ "kind": if profile == "own" { "agent" } else { "shared" } }),
    };
    let (moving, staying): (Vec<Value>, Vec<Value>) = targets.into_iter().partition(|agent| creating || agent_profile(agent) != next);
    let unchanged: Vec<Value> =
        staying.iter().map(|agent| json!({ "agentId": text(agent, "id"), "ok": true, "unchanged": true })).collect();
    if moving.is_empty() {
        return Ok(tool_result(&json!({ "status": "unchanged", "results": unchanged })));
    }
    let names = moving.iter().map(|agent| text(agent, "name")).collect::<Vec<_>>().join(", ");
    let reason = match (&existing, creating) {
        (_, true) => text_with(
            "status.agent.browserProfileNew",
            &[("agents", Param::Text(&names)), ("profile", Param::Text(name.as_deref().unwrap_or_default()))],
        ),
        (Some(profile), _) => text_with(
            "status.agent.browserProfileNamed",
            &[("agents", Param::Text(&names)), ("profile", Param::Text(text(profile, "name")))],
        ),
        (None, _) if profile == "own" => text_with("status.agent.browserProfileOwn", &[("agents", Param::Text(&names))]),
        (None, _) => text_with("status.agent.browserProfileShared", &[("agents", Param::Text(&names))]),
    };
    let decision = super::cards::owner_approval(env, request, params, sender, &reason).await?;
    if let Some(answer) = not_approved(
        &decision,
        "Nobody answered the card, so no browser profile changed.",
        "The user selected Deny, so no browser profile changed. Do not change it another way, and do not ask again for this request.",
    ) {
        return Ok(answer);
    }
    let next = if creating {
        let created = super::app::call_local(host, "agent:admin:create-browser-profile", json!(name)).await.map_err(app_failed)?;
        json!({ "kind": "profile", "profileId": text(&created, "id") })
    } else {
        next
    };
    let mut results: Vec<Value> = Vec::new();
    for agent in &moving {
        let id = text(agent, "id");
        let input = json!({ "agentId": id, "profile": next });
        match super::app::call_local(host, "agent:admin:update-browser-profile", input).await {
            Ok(_) => results.push(json!({ "agentId": id, "ok": true })),
            Err(error) => {
                tracing::warn!(agent_id = %id, "An agent in set_browser_profile was not moved.");
                results.push(json!({ "agentId": id, "ok": false, "error": env.redact_mcp(&error) }));
            }
        }
    }
    let moved = results.iter().filter(|result| result["ok"] == true).count();
    let failed = results.len() - moved;
    results.extend(unchanged);
    let mut out = json!({
        "status": "changed",
        "moved": moved,
        "failed": failed,
        "results": results,
        "next": "The moved agents start with no open tabs. A new profile has no sign-ins: the user signs in once in it, and request_takeover can hand them the page.",
    });
    if creating {
        out["created"] = json!(true);
    }
    Ok(tool_result(&out))
}
