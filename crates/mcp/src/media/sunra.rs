//! Sunra (`sunra-media.ts`, `sunra-catalog.ts`).
use super::higgsfield_catalog::{canvas_aspects, catalog_durations, positive_integers, strings, text};
use super::{
    InputFile, MadeFile, MediaError, MediaRequest, Network, Service, Session, SignIn, connect, credit_count, download,
    extension_of, failed, is_https, media_reason, media_text, read_file, upload,
};
use serde_json::{Map, Value, json};
use std::time::Duration;

const MEDIA_HOSTS: [&str; 3] = ["cdn.sunra.ai", "cdn.ponpon.ai", "assets.sunra.ai"];
const PROJECT_NAME: &str = "CodeBot";
const POLL_FAILURES: u32 = 3;
const PRICE_PROMPT: &str = "A picture.";
const UNSET_REFERENCES: u64 = 4;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Plan {
    pub references: usize,
    pub start: bool,
    pub end: bool,
    pub transparent: bool,
}

pub(super) fn fixed_plan(video: bool) -> Plan {
    Plan { references: 16, start: video, end: video, transparent: false }
}

const MAKERS: [(&str, &str); 18] = [
    ("nano-banana", "Google"),
    ("veo-", "Google"),
    ("gemini-", "Google"),
    ("gpt-image", "OpenAI"),
    ("seedream", "ByteDance"),
    ("seedance", "ByteDance"),
    ("flux-", "Black Forest Labs"),
    ("kling-", "Kuaishou"),
    ("wan-", "Alibaba"),
    ("happy-horse", "Alibaba"),
    ("minimax-", "MiniMax"),
    ("grok-", "xAI"),
    ("midjourney", "Midjourney"),
    ("ideogram", "Ideogram"),
    ("krea", "Krea"),
    ("heygen", "HeyGen"),
    ("pika", "Pika"),
    ("veed", "VEED"),
];

/// `sunraCatalogEntry`: the `WorkflowMediaCatalogModel` of one listed model and how to ask for it.
pub(super) fn catalog_entry(item: &Value) -> Option<(Value, Plan)> {
    let id = text(&item["model_id"]);
    let video = match item["type"].as_str() {
        Some("image") => false,
        Some("video") => true,
        _ => return None,
    };
    if id.is_empty() || id.len() > 120 || !id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte)) {
        return None;
    }
    let aspects = canvas_aspects(&item["supported_aspect_ratios"]);
    if aspects.is_empty() {
        return None;
    }
    let capabilities = strings(&item["capabilities"]);
    let has = |name: &str| capabilities.iter().any(|capability| capability == name);
    let edits_video = capabilities.iter().any(|capability| capability.starts_with("video-to-video"));
    if video && edits_video && !has("image-to-video") {
        return None;
    }
    let durations = if video { catalog_durations(positive_integers(&item["supported_durations"])) } else { Vec::new() };
    if video && durations.is_empty() {
        return None;
    }
    let listed: Vec<String> = strings(&item["supported_resolutions"]).into_iter().filter(|value| value.chars().count() <= 16).collect();
    let fallback = text(&item["default_resolution"]).to_owned();
    let resolutions: Vec<String> = if listed.contains(&fallback) {
        std::iter::once(fallback.clone()).chain(listed.iter().filter(|value| **value != fallback).cloned()).take(16).collect()
    } else {
        listed.into_iter().take(16).collect()
    };
    let transparent = !video && has("transparent-background");
    let takes_references = if video { has("reference-images") } else { has("image-editing") };
    let name: String = text(&item["name"]).trim().chars().take(160).collect();
    let maker = MAKERS.iter().find(|(prefix, _)| id.starts_with(prefix)).map_or("Sunra", |(_, maker)| maker);
    let references = if !takes_references {
        0
    } else {
        match item["max_ref_images"].as_f64() {
            Some(count) if count.fract() == 0.0 && count > 0.0 => count as u64,
            Some(_) => 0,
            None => UNSET_REFERENCES,
        }
    };
    let model = json!({
        "id": format!("sunra-{id}"), "provider": "sunra", "providerModel": id,
        "name": if name.is_empty() { id } else { &name }, "maker": maker,
        "kinds": [if video { "video" } else { "image" }],
        "aspects": aspects, "durations": durations, "resolutions": resolutions, "transparent": transparent,
    });
    let plan = Plan { references: references as usize, start: video && has("image-to-video"), end: video && has("end-frame"), transparent };
    Some((model, plan))
}

pub(super) fn failure(reason: Option<String>) -> MediaError {
    let Some(reason) = reason else { return failed() };
    let lower = reason.to_lowercase();
    if ["insufficient balance", "insufficient_balance", "insufficient credits", "insufficient_credits"].iter().any(|known| lower.contains(known)) {
        return MediaError::of("error.workflow.sunraNoCredits");
    }
    if ["subscription", "requires plan", "requires a plan", "require plan", "require a plan"].iter().any(|known| lower.contains(known)) {
        return MediaError::of("error.workflow.sunraNeedsPlan");
    }
    MediaError::with("error.workflow.sunraFailed", reason)
}

