//! `skills` (`IPC_ENDPOINTS.skills`): the 16 app channels of `src/main/ipc/skill-handlers.ts` with the local skill
//! tools of `src/main/local-skill-tools.ts`, on the [`Skills`] service (`SkillMarketplaceService`).
pub mod contract;
pub mod github;
pub mod service;

use std::path::PathBuf;

use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::{Map, Value, json};

pub use self::service::{Skills, SkillsOptions};
use crate::agent_text::text;
use crate::error::{ChannelError, Outcome};

/// The channels of `IPC_ENDPOINTS.skills`.
pub const METHODS: &[&str] = &[
    "skills:local-list",
    "skills:local-get",
    "skills:local-create",
    "skills:local-revise",
    "skills:local-install",
    "skills:list",
    "skills:get",
    "skills:get-by-slug",
    "skills:list-mine",
    "skills:choose-package",
    "skills:submit",
    "skills:unpublish",
    "skills:list-installed",
    "skills:install",
    "skills:uninstall",
    "skills:set-enabled",
];

/// Registers the channels of [`METHODS`] (`skillIpcHandlers`).
pub fn register(registry: &mut Registry, skills: &Skills) {
    for method in METHODS {
        let skills = skills.clone();
        registry.register(method, move |request| {
            let skills = skills.clone();
            async move { call(&skills, &request.method, request.params).await.map_err(RpcError::from) }
        });
    }
}

