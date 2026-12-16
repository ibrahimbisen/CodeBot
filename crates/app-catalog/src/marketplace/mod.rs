//! The agent marketplace (`src/main/agent-marketplace-service.ts`) and its seven app channels
//! (`marketplace-agent-handlers.ts`): the listings of the account service, the publication preview of a local agent,
//! a submission (multipart, with the avatar) and the install of a listing as a new or updated local agent, with its
//! skills and routines (undone when a step fails).
pub mod contract;

use std::collections::HashSet;

use codebot_app_services::{AppServices, AuthRequest, AvatarImage, FormField, ServiceError};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::{Map, Value, json};

use self::contract::{Installation, Submission};
use crate::agent_text::text;
use crate::error::{ChannelError, Outcome};

/// The channels of `IPC_ENDPOINTS.marketplaceAgents`.
pub const METHODS: &[&str] = &[
    "marketplace-agents:list",
    "marketplace-agents:get",
    "marketplace-agents:get-listing",
    "marketplace-agents:list-mine",
    "marketplace-agents:preview",
    "marketplace-agents:submit",
    "marketplace-agents:install",
];

/// The submit request's time limit.
const SUBMIT_TIMEOUT_MS: u64 = 30_000;

fn service_error(error: ServiceError) -> ChannelError {
    ChannelError { message: error.message, reference: error.reference }
}

/// `encodeURIComponent(text)`.
pub fn encode_uri_component(text: &str) -> String {
    const KEEP: &[u8] = b"-_.!~*'()";
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || KEEP.contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `marketplaceAuth.requestAuthorized(path, init, decoder, timeoutMs)` (`localServerChild ? localServerMarketplace :
/// centralAuth`, [`AppServices::marketplace_account`]): a failed request fails with its cause, a refused answer with
/// the decoder's text.
pub async fn authorized(
    services: &AppServices,
    path: &str,
    init: AuthRequest,
    timeout_ms: Option<u64>,
    decode: fn(&Value) -> Result<Value, String>,
) -> Outcome<Value> {
    let account = services.marketplace_account();
    let value = account.request_authorized(path, init, timeout_ms).await.map_err(service_error)?;
    decode(&value).map_err(ChannelError::plain)
}

/// `centralAuth.requestAuthorized(path, init, decoder, timeoutMs)`: as [`authorized`], always with the account itself
/// (the template publications of `AgentTemplateService.auth`).
pub async fn account_authorized(
    services: &AppServices,
    path: &str,
    init: AuthRequest,
    timeout_ms: Option<u64>,
    decode: fn(&Value) -> Result<Value, String>,
) -> Outcome<Value> {
    let value = services.account().request_authorized(path, init, timeout_ms).await.map_err(service_error)?;
    decode(&value).map_err(ChannelError::plain)
}

/// `withAbsoluteAvatar(value)`: `creatorAvatarUrl` (when set) and `avatarUrl` on the account service's address
/// (`marketplaceAuth.resolveApiUrl`).
pub async fn with_absolute_avatar(services: &AppServices, value: Value) -> Outcome<Value> {
    let Value::Object(mut fields) = value else { return Ok(value) };
    let account = services.marketplace_account();
    if let Some(creator) = fields.get("creatorAvatarUrl").and_then(Value::as_str).filter(|url| !url.is_empty()) {
        let resolved = account.resolve_api_url(creator).await.map_err(service_error)?;
        fields.insert("creatorAvatarUrl".to_owned(), json!(resolved));
    }
    let avatar = match fields.get("avatarUrl").and_then(Value::as_str).filter(|url| !url.is_empty()) {
        Some(url) => json!(account.resolve_api_url(url).await.map_err(service_error)?),
        None => Value::Null,
    };
    fields.insert("avatarUrl".to_owned(), avatar);
    Ok(Value::Object(fields))
}

fn refused(key: &str) -> ChannelError {
    ChannelError::plain(text(key))
}

fn field<'v>(value: &'v Value, key: &str) -> Option<&'v Value> {
    value.get(key)
}

