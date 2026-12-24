//! Higgsfield (`higgsfield-media.ts`).
use super::higgsfield_catalog::{Plan, catalog_entry};
use super::{
    InputFile, MadeFile, MediaError, MediaRequest, Network, Service, Session, SignIn, connect, credit_count, download,
    extension_of, failed, is_https, media_reason, media_text, read_file, upload,
};
use serde_json::{Map, Value, json};
use std::time::Duration;

const MEDIA_HOST: &str = "d8j0ntlcm91z4.cloudfront.net";
const DOMAIN: &str = "higgsfield.ai";
const POLL_FAILURES: u32 = 3;
const CATALOG_PAGE: u32 = 100;
const CATALOG_PAGES: u32 = 10;
const PRICE_PROMPT: &str = "A picture.";

pub(super) fn failure(reason: Option<String>, answer: &Value) -> MediaError {
    let intent = media_text(&answer["monetization_intent"]).unwrap_or_default();
    let lower = reason.as_deref().unwrap_or_default().to_lowercase();
    let says = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    if intent == "topup" || intent == "auto_refill" || says(&["insufficient", "not enough credits", "out of credits"]) {
        return MediaError::of("error.workflow.higgsfieldNoCredits");
    }
    if intent == "upgrade" || intent == "trial" || says(&["subscription", "upgrade", "plan or higher"]) || (says(&["require"]) && says(&["plan"])) {
        return MediaError::of("error.workflow.higgsfieldNeedsPlan");
    }
    if !answer["upgrade_url"].is_null() || answer["recovery_tool"] == "show_plans_and_credits" {
        return MediaError::of("error.workflow.higgsfieldNoCredits");
    }
    reason.map_or_else(failed, |reason| MediaError::with("error.workflow.higgsfieldFailed", reason))
}

fn is_media(value: &str) -> bool {
    is_https(value)
        && url::Url::parse(value).is_ok_and(|url| {
            url.host_str().is_some_and(|host| host == MEDIA_HOST || host == DOMAIN || host.ends_with(&format!(".{DOMAIN}")))
        })
}

fn first_record(value: &Value) -> Option<&Value> {
    value.as_array()?.iter().find(|item| item.is_object())
}

fn media_type(mime_type: &str) -> &'static str {
    if mime_type.starts_with("video/") {
        "video"
    } else if mime_type.starts_with("audio/") {
        "audio"
    } else {
        "image"
    }
}

async fn upload_media(network: &Network, session: &Session, file: &InputFile, index: usize) -> Result<String, MediaError> {
    let bytes = read_file(&file.path).await?;
    let filename = format!("codebot-input-{}.{}", index + 1, extension_of(&file.mime_type));
    let answer = session.call("media_upload", json!({ "filename": filename, "content_type": file.mime_type })).await?;
    let target = first_record(&answer["uploads"]).ok_or_else(failed)?;
    let url = media_text(&target["upload_url"]).ok_or_else(failed)?;
    let media = media_text(&target["media_id"]).ok_or_else(failed)?.to_owned();
    let method = media_text(&target["method"]).map_or_else(|| "PUT".to_owned(), str::to_uppercase);
    let content_type = media_text(&target["content_type"]).unwrap_or(&file.mime_type).to_owned();
    upload(network, url, &method, vec![("Content-Type".into(), content_type)], bytes, Service::Higgsfield).await?;
    let confirmed = session.call("media_confirm", json!({ "type": media_type(&file.mime_type), "media_id": media })).await?;
    let confirmed = confirmed["results"].as_array().is_some_and(|results| results.iter().any(|result| result["media_id"] == json!(media)));
    if confirmed { Ok(media) } else { Err(failed()) }
}

fn option_value<'a>(specs: &'a Value, name: &str) -> Option<&'a str> {
    specs["options"].as_array()?.iter().find(|option| option["name"] == name)?["value"].as_str()
}

