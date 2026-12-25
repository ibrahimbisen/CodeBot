//! The local skill tools (`runLocalSkillTool` of `agent/skill-tools.ts` with `localSkillTools(skills)` of
//! `src/main/local-skill-tools.ts`): `create_skill`, `revise_skill`, `list_local_skills`, `read_local_skill`,
//! `install_local_skill`, `set_skill_enabled`, `uninstall_skill`.
//!
//! The arguments, the answers and the skill event of the chat are the same as the runtime's
//! [`codebot_runtime::tools::skills`] (whose port trait is synchronous). The skill library and the installs are the
//! app's skill service: the tools call the app's `skills:*` requests ([`super::app`]), which do the same work as
//! `localSkillTools(skills)` (`skills:local-create` installs a new skill, `skills:local-revise` installs the new
//! revision again when the agent has the skill). A failure is the redacted message for the model (the caller,
//! [`super::codebot`], words it).
use super::env::{Res, ToolEnv};
use super::host_env::HostEnv;
use codebot_runtime::tools::zod::{Pattern, S};
use codebot_runtime::tools::{ToolError, tool_result};
use serde_json::{Map, Value, json};

const PATH_MAX: usize = 4_096;
const IDENTIFIER_MAX: usize = 128;
const GITHUB_SKILL_ID_MAX_LENGTH: usize = 256;
const SKILL_EVENT_ITEM_TYPE_PREFIX: &str = "skill-event:";
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn is_local_skill_id(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("local-skill-") else { return false };
    rest.chars().count() == 36 && rest.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c) || c == '-')
}

const SKILL_ID_PATTERN: Pattern = Pattern { matches: is_local_skill_id, source: "/^local-skill-[\\da-f-]{36}$/u" };

fn skill_id() -> S {
    S::pattern(SKILL_ID_PATTERN)
}

fn target_agent_id() -> S {
    S::trimmed(1, IDENTIFIER_MAX).opt()
}

fn schema(tool: &str) -> Option<S> {
    Some(match tool {
        "create_skill" => S::strict(vec![("sourcePath", S::bounded(1, PATH_MAX))]),
        "revise_skill" => S::strict(vec![
            ("skillId", skill_id()),
            ("expectedRevision", S::revision()),
            ("sourcePath", S::bounded(1, PATH_MAX)),
        ]),
        "read_local_skill" => S::strict(vec![("skillId", skill_id()), ("revision", S::revision().opt())]),
        "install_local_skill" => {
            S::strict(vec![("agentId", target_agent_id()), ("skillId", skill_id()), ("revision", S::revision())])
        }
        "set_skill_enabled" => S::strict(vec![
            ("agentId", target_agent_id()),
            ("skillId", S::trimmed(1, GITHUB_SKILL_ID_MAX_LENGTH)),
            ("enabled", S::Bool),
        ]),
        "uninstall_skill" => {
            S::strict(vec![("agentId", target_agent_id()), ("skillId", S::trimmed(1, GITHUB_SKILL_ID_MAX_LENGTH))])
        }
        _ => return None,
    })
}

fn parse(tool: &str, args: Option<&Value>) -> Result<Map<String, Value>, String> {
    let Some(schema) = schema(tool) else { return Ok(Map::new()) };
    match schema.safe_parse(args) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Ok(Map::new()),
        Err(issues) => Err(ToolError::Invalid(issues).message()),
    }
}

/// `skillToolSummary`.
fn summary(skill: &Value) -> Map<String, Value> {
    let mut map = Map::new();
    for key in ["id", "slug", "name", "description", "version", "updatedAt"] {
        if let Some(value) = skill.get(key) {
            map.insert(key.into(), value.clone());
        }
    }
    map
}

/// `skillToolDetail`.
fn detail(skill: &Value) -> Map<String, Value> {
    let mut map = summary(skill);
    for key in ["files", "instructions"] {
        if let Some(value) = skill.get(key) {
            map.insert(key.into(), value.clone());
        }
    }
    let example = skill.get("examplePrompt");
    let truthy = match example {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Bool(on)) => *on,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|x| x != 0.0),
        Some(_) => true,
    };
    if truthy && let Some(example) = example {
        map.insert("examplePrompt".into(), example.clone());
    }
    map
}

/// `keepSkillIdsReadable(installed)`: the id of an installed skill and its parts stay readable in redacted text.
fn keep_skill_ids_readable(installed: &[Value]) {
    for skill in installed {
        if skill.get("origin").and_then(Value::as_str) == Some("workspace") {
            continue;
        }
        let id = skill.get("skillId").and_then(Value::as_str).unwrap_or_default();
        codebot_runtime::redaction::register_public_values(std::iter::once(id).chain(id.split(':')));
    }
}

/// One of the app's skill requests.
async fn app(env: &HostEnv, method: &str, payload: Value) -> Result<Value, String> {
    super::app::call(env.host(), method, payload).await
}

/// `#requireAgent(agentId ?? sender).id`.
fn target_agent(env: &HostEnv, requested: Option<&str>, sender: &str) -> Result<String, String> {
    let id = requested.unwrap_or(sender);
    let agents = env.list_agents().map_err(|error| error.message())?;
    if agents.iter().any(|agent| agent.get("id").and_then(Value::as_str) == Some(id)) {
        Ok(id.to_string())
    } else {
        Err(super::agents::unknown_agent_message(id, &agents))
    }
}