/// The fields of `value` that are there, in this order (a missing field is `undefined` and left out).
fn present(value: &Value, keys: &[&str]) -> Map<String, Value> {
    let mut out = Map::new();
    for key in keys {
        if let Some(found) = value.get(*key) {
            out.insert((*key).to_owned(), found.clone());
        }
    }
    out
}

/// `list(query)`.
pub async fn list(services: &AppServices, query: &Map<String, Value>) -> Outcome<Value> {
    let path = format!("/v1/marketplace/agents/?{}", contract::query_params(query));
    let page = authorized(services, &path, AuthRequest::get(), None, contract::decode_page).await?;
    let mut agents = Vec::new();
    for agent in page["agents"].as_array().cloned().unwrap_or_default() {
        agents.push(with_absolute_avatar(services, agent).await?);
    }
    let mut page = page;
    page["agents"] = Value::Array(agents);
    Ok(page)
}

/// `get(listingId)`.
pub async fn get(services: &AppServices, listing_id: &str) -> Outcome<Value> {
    let path = format!("/v1/marketplace/agents/{}", encode_uri_component(listing_id));
    let detail = authorized(services, &path, AuthRequest::get(), None, contract::decode_detail).await?;
    with_absolute_avatar(services, detail).await
}

/// `getListing(agentId)`.
pub async fn get_listing(services: &AppServices, agent_id: &str) -> Outcome<Value> {
    let path = format!("/v1/marketplace/agents/{}/listing", encode_uri_component(agent_id));
    let detail = authorized(services, &path, AuthRequest::get(), None, contract::decode_detail).await?;
    with_absolute_avatar(services, detail).await
}

/// `listMine()`.
pub async fn list_mine(services: &AppServices) -> Outcome<Value> {
    let path = "/v1/marketplace/agents/mine";
    let values = authorized(services, path, AuthRequest::get(), None, contract::decode_submissions).await?;
    let mut submissions = Vec::new();
    for value in values.as_array().cloned().unwrap_or_default() {
        submissions.push(with_absolute_avatar(services, value).await?);
    }
    Ok(Value::Array(submissions))
}

/// `preview(agentId)`: the agent, its publishable skills and its routines with a released schedule.
pub async fn preview(services: &AppServices, agent_id: &str) -> Outcome<Value> {
    let agents = services.agents();
    let listed = agents.list_agents().await.map_err(service_error)?;
    let Some(agent) = listed.into_iter().find(|candidate| field(candidate, "id").and_then(Value::as_str) == Some(agent_id))
    else {
        return Err(refused("error.skill.chooseLocalAgent"));
    };
    let skills = services.skills().list_publishable(agent_id).await.map_err(service_error)?;
    let mut routines = Vec::new();
    for routine in agents.list_routines(agent_id).await.map_err(service_error)? {
        let schedule = routine.pointer("/trigger/schedule");
        if !contract::is_released_schedule(schedule) {
            continue;
        }
        let mut released = present(&routine, &["name", "instruction", "active"]);
        released.insert("schedule".to_owned(), schedule.cloned().unwrap_or(Value::Null));
        routines.push(Value::Object(released));
    }
    let mut preview = Map::new();
    preview.insert("agentId".to_owned(), json!(agent_id));
    preview.extend(present(&agent, &["name", "title", "description", "avatarSeed", "avatarHue", "avatarUrl"]));
    preview.insert("skills".to_owned(), Value::Array(skills));
    preview.insert("routines".to_owned(), Value::Array(routines));
    Ok(Value::Object(preview))
}

/// `toMarketplaceSnapshotWire(preview)`: `{ ...rest, botId: agentId, avatarUrl: null }`.
fn snapshot_wire(preview: &Value) -> Value {
    let mut wire = preview.as_object().cloned().unwrap_or_default();
    let agent_id = wire.shift_remove("agentId").unwrap_or(Value::Null);
    wire.insert("botId".to_owned(), agent_id);
    wire.insert("avatarUrl".to_owned(), Value::Null);
    Value::Object(wire)
}

