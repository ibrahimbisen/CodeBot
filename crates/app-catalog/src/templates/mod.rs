//! Agent templates (`src/main/agent-template-service.ts`) and their app channels (`agent-template-handlers.ts`): the
//! share preview of a local agent, publish and unpublish as a template of the account service, a template by its
//! link id, and the install of a template as a new local agent (skills, local skills, routines, avatar; undone when a
//! step fails). The shell answers `agent-templates:take-pending-link` (its deep link slot) and sends
//! `agent-templates:open-link`.
pub mod contract;

use std::path::{Path, PathBuf};

use codebot_app_services::{AppServices, AuthRequest, AvatarImage, FormField, ServiceError};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::{Map, Value, json};

use self::contract::{Installation, Publication};
use crate::agent_text::text;
use crate::error::{ChannelError, Outcome};
use crate::marketplace::{account_authorized, authorized, encode_uri_component, local_schedule};

/// The request channels of `IPC_ENDPOINTS.agentTemplates` that the core answers (`agent-templates:take-pending-link`
/// and the event `agent-templates:open-link` are the shell's).
pub const METHODS: &[&str] = &[
    "agent-templates:preview",
    "agent-templates:publish",
    "agent-templates:unpublish",
    "agent-templates:get",
    "agent-templates:install",
];

/// `SKILL_STAGING`.
const SKILL_STAGING: &str = ".codebot/template-skills";
/// `MANAGED_SKILL_SLUGS`.
const MANAGED_SKILL_SLUGS: &[&str] = &["codebot-site-hosting", "codebot-skill-creator", "codebot-data"];
/// The publish request's time limit.
const PUBLISH_TIMEOUT_MS: u64 = 30_000;

fn service_error(error: ServiceError) -> ChannelError {
    ChannelError { message: error.message, reference: error.reference }
}

fn refused(key: &str) -> ChannelError {
    ChannelError::plain(text(key))
}

fn text_of(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// `requireAgent(agentId)`.
async fn require_agent(services: &AppServices, agent_id: &str) -> Outcome<Value> {
    let agents = services.agents().list_agents().await.map_err(service_error)?;
    agents
        .into_iter()
        .find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id))
        .ok_or_else(|| refused("error.skill.chooseLocalAgent"))
}

/// `profile(agent, skills)`: the snapshot of the agent with its routines that have a released schedule.
async fn profile(services: &AppServices, agent: &Value, skills: Vec<Value>) -> Outcome<Value> {
    let agent_id = text_of(agent, "id");
    let mut routines = Vec::new();
    for routine in services.agents().list_routines(&agent_id).await.map_err(service_error)? {
        let schedule = routine.pointer("/trigger/schedule");
        if crate::marketplace::contract::is_released_schedule(schedule) {
            routines.push(json!({
                "name": routine.get("name").cloned().unwrap_or(Value::Null),
                "instruction": routine.get("instruction").cloned().unwrap_or(Value::Null),
                "active": routine.get("active").cloned().unwrap_or(Value::Null),
                "schedule": schedule.cloned().unwrap_or(Value::Null),
            }));
        }
    }
    let mut value = Map::new();
    for key in ["name", "title", "description", "avatarSeed", "avatarHue"] {
        if let Some(found) = agent.get(key) {
            value.insert(key.to_owned(), found.clone());
        }
    }
    value.insert("skills".to_owned(), Value::Array(skills));
    value.insert("routines".to_owned(), Value::Array(routines));
    Ok(contract::to_snapshot(&Value::Object(value)))
}

/// `readAvatar(agentId)`: the avatar file of the agent, or none.
async fn read_avatar(services: &AppServices, agent_id: &str) -> Outcome<Option<AvatarImage>> {
    let Some(avatar) = services.agents().resolve_avatar(agent_id).await else { return Ok(None) };
    let path = PathBuf::from(text_of(&avatar, "path"));
    let mime_type = text_of(&avatar, "mimeType");
    let read = path.clone();
    let bytes = tokio::task::spawn_blocking(move || std::fs::read(&read))
        .await
        .map_err(|error| ChannelError::plain(error.to_string()))?
        .map_err(|error| crate::node_file::io_error(&error, "open", Some(&path), None))?;
    Ok(Some(AvatarImage { mime_type, bytes }))
}