fn chosen_mode<'a>(specs: &'a Value, plan: &Plan) -> Option<&'a str> {
    option_value(specs, "mode").filter(|value| plan.modes.iter().any(|(mode, _)| mode == value))
}

/// The files to send as `(path, role)`, in the order the service gets them.
pub(super) fn request_medias<'a>(plan: &Plan, files: &'a [InputFile], inputs: Option<&[String]>) -> Vec<(&'a str, String)> {
    let takes = |input: &str| inputs.is_none_or(|inputs| inputs.iter().any(|known| known == input));
    let pictures = |role: &str| -> Vec<&'a str> {
        let input = if role == "reference" { "references" } else { "frames" };
        if !takes(input) {
            return Vec::new();
        }
        files.iter().filter(|file| file.role == role).map(|file| file.path.as_str()).collect()
    };
    let mut medias: Vec<(&str, String)> = Vec::new();
    let mut as_frames = if (plan.start || plan.end) && plan.reference_role.is_none() { pictures("reference") } else { Vec::new() };
    let mut shift = || (!as_frames.is_empty()).then(|| as_frames.remove(0));
    let first = if plan.start { pictures("first").first().copied().or_else(&mut shift) } else { None };
    let last = if plan.end { pictures("last").first().copied().or_else(&mut shift) } else { None };
    let last = if plan.end_needs_start && first.is_none() { None } else { last };
    medias.extend(first.map(|path| (path, "start_image".to_owned())));
    medias.extend(last.map(|path| (path, "end_image".to_owned())));
    if let Some(role) = plan.reference_role.as_ref().filter(|_| !(plan.exclusive && !medias.is_empty())) {
        let total = plan.total.map_or(usize::MAX, |total| total.saturating_sub(medias.len()));
        let room = plan.references.min(total);
        medias.extend(pictures("reference").into_iter().take(room).map(|path| (path, role.clone())));
    }
    for (input, clip, audio) in [("videos", &plan.videos, false), ("audios", &plan.audios, true)] {
        let Some((role, max)) = clip else { continue };
        if !takes(input) {
            continue;
        }
        let clips = files.iter().filter(|file| file.role == "file" && (media_type(&file.mime_type) == "audio") == audio);
        medias.extend(clips.take(*max).map(|file| (file.path.as_str(), role.clone())));
    }
    medias
}

fn request_mode<'a>(plan: &'a Plan, roles: &[&str]) -> Option<&'a str> {
    let mode = plan.mode.as_ref()?;
    if roles.iter().any(|role| *role == "start_image" || *role == "end_image") {
        return Some(mode.frames.as_deref().unwrap_or(&mode.text));
    }
    Some(if roles.is_empty() { &mode.text } else { mode.references.as_deref().unwrap_or(&mode.text) })
}