/// `skillConversationEventItemType(event)`.
fn event_item_type(action: &str, skill_id: &str, revision: &Value) -> Result<String, String> {
    let valid_revision =
        revision.as_f64().is_some_and(|number| number >= 1.0 && number.fract() == 0.0 && number <= MAX_SAFE_INTEGER);
    let valid_id = !skill_id.is_empty() && codebot_runtime::js_text::utf16_len(skill_id) <= IDENTIFIER_MAX;
    if !valid_id || !valid_revision {
        return Err("A valid skill id and revision are required.".to_string());
    }
    let revision = revision.as_f64().map_or(0, |number| number as i64);
    let value = format!("{SKILL_EVENT_ITEM_TYPE_PREFIX}{action}:{skill_id}:{revision}");
    if codebot_runtime::js_text::utf16_len(&value) > IDENTIFIER_MAX {
        return Err("The skill event item type is too long.".to_string());
    }
    Ok(value)
}

/// `onChanged(event)`: the system message of the change in the chat that runs the turn.
fn changed(env: &HostEnv, params: &Value, sender: &str, action: &str, skill: &Value, id_key: &str, revision_key: &str) -> Result<(), String> {
    let skill_id = skill.get(id_key).and_then(Value::as_str).unwrap_or_default();
    let revision = skill.get(revision_key).cloned().unwrap_or(Value::Null);
    let skill_name = skill.get("name").and_then(Value::as_str).unwrap_or_default();
    let item_type = event_item_type(action, skill_id, &revision)?;
    let thread_id = params.get("threadId").and_then(Value::as_str).unwrap_or_default();
    let execution = env.public_thread_id(sender, thread_id).map_err(|error| error.message())?;
    let turn_id = params.get("turnId").and_then(Value::as_str).unwrap_or_default();
    let event = json!({ "action": action, "skillId": skill_id, "revision": revision, "skillName": skill_name });
    super::cards::post_system_card(
        env,
        sender,
        &execution,
        turn_id,
        &item_type,
        &env.redact_text(skill_name),
        &format!("skill.{action}"),
        event,
    )
    .map_err(|error| error.message())
}

/// `runLocalSkillTool(...)`: the value of the tool, or the message of the failure.
async fn run(env: &HostEnv, params: &Value, sender: &str) -> Result<Value, String> {
    let tool = params.get("tool").and_then(Value::as_str).unwrap_or_default();
    let mut input = parse(tool, params.get("arguments"))?;
    match tool {
        "create_skill" => {
            let mut request = Map::new();
            request.insert("agentId".into(), json!(sender));
            request.extend(input);
            let skill = app(env, "skills:local-create", Value::Object(request)).await?;
            changed(env, params, sender, "created", &skill, "id", "version")?;
            Ok(Value::Object(detail(&skill)))
        }
        "revise_skill" => {
            let mut request = Map::new();
            request.insert("agentId".into(), json!(sender));
            request.extend(input);
            let skill = app(env, "skills:local-revise", Value::Object(request)).await?;
            changed(env, params, sender, "revised", &skill, "id", "version")?;
            Ok(Value::Object(detail(&skill)))
        }
        "read_local_skill" => {
            let skill = app(env, "skills:local-get", Value::Object(input)).await?;
            let mut out = detail(&skill);
            if let Some(path) = skill.get("archivePath") {
                out.insert("archivePath".into(), path.clone());
            }
            Ok(Value::Object(out))
        }
        "install_local_skill" => {
            let target = target_agent(env, input.get("agentId").and_then(Value::as_str), sender)?;
            input.insert("agentId".into(), json!(target));
            let skill = app(env, "skills:local-install", Value::Object(input)).await?;
            changed(env, params, sender, "installed", &skill, "skillId", "installedVersion")?;
            Ok(skill)
        }
        "list_local_skills" => {
            let listing = env.host().services().skills().library_listing().await.map_err(|error| error.to_string())?;
            let rows = |key: &str| listing.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
            let listed: Vec<Value> = rows("skills").iter().map(|skill| Value::Object(summary(skill))).collect();
            let unreadable = rows("unreadable");
            Ok(if unreadable.is_empty() { Value::Array(listed) } else { json!({ "skills": listed, "unreadable": unreadable }) })
        }
        "set_skill_enabled" => {
            let target = target_agent(env, input.get("agentId").and_then(Value::as_str), sender)?;
            input.insert("agentId".into(), json!(target));
            let skill = app(env, "skills:set-enabled", Value::Object(input)).await?;
            keep_skill_ids_readable(std::slice::from_ref(&skill));
            Ok(skill)
        }
        "uninstall_skill" => {
            let target = target_agent(env, input.get("agentId").and_then(Value::as_str), sender)?;
            let skill_id = input.get("skillId").and_then(Value::as_str).unwrap_or_default().to_string();
            let installed = app(env, "skills:list-installed", json!(target)).await?;
            let installed = installed.as_array().cloned().unwrap_or_default();
            keep_skill_ids_readable(&installed);
            let found = installed.iter().any(|skill| {
                skill.get("skillId").and_then(Value::as_str) == Some(skill_id.as_str())
                    && skill.get("origin").and_then(Value::as_str) != Some("workspace")
            });
            if !found {
                return Err("Skill not found.".into());
            }
            app(env, "skills:uninstall", json!({ "agentId": target, "skillId": skill_id })).await?;
            Ok(json!({ "agentId": target, "skillId": skill_id, "removed": true }))
        }
        _ => Err("Unknown local skill tool.".into()),
    }
}

/// A local skill tool: the answer with its text redacted, or the failure (which the caller redacts and words).
pub(super) async fn handle(env: &HostEnv, params: &Value, sender: &str) -> Res<Value> {
    let value = run(env, params, sender).await.map_err(ToolError::Failed)?;
    let mut answer = tool_result(&value);
    if let Some(items) = answer.get_mut("contentItems").and_then(Value::as_array_mut) {
        for item in items {
            let text = item.get("text").and_then(Value::as_str).unwrap_or_default().to_string();
            item["text"] = Value::String(env.redact_text(&text));
        }
    }
    Ok(answer)
}