/// `owned(agentId)`: the template of the account that was published from this agent.
async fn owned(services: &AppServices, agent_id: &str) -> Outcome<Option<Value>> {
    let path = "/v1/agent-templates/mine";
    let mine = account_authorized(services, path, AuthRequest::get(), None, contract::decode_owned_list).await?;
    Ok(mine.as_array().into_iter().flatten().find(|template| text_of(template, "sourceAgentId") == agent_id).cloned())
}

/// `publication(owned)`: the share link on the site of the account service (a local development site keeps its own).
async fn publication(services: &AppServices, owned: &Value) -> Outcome<Value> {
    let root = services.account().resolve_api_url("/").await.map_err(service_error)?;
    let api_origin = url::Url::parse(&root).map(|url| url.origin().ascii_serialization()).unwrap_or_default();
    let origin = contract::share_origin(&api_origin);
    let id = text_of(owned, "id");
    Ok(json!({
        "templateId": id,
        "shareUrl": contract::share_url(&id, &origin)?,
        "publishedAt": owned.get("updatedAt").cloned().unwrap_or(Value::Null),
    }))
}

/// `message(error)`: the skill failure's text, or the general one.
fn skills_error(error: &ServiceError) -> String {
    if error.message.is_empty() { "The skills could not be read.".to_owned() } else { error.message.clone() }
}

/// `preview(agentId)`.
pub async fn preview(services: &AppServices, agent_id: &str) -> Outcome<Value> {
    let agent = require_agent(services, agent_id).await?;
    let skills_service = services.skills();
    let (owned, skills, avatar) = tokio::join!(
        owned(services, agent_id),
        skills_service.list_template_skills(agent_id),
        read_avatar(services, agent_id),
    );
    let owned = owned.ok().flatten();
    let (skills, skills_error) = match skills {
        Ok(skills) => (skills, Value::Null),
        Err(error) => (Vec::new(), json!(skills_error(&error))),
    };
    let avatar_image = match avatar.ok().flatten() {
        Some(image) => json!({ "mimeType": image.mime_type, "bytes": crate::bytes::encode(&image.bytes) }),
        None => Value::Null,
    };
    let Value::Object(mut preview) = profile(services, &agent, skills).await? else { return Ok(Value::Null) };
    preview.insert("agentId".to_owned(), json!(agent_id));
    preview.insert("avatarUrl".to_owned(), agent.get("avatarUrl").cloned().unwrap_or(Value::Null));
    preview.insert("avatarImage".to_owned(), avatar_image);
    if let Some(updated) = agent.get("updatedAt") {
        preview.insert("updatedAt".to_owned(), updated.clone());
    }
    let publication = match owned {
        Some(owned) => publication(services, &owned).await?,
        None => Value::Null,
    };
    preview.insert("publication".to_owned(), publication);
    preview.insert("skillsError".to_owned(), skills_error);
    Ok(Value::Object(preview))
}

/// `publish({ agentId, card })`.
pub async fn publish(services: &AppServices, input: &Publication) -> Outcome<Value> {
    let agent = require_agent(services, &input.agent_id).await?;
    let skills = services.skills().list_template_skills(&input.agent_id).await.map_err(service_error)?;
    let snapshot = profile(services, &agent, skills).await?;
    if let Some(problem) = codebot_catalog::agents::snapshot_problem(&snapshot) {
        return Err(ChannelError::plain(contract::problem_text(&problem)));
    }
    if !codebot_catalog::agents::is_template_snapshot(&snapshot) {
        return Err(refused("error.marketplace.cannotPublish"));
    }
    contract::assert_no_secrets(&snapshot)?;
    let mut form = vec![
        FormField::text("snapshot", crate::js::stringify(&snapshot)),
        FormField::text("sourceAgentId", input.agent_id.clone()),
    ];
    if let Some(avatar) = read_avatar(services, &input.agent_id).await? {
        form.push(FormField::file("avatar", avatar.bytes, &avatar.mime_type, "avatar"));
    }
    if let Some(card) = &input.card {
        form.push(FormField::file("card", card.clone(), "image/png", "card.png"));
    }
    let request = AuthRequest::form("POST", form);
    let owned =
        account_authorized(services, "/v1/agent-templates/", request, Some(PUBLISH_TIMEOUT_MS), contract::decode_owned)
            .await?;
    publication(services, &owned).await
}