fn string_field(input: &Map<String, Value>, key: &str) -> String {
    input.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn integer_field(input: &Map<String, Value>, key: &str) -> Option<i64> {
    input.get(key).and_then(Value::as_f64).map(|number| number as i64)
}

/// `String(version)` of a detail.
fn version_text(detail: &Value) -> String {
    match detail.get("version") {
        Some(Value::Number(number)) => crate::js::stringify(&Value::Number(number.clone())),
        _ => "undefined".to_owned(),
    }
}

/// `keepSkillIdsReadable([skill])`: the id of a skill and its parts stay readable in redacted text.
fn keep_skill_id_readable(skill: &Value) {
    if skill.get("origin").and_then(Value::as_str) == Some("workspace") {
        return;
    }
    let id = skill.get("skillId").and_then(Value::as_str).unwrap_or_default();
    let values: Vec<&str> = std::iter::once(id).chain(id.split(':')).collect();
    codebot_runtime::redaction::register_public_values(values);
}

/// `localSkillTools(skills).create(input)`: saves the folder as a new library skill, then installs it unless the
/// folder is the agent's own managed copy of the skill.
async fn local_create(skills: &Skills, agent_id: &str, source_path: &str) -> Outcome<Value> {
    let skill = skills.library_create(agent_id, source_path).await?;
    let source = codebot_catalog::nodepath::posix_normalize(source_path);
    let slug = skill["slug"].as_str().unwrap_or_default();
    if service::MANAGED_SKILL_FOLDERS.iter().any(|folder| source == format!("{folder}/{slug}")) {
        return Ok(skill);
    }
    let id = skill["id"].as_str().unwrap_or_default();
    let revision = skill["version"].as_i64().unwrap_or(0);
    if let Err(error) = skills.install_local(agent_id, id, revision).await {
        return Err(ChannelError::plain(format!(
            "Skill {id} was saved as revision {}, but installation failed: {} Read it and retry install_local_skill; do not create it again.",
            version_text(&skill),
            error.message,
        )));
    }
    Ok(skill)
}

/// `localSkillTools(skills).revise(input)`: a new revision, installed again when the agent has the skill.
async fn local_revise(skills: &Skills, agent_id: &str, skill_id: &str, expected: i64, source: &str) -> Outcome<Value> {
    let installed = skills.installed_revision(agent_id, skill_id).await?;
    let skill = skills.library_revise(agent_id, skill_id, expected, source).await?;
    if installed.is_none() {
        return Ok(skill);
    }
    let id = skill["id"].as_str().unwrap_or_default();
    let revision = skill["version"].as_i64().unwrap_or(0);
    if let Err(error) = skills.install_local(agent_id, id, revision).await {
        let version = version_text(&skill);
        return Err(ChannelError::plain(format!(
            "Skill {id} was saved as revision {version}, but your installed copy was not replaced: {} Install revision {version} with install_local_skill. Do not revise it again.",
            error.message,
        )));
    }
    Ok(skill)
}

/// `choosePackage`: the open dialog, then `stage(path)` of the chosen file or folder (`null` when nothing was chosen).
async fn choose_package(skills: &Skills) -> Outcome<Value> {
    let options = json!({
        "title": text("dialog.chooseSkill"),
        "properties": ["openFile", "openDirectory"],
        "filters": [{ "name": text("dialog.filter.skillPackages"), "extensions": ["zip"] }],
    });
    let result = skills
        .services()
        .shell()
        .show_open_dialog(options)
        .await
        .map_err(|error| ChannelError { message: error.message, reference: error.reference })?;
    let path = result.get("filePaths").and_then(|paths| paths.get(0)).and_then(Value::as_str).unwrap_or_default();
    if result.get("canceled") == Some(&Value::Bool(true)) || path.is_empty() {
        return Ok(Value::Null);
    }
    skills.stage(path).await
}

/// One skill channel call, as `skillIpcHandlers` answers it. `params`: the renderer's first argument (`Value::Null`
/// when there is none).
pub async fn call(skills: &Skills, method: &str, params: Value) -> Outcome<Value> {
    let payload = if params.is_null() { None } else { Some(&params) };
    // The local channels build `localSkillTools(skills)` first, and that needs the library.
    if method.starts_with("skills:local-") {
        skills.require_library()?;
    }
    match method {
        "skills:local-list" => {
            Ok(skills.library_list().await?.get("skills").cloned().unwrap_or(Value::Array(Vec::new())))
        }
        "skills:local-get" => {
            let input = contract::parse_read_local(payload)?;
            let id = string_field(&input, "skillId");
            let mut detail = skills.library_get(&id, integer_field(&input, "revision")).await?;
            let root = skills.library_root().unwrap_or_default();
            let archive: PathBuf = root
                .join(detail["id"].as_str().unwrap_or_default())
                .join(version_text(&detail))
                .join("bundle.zip");
            if let Some(fields) = detail.as_object_mut() {
                fields.insert("archivePath".to_owned(), json!(archive.display().to_string()));
            }
            Ok(detail)
        }
        "skills:local-create" => {
            let input = contract::parse_create_local(payload)?;
            local_create(skills, &string_field(&input, "agentId"), &string_field(&input, "sourcePath")).await
        }
        "skills:local-revise" => {
            let input = contract::parse_revise_local(payload)?;
            local_revise(
                skills,
                &string_field(&input, "agentId"),
                &string_field(&input, "skillId"),
                integer_field(&input, "expectedRevision").unwrap_or(0),
                &string_field(&input, "sourcePath"),
            )
            .await
        }
        "skills:local-install" => {
            let input = contract::parse_install_local(payload)?;
            let skill = skills
                .install_local(
                    &string_field(&input, "agentId"),
                    &string_field(&input, "skillId"),
                    integer_field(&input, "revision").unwrap_or(0),
                )
                .await?;
            keep_skill_id_readable(&skill);
            Ok(skill)
        }
        "skills:list" => skills.list(&contract::parse_query(payload)?).await,
        "skills:get" => skills.get(&contract::require_skill_id(payload)?).await,
        "skills:get-by-slug" => skills.get_by_slug(&contract::string_payload(payload, "slug")?).await,
        "skills:list-mine" => skills.list_mine().await,
        "skills:choose-package" => choose_package(skills).await,
        "skills:submit" => skills.submit(&contract::parse_submission(payload)?).await,
        "skills:unpublish" => skills.unpublish(&contract::require_skill_id(payload)?).await.map(|()| Value::Null),
        "skills:list-installed" => {
            skills.list_installed(&contract::string_payload(payload, "agentId")?).await.map(Value::Array)
        }
        "skills:install" => skills.install(&contract::parse_installation(payload)?).await,
        "skills:uninstall" => skills.uninstall(&contract::parse_removal(payload)?).await.map(|()| Value::Null),
        "skills:set-enabled" => skills.set_enabled(&contract::parse_enablement(payload)?).await,
        _ => Err(ChannelError::plain(format!("Unknown skill channel {method}."))),
    }
}