/// `submit(input)`: the preview as `snapshot`, with the avatar file when the agent has one.
pub async fn submit(services: &AppServices, input: &Submission) -> Outcome<Value> {
    let snapshot = preview(services, &input.agent_id).await?;
    let mut form = Vec::new();
    if let Some(category) = &input.category {
        form.push(FormField::text("category", category.clone()));
    }
    if let Some(show) = input.show_creator_avatar {
        form.push(FormField::text("showCreatorAvatar", show.to_string()));
    }
    form.push(FormField::text("snapshot", crate::js::stringify(&snapshot_wire(&snapshot))));
    if let Some(listing) = &input.listing_id {
        form.push(FormField::text("agentId", listing.clone()));
    }
    if let Some(avatar) = services.agents().resolve_avatar(&input.agent_id).await {
        let path = std::path::PathBuf::from(avatar["path"].as_str().unwrap_or_default());
        let mime = avatar["mimeType"].as_str().unwrap_or_default().to_owned();
        let read = path.clone();
        let bytes = tokio::task::spawn_blocking(move || std::fs::read(&read))
            .await
            .map_err(|error| ChannelError::plain(error.to_string()))?
            .map_err(|error| crate::node_file::io_error(&error, "open", Some(&path), None))?;
        form.push(FormField::file("avatar", bytes, &mime, "avatar"));
    }
    let request = AuthRequest::form("POST", form);
    let submission =
        authorized(services, "/v1/marketplace/agents/", request, Some(SUBMIT_TIMEOUT_MS), contract::decode_submission)
            .await?;
    with_absolute_avatar(services, submission).await
}

/// `localSchedule(schedule)`: an interval starts now.
pub fn local_schedule(schedule: &Value) -> Value {
    let mut local = schedule.clone();
    if schedule.get("kind").and_then(Value::as_str) == Some("interval")
        && let Value::Object(fields) = &mut local
    {
        let now = crate::js::iso_string(crate::js::now_ms()).unwrap_or_default();
        fields.insert("anchorAt".to_owned(), json!(now));
    }
    local
}