/// `unpublish(agentId)`: nothing to do when no template came from the agent.
pub async fn unpublish(services: &AppServices, agent_id: &str) -> Outcome<Value> {
    let Some(owned) = owned(services, agent_id).await? else { return Ok(Value::Null) };
    let path = format!("/v1/agent-templates/{}", encode_uri_component(&text_of(&owned, "id")));
    let request = AuthRequest { method: "DELETE".to_owned(), ..AuthRequest::default() };
    account_authorized(services, &path, request, None, contract::decode_deleted).await?;
    Ok(Value::Null)
}

/// `get(templateId)`: the template without the app's own managed skills, its avatar on the account service's address.
pub async fn get(services: &AppServices, template_id: &str) -> Outcome<Value> {
    if !contract::is_template_id(template_id) {
        return Err(refused("error.marketplace.linkInvalid"));
    }
    let path = format!("/v1/agent-templates/{}", encode_uri_component(template_id));
    let detail = authorized(services, &path, AuthRequest::get(), None, contract::decode_detail).await?;
    let Value::Object(mut detail) = detail else { return Ok(Value::Null) };
    let skills: Vec<Value> = detail
        .get("skills")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|skill| {
            skill.get("kind").and_then(Value::as_str) != Some("embedded")
                || !MANAGED_SKILL_SLUGS.contains(&text_of(skill, "slug").as_str())
        })
        .cloned()
        .collect();
    detail.insert("skills".to_owned(), Value::Array(skills));
    let avatar = match detail.get("avatarUrl").and_then(Value::as_str).filter(|url| !url.is_empty()) {
        Some(url) => json!(services.account().resolve_api_url(url).await.map_err(service_error)?),
        None => Value::Null,
    };
    detail.insert("avatarUrl".to_owned(), avatar);
    Ok(Value::Object(detail))
}

/// A local skill of the library that has the slug of an embedded skill of the template.
struct LocalSkill {
    id: String,
    revision: u64,
    same_text: bool,
}

fn catalog_error(error: codebot_catalog::CatalogError) -> ChannelError {
    ChannelError::plain(error.message)
}

/// `new TextDecoder().decode(bytes)`: UTF-8 with replacement characters, without a leading byte order mark.
fn decode_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_prefix('\u{FEFF}').unwrap_or(&text).to_owned()
}