fn choices(video: bool, specs: &Value, plan: &Plan) -> Map<String, Value> {
    let mut sent = Map::new();
    let chosen: Vec<(&str, &str)> = specs["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|option| Some((option["name"].as_str()?, option["value"].as_str()?)))
        .collect();
    let unchosen = plan.defaults.iter().filter(|(name, _)| !chosen.iter().any(|(known, _)| known == name));
    for (name, value) in chosen.iter().copied().chain(unchosen.map(|(name, value)| (name.as_str(), value.as_str()))) {
        if let Some(param) = plan.options.get(name).and_then(|values| values.get(value)) {
            sent.insert(name.to_owned(), param.clone());
        }
    }
    sent.insert("aspect_ratio".into(), specs["aspect"].clone());
    if let Some(resolution) = media_text(&specs["resolution"]) {
        match &plan.resolution {
            Some((param, values)) => {
                let value = values.iter().find(|(shown, _)| shown == resolution).map_or_else(|| resolution.to_lowercase(), |(_, value)| value.clone());
                sent.insert(param.clone(), json!(value));
            }
            None => {
                sent.insert("resolution".into(), json!(resolution.to_lowercase()));
            }
        }
    }
    if video {
        sent.insert("duration".into(), specs["duration"].clone());
    } else if let Some(background) = &plan.background {
        let transparent = specs["transparent"] == true;
        if background.remove_bg {
            if transparent {
                sent.insert("remove_bg".into(), json!(true));
            }
        } else if transparent {
            sent.insert("background".into(), json!("transparent"));
        } else if background.opaque {
            sent.insert("background".into(), json!("opaque"));
        }
    }
    sent
}

fn generation_file(generation: &Value) -> Option<String> {
    let results = if generation["results"].is_object() { Some(&generation["results"]) } else { first_record(&generation["results"]) };
    media_text(&results?["rawUrl"]).filter(|url| is_media(url)).map(str::to_owned)
}

/// The made file's address, an error, or `None` while the service still works.
fn settled(generation: &Value) -> Option<Result<String, MediaError>> {
    match media_text(&generation["status"]).unwrap_or_default().to_lowercase().as_str() {
        "completed" => Some(generation_file(generation).ok_or_else(failed)),
        "nsfw" | "ip_detected" => Some(Err(MediaError::of("error.workflow.higgsfieldBlocked"))),
        "canceled" | "failed" => Some(Err(failure(media_reason(&generation["error"]), &Value::Null))),
        _ => None,
    }
}

fn poll_delay(answer: &Value, video: bool) -> Duration {
    match answer["poll_after_seconds"].as_f64().filter(|seconds| seconds.is_finite()) {
        Some(seconds) => Duration::from_secs_f64(seconds.clamp(1.0, 15.0)),
        None => Duration::from_secs(if video { 6 } else { 3 }),
    }
}

async fn wait_for_file(session: &Session, job: &str, video: bool) -> Result<String, MediaError> {
    let mut failures = 0;
    loop {
        let answer = match session.call("job_status", json!({ "jobId": job, "sync": true })).await {
            Ok(answer) => answer,
            Err(error) => {
                failures += 1;
                if failures >= POLL_FAILURES {
                    return Err(error);
                }
                tokio::time::sleep(Duration::from_secs(if video { 6 } else { 3 })).await;
                continue;
            }
        };
        failures = 0;
        if !answer["generation"].is_object() {
            return Err(failed());
        }
        if let Some(result) = settled(&answer["generation"]) {
            return result;
        }
        tokio::time::sleep(poll_delay(&answer, video)).await;
    }
}

fn tool(video: bool) -> &'static str {
    if video { "generate_video" } else { "generate_image" }
}

pub(super) async fn generate(network: &Network, sign_in: &SignIn, request: &MediaRequest, plan: &Plan) -> Result<MadeFile, MediaError> {
    let video = request.video;
    let session = connect(network, Service::Higgsfield, sign_in).await?;
    let made = async {
        let mode = chosen_mode(&request.specs, plan);
        let inputs = mode.and_then(|mode| plan.modes.iter().find(|(known, _)| known == mode)).map(|(_, inputs)| inputs.as_slice());
        let sent = request_medias(plan, &request.files, inputs);
        let mut uploaded: Vec<(&str, String)> = Vec::new();
        for (path, _) in &sent {
            if !uploaded.iter().any(|(known, _)| known == path) {
                let file = request.files.iter().find(|file| file.path == *path).ok_or_else(failed)?;
                let media = upload_media(network, &session, file, uploaded.len()).await?;
                uploaded.push((path, media));
            }
        }
        let medias: Vec<(String, String)> = sent
            .iter()
            .filter_map(|(path, role)| uploaded.iter().find(|(known, _)| known == path).map(|(_, media)| (media.clone(), role.clone())))
            .collect();
        let mut params = Map::new();
        params.insert("model".into(), json!(request.model));
        params.insert("prompt".into(), json!(request.prompt));
        params.insert("count".into(), json!(1));
        params.insert("use_unlim".into(), json!(false));
        params.extend(choices(video, &request.specs, plan));
        if plan.mode.is_some() {
            let roles: Vec<&str> = medias.iter().map(|(_, role)| role.as_str()).collect();
            params.insert("mode".into(), json!(mode.or_else(|| request_mode(plan, &roles))));
        }
        if !medias.is_empty() {
            let medias: Vec<Value> = medias.iter().map(|(value, role)| json!({ "value": value, "role": role })).collect();
            params.insert("medias".into(), json!(medias));
        }
        let answer = session.call(tool(video), json!({ "params": params })).await?;
        let job = first_record(&answer["results"]).ok_or_else(failed)?;
        let id = media_text(&job["id"]).ok_or_else(failed)?.to_owned();
        if let Some(result) = settled(job) {
            return result;
        }
        let deadline = Duration::from_secs(if video { 20 * 60 } else { 5 * 60 });
        tokio::time::timeout(deadline, wait_for_file(&session, &id, video)).await.map_err(|_| Service::Higgsfield.timed_out())?
    }
    .await;
    session.close().await;
    download(network, &made?, video, Service::Higgsfield, is_media).await
}