async fn selected_team(session: &Session) -> Result<Option<String>, MediaError> {
    let answer = session.call("list_workspaces", json!({})).await?;
    Ok(media_text(&answer["selectedWorkspaceId"]).map(str::to_owned))
}

async fn project(session: &Session, team: Option<&str>) -> Result<String, MediaError> {
    let listed = session.call("list_projects", json!({ "limit": 100 })).await?;
    let found = listed["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|project| project["name"] == PROJECT_NAME)
        .and_then(|project| media_text(&project["project_id"]));
    if let Some(found) = found {
        return Ok(found.to_owned());
    }
    let mut arguments = json!({ "name": PROJECT_NAME });
    if let Some(team) = team {
        let safe: String = team.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
        arguments["workspace_id"] = json!(team);
        arguments["request_id"] = json!(format!("codebot-project-{safe}").chars().take(128).collect::<String>());
    }
    let made = session.call("create_project", arguments).await?;
    media_text(&made["project_id"]).or_else(|| media_text(&made["project"]["project_id"])).map(str::to_owned).ok_or_else(failed)
}

async fn upload_picture(network: &Network, session: &Session, file: &InputFile, index: usize) -> Result<String, MediaError> {
    let bytes = read_file(&file.path).await?;
    let filename = format!("codebot-input-{}.{}", index + 1, extension_of(&file.mime_type));
    let target = session.call("get_upload_url", json!({ "content_type": file.mime_type, "filename": filename })).await?;
    let upload_url = media_text(&target["upload_url"]).filter(|url| is_https(url)).ok_or_else(failed)?;
    let asset_url = media_text(&target["asset_url"]).filter(|url| is_https(url)).ok_or_else(failed)?.to_owned();
    let headers = match target["headers"].as_object() {
        Some(headers) => headers.iter().filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned()))).collect(),
        None => vec![("Content-Type".to_owned(), file.mime_type.clone())],
    };
    let method = media_text(&target["method"]).unwrap_or("PUT");
    upload(network, upload_url, method, headers, bytes, Service::Sunra).await?;
    Ok(asset_url)
}

fn is_media(value: &str) -> bool {
    is_https(value) && url::Url::parse(value).is_ok_and(|url| url.host_str().is_some_and(|host| MEDIA_HOSTS.contains(&host)))
}

async fn wait_for_file(session: &Session, task: &str, video: bool) -> Result<String, MediaError> {
    let poll = Duration::from_secs(if video { 6 } else { 3 });
    let mut failures = 0;
    loop {
        let job = match session.call("get_job", json!({ "task_id": task })).await {
            Ok(job) => job,
            Err(error) => {
                failures += 1;
                if failures >= POLL_FAILURES {
                    return Err(error);
                }
                tokio::time::sleep(poll).await;
                continue;
            }
        };
        failures = 0;
        let status = media_text(&job["task_status"]).or_else(|| media_text(&job["status"])).unwrap_or_default().to_uppercase();
        match status.as_str() {
            "COMPLETED" | "SUCCEEDED" | "SUCCESS" => {
                let first = media_text(&job[if video { "out_video" } else { "out_image" }]);
                return first
                    .into_iter()
                    .chain(job["urls"].as_array().into_iter().flatten().filter_map(media_text))
                    .find(|url| is_media(url))
                    .map(str::to_owned)
                    .ok_or_else(failed);
            }
            "FAILED" | "ERROR" | "CANCELLED" | "CANCELED" => {
                return Err(failure(media_reason(&job["error_hint"]).or_else(|| media_reason(&job["error_reason"]))));
            }
            _ => tokio::time::sleep(poll).await,
        }
    }
}

fn choices(video: bool, specs: &Value, plan: &Plan) -> Map<String, Value> {
    let mut choices = Map::new();
    choices.insert("aspect_ratio".into(), specs["aspect"].clone());
    if media_text(&specs["resolution"]).is_some() {
        choices.insert("resolution".into(), specs["resolution"].clone());
    }
    if video {
        choices.insert("duration".into(), specs["duration"].clone());
    }
    if !video && plan.transparent && specs["transparent"] == true {
        choices.insert("background".into(), json!("transparent"));
    }
    choices
}