/// `install(input)`.
pub async fn install(services: &AppServices, input: &Installation) -> Outcome<Value> {
    if !codebot_catalog::agents::valid_timezone(&input.timezone) {
        return Err(refused("error.marketplace.timezoneInvalid"));
    }
    let detail = get(services, &input.template_id).await?;
    if detail.get("updatedAt").and_then(Value::as_str) != Some(input.expected_updated_at.as_str()) {
        return Err(refused("error.marketplace.changedSinceOpened"));
    }
    let skills_service = services.skills();
    let local_skills = skills_service.library_list().await.map_err(service_error)?;
    let skills = detail.get("skills").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut existing: Vec<(String, LocalSkill)> = Vec::new();
    for skill in &skills {
        if skill.get("kind").and_then(Value::as_str) != Some("embedded") {
            continue;
        }
        let markdown = text_of(skill, "markdown");
        let slug = codebot_catalog::skills::inspect_skill_markdown(&markdown).map_err(catalog_error)?.slug;
        let Some(current) = local_skills.iter().find(|candidate| text_of(candidate, "slug") == slug) else { continue };
        let id = text_of(current, "id");
        let revision = current.get("version").and_then(Value::as_u64).unwrap_or_default();
        let bundle = skills_service.library_bundle(&id, revision).await.map_err(service_error)?;
        let archive = codebot_catalog::skills::read_skill_archive(&bundle).map_err(catalog_error)?;
        let text = decode_text(archive.files.get("SKILL.md").map_or(&[][..], Vec::as_slice));
        let entry = LocalSkill { id, revision, same_text: text == markdown };
        match existing.iter_mut().find(|(known, _)| *known == slug) {
            Some(slot) => slot.1 = entry,
            None => existing.push((slug, entry)),
        }
    }
    let mut avatar = None;
    if let Some(url) = detail.get("avatarUrl").and_then(Value::as_str).filter(|url| !url.is_empty()) {
        let bytes = services.marketplace_account().download_authorized(url, None).await.map_err(service_error)?;
        let Some(mime_type) = codebot_catalog::agents::image_mime_type(&bytes) else {
            return Err(refused("error.marketplace.avatarInvalid"));
        };
        avatar = Some(AvatarImage { mime_type: mime_type.to_owned(), bytes });
    }
    let mut profile = Map::new();
    profile.insert("name".to_owned(), detail.get("name").cloned().unwrap_or(Value::Null));
    if let Some(title) = detail.get("title").filter(|title| title.as_str().is_some_and(|text| !text.is_empty())) {
        profile.insert("title".to_owned(), title.clone());
    }
    for key in ["description", "avatarSeed", "avatarHue"] {
        profile.insert(key.to_owned(), detail.get(key).cloned().unwrap_or(Value::Null));
    }
    let agents = services.agents();
    let mut agent = agents.create_agent_profile(Value::Object(profile)).await.map_err(service_error)?;
    let mut published: Vec<(String, u64)> = Vec::new();
    let outcome = install_steps(services, input, &detail, &existing, &mut agent, avatar, &mut published).await;
    if let Err(error) = outcome {
        let _ = agents.delete_agent(&text_of(&agent, "id")).await;
        for (id, revision) in published.iter().rev() {
            let _ = skills_service.library_withdraw(id, *revision).await;
        }
        return Err(error);
    }
    Ok(json!({ "agent": agent }))
}

/// The steps of `install` that are undone when one fails.
async fn install_steps(
    services: &AppServices,
    input: &Installation,
    detail: &Value,
    existing: &[(String, LocalSkill)],
    agent: &mut Value,
    avatar: Option<AvatarImage>,
    published: &mut Vec<(String, u64)>,
) -> Outcome<()> {
    let agents = services.agents();
    let skills_service = services.skills();
    let agent_id = text_of(agent, "id");
    for skill in detail.get("skills").and_then(Value::as_array).into_iter().flatten() {
        if skill.get("kind").and_then(Value::as_str) == Some("marketplace") {
            let (skill_id, version_id) = (text_of(skill, "skillId"), text_of(skill, "versionId"));
            skills_service.install_version(&agent_id, &skill_id, &version_id, false).await.map_err(service_error)?;
            continue;
        }
        let markdown = text_of(skill, "markdown");
        let slug = codebot_catalog::skills::inspect_skill_markdown(&markdown).map_err(catalog_error)?.slug;
        let local = existing.iter().find(|(known, _)| *known == slug).map(|(_, local)| local);
        if let Some(local) = local.filter(|local| local.same_text) {
            skills_service.install_local(&agent_id, &local.id, local.revision).await.map_err(service_error)?;
            continue;
        }
        let folder = format!("{SKILL_STAGING}/{}", text_of(skill, "slug"));
        let mut target = PathBuf::from(text_of(agent, "workspacePath"));
        for part in folder.split('/') {
            target.push(part);
        }
        let staged = stage_skill(services, &agent_id, &folder, &target, &markdown, local, published).await;
        let cleanup = target.clone();
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&cleanup)).await;
        staged?;
    }
    for routine in detail.get("routines").and_then(Value::as_array).into_iter().flatten() {
        let routine_input = json!({
            "agentId": agent_id,
            "name": routine.get("name").cloned().unwrap_or(Value::Null),
            "instruction": routine.get("instruction").cloned().unwrap_or(Value::Null),
            "active": routine.get("active").cloned().unwrap_or(Value::Null),
            "timezone": input.timezone,
            "schedule": local_schedule(routine.get("schedule").unwrap_or(&Value::Null)),
        });
        agents.create_routine(routine_input, json!({ "recordConversationEvent": false })).await.map_err(service_error)?;
    }
    if let Some(avatar) = avatar {
        *agent = agents.set_avatar(&agent_id, Some(avatar)).await.map_err(service_error)?;
    }
    Ok(())
}