pub(super) async fn credits(network: &Network, sign_in: &SignIn) -> Result<Value, MediaError> {
    let session = connect(network, Service::Higgsfield, sign_in).await?;
    let answer = session.call("balance", json!({})).await;
    session.close().await;
    Ok(credit_count(&answer?["credits"]).map_or(Value::Null, |available| json!({ "available": available, "quota": null })))
}

pub(super) async fn list(network: &Network, sign_in: &SignIn) -> Result<Vec<(Value, Plan)>, MediaError> {
    let session = connect(network, Service::Higgsfield, sign_in).await?;
    let answer = async {
        let mut entries: Vec<(Value, Plan)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for kind in ["image", "video"] {
            let mut after: Option<String> = None;
            for _ in 0..CATALOG_PAGES {
                let mut arguments = json!({ "action": "list", "type": kind, "limit": CATALOG_PAGE });
                if let Some(after) = &after {
                    arguments["after"] = json!(after);
                }
                let page = session.call("models_explore", arguments).await?;
                for (model, plan) in page["items"].as_array().into_iter().flatten().filter_map(catalog_entry) {
                    if seen.insert(model["id"].as_str().unwrap_or_default().to_owned()) {
                        entries.push((model, plan));
                    }
                }
                after = (page["has_more"] == true).then(|| media_text(&page["next_page_token"]).map(str::to_owned)).flatten();
                if after.is_none() {
                    break;
                }
            }
        }
        Ok(entries)
    }
    .await;
    session.close().await;
    answer
}

/// The credits one request costs (`get_cost` makes nothing).
pub(super) async fn price(network: &Network, sign_in: &SignIn, video: bool, model: &str, specs: &Value, plan: &Plan) -> Result<Option<f64>, MediaError> {
    let session = connect(network, Service::Higgsfield, sign_in).await?;
    let mut params = Map::new();
    params.insert("model".into(), json!(model));
    params.insert("prompt".into(), json!(PRICE_PROMPT));
    params.insert("count".into(), json!(1));
    params.insert("use_unlim".into(), json!(false));
    params.extend(choices(video, specs, plan));
    if let Some(mode) = &plan.mode {
        params.insert("mode".into(), json!(chosen_mode(specs, plan).unwrap_or(&mode.text)));
    }
    params.insert("get_cost".into(), json!(true));
    let answer = session.call(tool(video), json!({ "params": params })).await;
    session.close().await;
    let answer = answer?;
    let cost = &answer["cost"];
    let credits = if cost["credits_exact"].is_null() { &cost["credits"] } else { &cost["credits_exact"] };
    credits.as_f64().filter(|credits| credits.is_finite() && *credits >= 0.0).map(Some).ok_or_else(failed)
}