fn text_of(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

/// `install(input)`.
pub async fn install(services: &AppServices, input: &Installation) -> Outcome<Value> {
    if !codebot_catalog::agents::valid_timezone(&input.timezone) {
        return Err(refused("error.marketplace.timezoneInvalid"));
    }
    let detail = get_listing(services, &input.listing_id).await?;
    let agents = services.agents();
    let existing = match &input.agent_id {
        Some(agent_id) => {
            let listed = agents.list_agents().await.map_err(service_error)?;
            let found = listed.into_iter().find(|candidate| text_of(candidate, "id") == *agent_id);
            if found.is_none() {
                return Err(refused("error.marketplace.installedAgentMissing"));
            }
            found
        }
        None => None,
    };
    let source = existing.as_ref().and_then(|agent| agent.get("marketplaceSource")).filter(|source| source.is_object());
    if existing.is_some() && source.and_then(|source| source.get("listingId")) != detail.get("id") {
        return Err(refused("error.marketplace.differentListing"));
    }
    if let Some(agent) = &existing
        && source.and_then(|source| source.get("versionId")) == detail.get("versionId")
    {
        return Ok(json!({ "agent": agent }));
    }
    let mut avatar = None;
    if let Some(url) = detail.get("avatarUrl").and_then(Value::as_str).filter(|url| !url.is_empty()) {
        let bytes = services.marketplace_account().download_authorized(url, None).await.map_err(service_error)?;
        let Some(mime_type) = codebot_catalog::agents::image_mime_type(&bytes) else {
            return Err(refused("error.marketplace.marketplaceAvatarInvalid"));
        };
        avatar = Some(AvatarImage { mime_type: mime_type.to_owned(), bytes });
    }
    let profile = Value::Object(present(&detail, &["name", "title", "description", "avatarSeed", "avatarHue"]));
    let mut agent = match &existing {
        Some(agent) => agent.clone(),
        None => agents.create_agent_profile(profile).await.map_err(service_error)?,
    };
    let agent_id = text_of(&agent, "id");
    let mut modified = HashSet::new();
    if existing.is_some() {
        for skill in services.skills().list_installed(&agent_id).await.map_err(service_error)? {
            if skill.get("state").and_then(Value::as_str) == Some("modified") {
                modified.insert(text_of(&skill, "skillId"));
            }
        }
    }
    let mut created = Vec::new();
    // An update of an installed agent can fail after some skills have changed: keep a copy to put back.
    let snapshot = if existing.is_some() { services.skills().snapshot_skills(&agent_id).await.ok() } else { None };
    let outcome = apply_listing(services, input, &detail, existing.as_ref(), &mut agent, &modified, avatar, &mut created).await;
    if let Err(error) = outcome {
        if existing.is_some() {
            let deletes = created.iter().map(|routine_id| {
                let input = json!({ "agentId": agent_id, "routineId": routine_id });
                agents.delete_routine(input, json!({ "recordConversationEvent": false }))
            });
            let _ = futures_join(deletes).await;
            if let Some(token) = &snapshot
                && let Err(restore) = services.skills().restore_skills(&agent_id, token).await
            {
                // Keep the backup: it is the only copy of the old skills.
                tracing::error!(error = %restore.message, backup = %token, "The skills of an agent were not put back after a failed update. The backup is kept.");
                if !std::path::Path::new(token).exists() {
                    return Err(error);
                }
                return Err(ChannelError {
                    message: format!(
                        "{} The old skills could not be put back. A copy of them is in this folder: {token}",
                        error.message
                    ),
                    reference: error.reference,
                });
            }
        } else {
            let _ = agents.delete_agent(&agent_id).await;
        }
        return Err(error);
    }
    if let Some(token) = &snapshot {
        services.skills().discard_skills_snapshot(token).await;
    }
    if existing.is_none() {
        let path = format!("/v1/marketplace/agents/{}/install", encode_uri_component(&text_of(&detail, "id")));
        let request = AuthRequest::json("POST", &json!({ "receiptId": input.receipt_id }));
        let _ = authorized(services, &path, request, None, contract::decode_install_receipt).await;
    }
    Ok(json!({ "agent": agent }))
}

/// Runs the futures at once and waits for all (`Effect.forEach(..., { concurrency: "unbounded" })`).
async fn futures_join<F, T>(futures: impl Iterator<Item = F>) -> Vec<T>
where
    F: std::future::Future<Output = T>,
{
    let mut pending: Vec<std::pin::Pin<Box<F>>> = futures.map(Box::pin).collect();
    let mut results: Vec<Option<T>> = pending.iter().map(|_| None).collect();
    std::future::poll_fn(|context| {
        let mut waiting = false;
        for (index, future) in pending.iter_mut().enumerate() {
            if results[index].is_some() {
                continue;
            }
            match future.as_mut().poll(context) {
                std::task::Poll::Ready(value) => results[index] = Some(value),
                std::task::Poll::Pending => waiting = true,
            }
        }
        if waiting { std::task::Poll::Pending } else { std::task::Poll::Ready(()) }
    })
    .await;
    results.into_iter().flatten().collect()
}

/// The steps of `install` that are undone when one fails: skills, routines, profile, avatar, old skills, the source,
/// the old routines.
#[allow(clippy::too_many_arguments)]
async fn apply_listing(
    services: &AppServices,
    input: &Installation,
    detail: &Value,
    existing: Option<&Value>,
    agent: &mut Value,
    modified: &HashSet<String>,
    avatar: Option<AvatarImage>,
    created: &mut Vec<String>,
) -> Outcome<()> {
    let agents = services.agents();
    let agent_id = text_of(agent, "id");
    let skills = detail.get("skills").and_then(Value::as_array).cloned().unwrap_or_default();
    for skill in &skills {
        let skill_id = text_of(skill, "skillId");
        if modified.contains(&skill_id) {
            continue;
        }
        let version_id = text_of(skill, "versionId");
        services.skills().install_version(&agent_id, &skill_id, &version_id, input.accept_skill_updates.contains(&skill_id)).await.map_err(service_error)?;
    }
    for routine in detail.get("routines").and_then(Value::as_array).cloned().unwrap_or_default() {
        let input = json!({
            "agentId": agent_id,
            "name": routine.get("name").cloned().unwrap_or(Value::Null),
            "instruction": routine.get("instruction").cloned().unwrap_or(Value::Null),
            "active": routine.get("active").cloned().unwrap_or(Value::Null),
            "timezone": input.timezone,
            "schedule": local_schedule(routine.get("schedule").unwrap_or(&Value::Null)),
        });
        let routine = agents.create_routine(input, json!({ "recordConversationEvent": false })).await;
        created.push(text_of(&routine.map_err(service_error)?, "id"));
    }
    if existing.is_some() {
        let mut update = Map::new();
        update.insert("agentId".to_owned(), json!(agent_id));
        update.extend(present(detail, &["name", "title", "description", "avatarSeed", "avatarHue"]));
        *agent = agents.update_agent(Value::Object(update), None, false).await.map_err(service_error)?;
    }
    *agent = agents.set_avatar(&agent_id, avatar).await.map_err(service_error)?;
    let mut next: Vec<String> = Vec::new();
    for skill in &skills {
        let skill_id = text_of(skill, "skillId");
        if !next.contains(&skill_id) {
            next.push(skill_id);
        }
    }
    let source = existing.and_then(|agent| agent.get("marketplaceSource"));
    for skill_id in string_list(source.and_then(|source| source.get("skillIds"))) {
        if !next.contains(&skill_id) && !modified.contains(&skill_id) {
            services.skills().uninstall(&agent_id, &skill_id).await.map_err(service_error)?;
        }
    }
    let marketplace_source = json!({
        "listingId": detail.get("id").cloned().unwrap_or(Value::Null),
        "versionId": detail.get("versionId").cloned().unwrap_or(Value::Null),
        "version": detail.get("version").cloned().unwrap_or(Value::Null),
        "skillIds": next,
        "routineIds": created,
    });
    *agent = agents.set_marketplace_source(&agent_id, marketplace_source).await.map_err(service_error)?;
    for routine_id in string_list(source.and_then(|source| source.get("routineIds"))) {
        let input = json!({ "agentId": agent_id, "routineId": routine_id });
        let _ = agents.delete_routine(input, json!({ "recordConversationEvent": false })).await;
    }
    Ok(())
}

/// Registers the channels of [`METHODS`] (`marketplaceAgentIpcHandlers`).
pub fn register(registry: &mut Registry, services: &AppServices) {
    for method in METHODS {
        let services = services.clone();
        registry.register(method, move |request| {
            let services = services.clone();
            async move { call(&services, &request.method, request.params).await.map_err(RpcError::from) }
        });
    }
}

/// One marketplace agent channel call, as `marketplaceAgentIpcHandlers` answers it. `params`: the renderer's first
/// argument (`Value::Null` when there is none).
pub async fn call(services: &AppServices, method: &str, params: Value) -> Outcome<Value> {
    let payload = if params.is_null() { None } else { Some(&params) };
    match method {
        "marketplace-agents:list" => list(services, &contract::parse_query(payload)?).await,
        "marketplace-agents:get" => get(services, &contract::parse_agent_id(payload)?).await,
        "marketplace-agents:get-listing" => get_listing(services, &contract::parse_agent_id(payload)?).await,
        "marketplace-agents:list-mine" => list_mine(services).await,
        "marketplace-agents:preview" => preview(services, &contract::parse_agent_id(payload)?).await,
        "marketplace-agents:submit" => submit(services, &contract::parse_submission(payload)?).await,
        "marketplace-agents:install" => install(services, &contract::parse_installation(payload)?).await,
        _ => Err(ChannelError::plain(format!("Unknown marketplace agent channel {method}."))),
    }
}