pub(super) async fn generate(network: &Network, sign_in: &SignIn, request: &MediaRequest, plan: &Plan) -> Result<MadeFile, MediaError> {
    let video = request.video;
    let of_role = |role: &str| request.files.iter().find(|file| file.role == role);
    let start = plan.start.then(|| of_role("first")).flatten();
    let end = if plan.end && start.is_some() { of_role("last") } else { None };
    let references: Vec<&InputFile> = request.files.iter().filter(|file| file.role == "reference").take(plan.references).collect();
    let files: Vec<&InputFile> = start.into_iter().chain(end).chain(references.iter().copied()).collect();
    let session = connect(network, Service::Sunra, sign_in).await?;
    let made = async {
        let team = selected_team(&session).await?;
        if team.is_some() && !files.is_empty() {
            return Err(MediaError::of("error.workflow.sunraTeamInputs"));
        }
        let project = project(&session, team.as_deref()).await?;
        let mut uploaded: Vec<(&str, String)> = Vec::new();
        for file in &files {
            if !uploaded.iter().any(|(path, _)| *path == file.path) {
                let address = upload_picture(network, &session, file, uploaded.len()).await?;
                uploaded.push((&file.path, address));
            }
        }
        let address = |file: &InputFile| uploaded.iter().find(|(path, _)| *path == file.path).map(|(_, address)| address.clone());
        let mut arguments = Map::new();
        arguments.insert("project_id".into(), json!(project));
        arguments.insert("prompt".into(), json!(request.prompt));
        arguments.insert("model".into(), json!(request.model));
        arguments.extend(choices(video, &request.specs, plan));
        arguments.insert("auto_confirm".into(), json!(true));
        if team.is_none() {
            arguments.insert("request_id".into(), json!(format!("codebot-{}", request_id())));
        }
        let references: Vec<String> = references.iter().filter_map(|file| address(file)).collect();
        if video {
            if let Some(url) = start.and_then(address) {
                arguments.insert("start_image".into(), json!(url));
            }
            if let Some(url) = end.and_then(address) {
                arguments.insert("end_image".into(), json!(url));
            }
            if !references.is_empty() {
                arguments.insert("reference_images".into(), json!(references));
            }
        } else {
            arguments.insert("count".into(), json!(1));
            if !references.is_empty() {
                arguments.insert("image_urls".into(), json!(references));
            }
        }
        let answer = session.call(if video { "create_video" } else { "create_image" }, Value::Object(arguments)).await?;
        let task = media_text(&answer["task_id"]).or_else(|| media_text(&answer["task_ids"][0])).ok_or_else(failed)?.to_owned();
        let deadline = Duration::from_secs(if video { 20 * 60 } else { 5 * 60 });
        tokio::time::timeout(deadline, wait_for_file(&session, &task, video)).await.map_err(|_| Service::Sunra.timed_out())?
    }
    .await;
    session.close().await;
    download(network, &made?, video, Service::Sunra, is_media).await
}

fn request_id() -> String {
    use rand::Rng as _;
    format!("{:032x}", rand::rng().random::<u128>())
}

pub(super) async fn credits(network: &Network, sign_in: &SignIn) -> Result<Value, MediaError> {
    let session = connect(network, Service::Sunra, sign_in).await?;
    let answer = session.call("get_balance", json!({})).await;
    session.close().await;
    let answer = answer?;
    let member = &answer["memberQuota"]["effectiveQuota"];
    if member.is_object() {
        let limit = credit_count(&member["limit"]).filter(|limit| *limit > 0);
        return Ok(credit_count(&member["remaining"]).map_or(Value::Null, |available| json!({ "available": available, "quota": limit })));
    }
    if !answer["memberQuota"].is_null() {
        return Ok(Value::Null);
    }
    let available = credit_count(&answer["availableBalance"]).or_else(|| credit_count(&answer["balance"]["availableBalance"]));
    Ok(available.map_or(Value::Null, |available| json!({ "available": available, "quota": null })))
}

pub(super) async fn list(network: &Network, sign_in: &SignIn) -> Result<Vec<(Value, Plan)>, MediaError> {
    let session = connect(network, Service::Sunra, sign_in).await?;
    let answer = session.call("list_models", json!({})).await;
    session.close().await;
    let answer = answer?;
    let mut seen = std::collections::HashSet::new();
    Ok(answer["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(catalog_entry)
        .filter(|(model, _)| seen.insert(text(&model["id"]).to_owned()))
        .collect())
}

fn quoted(answer: &Value) -> Option<f64> {
    let price = |value: &Value| value.as_f64().filter(|price| price.is_finite() && *price >= 0.0);
    for record in [answer, &answer["cost"], &answer["estimate"]] {
        for name in ["total_credits", "totalCredits", "credits", "estimated_credits", "estimatedCredits", "total"] {
            if let Some(value) = price(&record[name]) {
                return Some(value);
            }
        }
    }
    price(&answer["cost"]).or_else(|| price(&answer["estimate"]))
}

/// The credits one request costs; `None` for a team, where the service gives no price.
pub(super) async fn price(network: &Network, sign_in: &SignIn, video: bool, model: &str, specs: &Value, plan: &Plan) -> Result<Option<f64>, MediaError> {
    let session = connect(network, Service::Sunra, sign_in).await?;
    let answer = async {
        if selected_team(&session).await?.is_some() {
            return Ok(None);
        }
        let mut arguments = Map::new();
        arguments.insert("type".into(), json!(if video { "video" } else { "image" }));
        arguments.insert("model".into(), json!(model));
        arguments.insert("prompt".into(), json!(PRICE_PROMPT));
        arguments.insert("count".into(), json!(1));
        arguments.extend(choices(video, specs, plan));
        let answer = session.call("estimate_cost", Value::Object(arguments)).await?;
        quoted(&answer).map(Some).ok_or_else(failed)
    }
    .await;
    session.close().await;
    answer
}