/// One embedded skill that is new or changed: `SKILL.md` in the agent's staging folder, a new revision of the library
/// (or a new skill), and its install.
async fn stage_skill(
    services: &AppServices,
    agent_id: &str,
    folder: &str,
    target: &Path,
    markdown: &str,
    local: Option<&LocalSkill>,
    published: &mut Vec<(String, u64)>,
) -> Outcome<()> {
    let (directory, file, content) = (target.to_owned(), target.join("SKILL.md"), markdown.to_owned());
    tokio::task::spawn_blocking(move || -> Outcome<()> {
        create_dir_all(&directory)?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        let mut handle = options.open(&file).map_err(|error| crate::node_file::io_error(&error, "open", Some(&file), None))?;
        std::io::Write::write_all(&mut handle, content.as_bytes())
            .map_err(|error| crate::node_file::io_error(&error, "write", None, None))
    })
    .await
    .map_err(|error| ChannelError::plain(error.to_string()))??;
    let skills_service = services.skills();
    let revision = match local {
        Some(local) => skills_service.library_revise(agent_id, &local.id, local.revision, folder).await,
        None => skills_service.library_create(agent_id, folder).await,
    }
    .map_err(service_error)?;
    let (id, version) = (text_of(&revision, "id"), revision.get("version").and_then(Value::as_u64).unwrap_or_default());
    published.push((id.clone(), version));
    skills_service.install_local(agent_id, &id, version).await.map(drop).map_err(service_error)
}

/// `mkdir(path, { recursive: true })` with Node's error for the first folder that fails.
fn create_dir_all(path: &Path) -> Outcome<()> {
    std::fs::create_dir_all(path).map_err(|error| crate::node_file::io_error(&error, "mkdir", Some(path), None))
}

/// Registers the channels of [`METHODS`] (`agentTemplateIpcHandlers`).
pub fn register(registry: &mut Registry, services: &AppServices) {
    for method in METHODS {
        let services = services.clone();
        registry.register(method, move |request| {
            let services = services.clone();
            async move { call(&services, &request.method, request.params).await.map_err(RpcError::from) }
        });
    }
}

/// One agent template channel call, as `agentTemplateIpcHandlers` answers it.
pub async fn call(services: &AppServices, method: &str, params: Value) -> Outcome<Value> {
    use crate::js::IDENTIFIER_LIMIT;
    use crate::marketplace::contract::require_string;
    let payload = if params.is_null() { None } else { Some(&params) };
    match method {
        "agent-templates:preview" => preview(services, &require_string(payload, "agentId", IDENTIFIER_LIMIT)?).await,
        "agent-templates:publish" => publish(services, &contract::parse_publication(payload)?).await,
        "agent-templates:unpublish" => {
            unpublish(services, &require_string(payload, "agentId", IDENTIFIER_LIMIT)?).await
        }
        "agent-templates:get" => get(services, &require_string(payload, "templateId", IDENTIFIER_LIMIT)?).await,
        "agent-templates:install" => install(services, &contract::parse_installation(payload)?).await,
        _ => Err(ChannelError::plain(format!("Unknown agent template channel {method}."))),
    }
}
