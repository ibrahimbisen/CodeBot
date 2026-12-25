use super::generation::{self, GenerationFailure};
use super::workflow_error::{self, shortened};
use crate::analytics::WORKFLOWS_USAGE_ID;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::images::Kind;
use crate::providers::model_choice;
use crate::texts::{Param, text_with};
use serde_json::{Value, json};
use std::sync::Arc;

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty())
}

fn stopping(host: &AgentHost) -> AgentResult<()> {
    if host.is_stopping() {
        return Err(AgentError::text("error.backend.shuttingDown"));
    }
    Ok(())
}

fn busy(host: &AgentHost) -> AgentResult<()> {
    stopping(host)?;
    if host.providers().profile_clients().busy() {
        return Err(AgentError::text("error.workflow.modelBusy"));
    }
    Ok(())
}

async fn workflow_model(host: &Arc<AgentHost>, input: &Value) -> AgentResult<(String, Value)> {
    let providers = host.providers();
    let provider = match (text_of(input, "provider"), text_of(input, "model")) {
        (Some(provider), _) => provider.to_string(),
        (None, model) => {
            let starting = model_choice::host_starting_choice(host)
                .map_or_else(|| providers.preferred_provider(), |choice| choice.provider);
            if model.is_some() { starting } else { model_choice::host_workflow_provider(host, starting) }
        }
    };
    providers.ensure_provider(&provider).await.map_err(|error| AgentError::new(error.message()))?;
    let models = crate::status::list_models(host);
    let chosen = text_of(input, "model").and_then(|id| {
        models.iter().find(|model| text_of(model, "provider") == Some(provider.as_str()) && text_of(model, "id") == Some(id))
    });
    let model = chosen
        .or_else(|| model_choice::starting_model(&provider, &models, &model_choice::preference(host)))
        .cloned()
        .ok_or_else(|| AgentError::text("error.provider.noModel"))?;
    Ok((provider, model))
}

/// `workflowUsageObserver(usage, provider, model)`: the tokens of a model step count as the usage of the workflows.
fn usage_observer(host: &Arc<AgentHost>, provider: &str, model: &Value) -> impl Fn(&str, &Value) + Send + Sync + 'static {
    let model_id = text_of(model, "id").unwrap_or_default();
    crate::usage_collect::side_session_usage_observer(host, "workflow", WORKFLOWS_USAGE_ID, provider, model_id)
}

/// The text without the secrets of the servers and of the app (`redactText(mcp.redact(text))`).
fn redacted(host: &AgentHost, value: &str) -> String {
    codebot_runtime::redaction::redact_text(&host.redact_mcp(value))
}

fn with_effort(model: &Value, input: &Value) -> Value {
    let mut model = model.clone();
    if let Some(effort) = text_of(input, "effort") {
        model["defaultReasoningEffort"] = json!(effort);
    }
    model
}

pub async fn choose_workflow_model(host: &Arc<AgentHost>, input: &Value) -> AgentResult<Value> {
    stopping(host)?;
    let (provider, model) = workflow_model(host, input).await?;
    let model = with_effort(&model, input);
    Ok(json!({
        "provider": provider,
        "model": model.get("id").cloned().unwrap_or(Value::Null),
        "effort": model.get("defaultReasoningEffort").cloned().unwrap_or(Value::Null),
    }))
}

pub async fn generate_workflow_text(host: &Arc<AgentHost>, input: &Value) -> AgentResult<String> {
    busy(host)?;
    let (provider, model) = workflow_model(host, input).await?;
    busy(host)?;
    let prompt = input.get("prompt").and_then(Value::as_str).unwrap_or_default();
    let images: Vec<String> = input
        .get("images")
        .and_then(Value::as_array)
        .map(|images| images.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let providers = host.providers();
    let client = providers.create_profile_client(&provider, None).map_err(|error| AgentError::new(error.message()))?;
    let run = providers.profile_clients().begin(&provider);
    let model = with_effort(&model, input);
    let observe = usage_observer(host, &provider, &model);
    let schema = input.get("outputSchema").filter(|schema| schema.is_object());
    generation::generate_answer(&client, &model, prompt, &images, schema, &|| run.cancelled(), &observe)
        .await
        .map_err(|failure| {
            let detail = redacted(host, failure.said().unwrap_or(failure.message()));
            tracing::warn!(%provider, error = %detail, "Could not answer a workflow step.");
            match failure {
                GenerationFailure::UsageLimit { .. } => AgentError::text("error.provider.usageLimitReached"),
                failure => AgentError::new(workflow_error::generation_error(&failure, &provider, &|said| redacted(host, said))),
            }
        })
}

/// The item of the file that the provider made (`generatedMediaKind(item) === input.kind` on `item/completed`).
fn made_item(observed: &std::sync::Mutex<Option<Value>>, kind: Kind, method: &str, params: &Value) {
    if method != "item/completed" {
        return;
    }
    let Some(item) = params.get("item").filter(|item| item.is_object()) else { return };
    if crate::images::media_kind(item) == Some(kind) {
        *observed.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(item.clone());
    }
}

/// The picture of Grok with a clear background, as a stored attachment.
async fn clear_background(host: &Arc<AgentHost>, item: &Value) -> Option<String> {
    let (path, result) = (item_text(item, "saved_path").map(str::to_string), item_text(item, "result").map(str::to_string));
    let cleared = tokio::task::spawn_blocking(move || {
        let bytes = match path {
            Some(path) => std::fs::read(path).ok(),
            None => crate::images::decode_generated_image(&result?).ok(),
        }?;
        super::flat_background::clear_flat_background(&bytes)
    });
    let input = crate::mailbox::files::GeneratedInput {
        bytes: Some(cleared.await.ok()??),
        name: Some("generated-image.png".into()),
        mime_type: Some("image/png".into()),
        ..crate::mailbox::files::GeneratedInput::default()
    };
    let stored = host.mailbox().store_generated_attachment(input, crate::mailbox::Io::Spawn).await.ok()?;
    text_of(&stored, "id").map(str::to_string)
}

fn item_text<'a>(item: &'a Value, key: &str) -> Option<&'a str> {
    item.get(key).and_then(Value::as_str).filter(|text| !text.is_empty())
}

/// The picture cut to `width` x `height`: it is scaled to cover the size, then the middle part is kept (PNG bytes).
fn crop_to_size(bytes: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let picture = image::load_from_memory(bytes).map_err(|error| error.to_string())?;
    let sized = picture.resize_to_fill(width, height, image::imageops::FilterType::Lanczos3);
    let mut out = std::io::Cursor::new(Vec::new());
    sized.write_to(&mut out, image::ImageFormat::Png).map_err(|error| error.to_string())?;
    Ok(out.into_inner())
}

/// The workflows' `sizePicture`: the stored picture cut to the size of the step and kept as a new generated picture.
/// The id of the new picture is returned. The first picture stays in the store.
pub async fn size_workflow_picture(host: &Arc<AgentHost>, attachment_id: &str, size: &Value) -> AgentResult<String> {
    const LIMIT: f64 = 8192.0;
    let dimension = |name: &str| size.get(name).and_then(Value::as_f64).filter(|v| v.is_finite() && *v >= 1.0 && *v <= LIMIT);
    let (Some(width), Some(height)) = (dimension("width"), dimension("height")) else {
        return Err(AgentError::text("error.workflow.mediaFailed"));
    };
    let file = crate::mailbox::service::resolve_attachment(host, attachment_id)
        .await?
        .ok_or_else(|| AgentError::text("error.workflow.mediaInputMissing"))?;
    let path = text_of(&file, "path").unwrap_or_default().to_string();
    let (width, height) = (width.round() as u32, height.round() as u32);
    let bytes = tokio::task::spawn_blocking(move || {
        let bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
        crop_to_size(&bytes, width, height)
    })
    .await
    .map_err(|_| AgentError::text("error.workflow.mediaFailed"))?
    .map_err(|_| AgentError::text("error.workflow.mediaFailed"))?;
    let input = crate::mailbox::files::GeneratedInput {
        bytes: Some(bytes),
        name: Some("generated-image.png".into()),
        mime_type: Some("image/png".into()),
        ..crate::mailbox::files::GeneratedInput::default()
    };
    let stored = host
        .mailbox()
        .store_generated_attachment(input, crate::mailbox::Io::Spawn)
        .await
        .map_err(|_| AgentError::text("error.workflow.mediaFailed"))?;
    stored.get("id").and_then(Value::as_str).map(str::to_string).ok_or_else(|| AgentError::text("error.workflow.mediaFailed"))
}

/// `generateWorkflowMedia(...)` for a picture of Codex, or a picture or a video of Grok, on the sign-in of the person
/// (the plan, no API key): a thread with only the media tools of the provider. The file becomes an attachment; the
/// answer is its id. Sunra and Higgsfield make them on their credits; other providers fail with `modelUnavailable`.
pub async fn generate_workflow_media(host: &Arc<AgentHost>, input: &Value) -> AgentResult<String> {
    let provider = text_of(input, "provider").unwrap_or_default().to_string();
    if let Some(service) = codebot_mcp::media::Service::of(&provider) {
        stopping(host)?;
        return crate::service_parts::workflow_media::generate(host, service, input).await;
    }
    let kind = text_of(input, "kind").unwrap_or_default();
    let media = match (provider.as_str(), kind) {
        ("codex" | "grok", "image") => Kind::Image,
        ("grok", "video") => Kind::Video,
        _ => return Err(AgentError::text("error.workflow.modelUnavailable")),
    };
    stopping(host)?;
    let mut references: Vec<(String, String)> = Vec::new();
    for image in input.get("images").and_then(Value::as_array).into_iter().flatten() {
        let role = text_of(image, "role").unwrap_or_default();
        if role == "file" {
            continue;
        }
        let id = text_of(image, "attachmentId").unwrap_or_default();
        let file = crate::mailbox::service::resolve_attachment(host, id)
            .await
            .map_err(|_| AgentError::text("error.workflow.mediaInputMissing"))?
            .ok_or_else(|| AgentError::text("error.workflow.mediaInputMissing"))?;
        if !text_of(&file, "mimeType").is_some_and(|mime| mime.starts_with("image/")) {
            return Err(AgentError::text("error.workflow.mediaInputNotImage"));
        }
        references.push((role.to_string(), text_of(&file, "path").unwrap_or_default().to_string()));
    }
    let prompt = [
        text_of(input, "prompt").unwrap_or_default().to_string(),
        codebot_workflows::graph::media_input_text(&provider, kind, &references, text_of(input, "voice")),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join("\n\n");
    let mut paths: Vec<String> = Vec::new();
    for (_, path) in references {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    busy(host)?;
    let providers = host.providers();
    providers.ensure_provider(&provider).await.map_err(|error| AgentError::new(error.message()))?;
    busy(host)?;
    let model = model_choice::side_model(host, &provider).ok_or_else(|| AgentError::text("error.provider.noModel"))?;
    let account = text_of(input, "account").map(str::to_string);
    if account.as_deref().is_some_and(|account| !providers.has_provider_account(&provider, account)) {
        let name = crate::providers::drivers::provider_name(&provider);
        return Err(AgentError::new(text_with("error.provider.accountNotFound", &[("provider", Param::Text(name))])));
    }
    let client = providers.create_media_client(&provider, account.as_deref()).map_err(|_| AgentError::text("error.workflow.mediaFailed"))?;
    let run = providers.profile_clients().begin(&provider);
    let made = Arc::new(std::sync::Mutex::new(None));
    let seen = Arc::clone(&made);
    let usage = usage_observer(host, &provider, &model);
    let observe = move |method: &str, params: &Value| {
        usage(method, params);
        made_item(&seen, media, method, params);
    };
    let answer = generation::generate_media(&client, &model, &prompt, &paths, &|| run.cancelled(), &observe)
        .await
        .map_err(|failure| {
            let detail = redacted(host, failure.said().unwrap_or(failure.message()));
            tracing::warn!(%provider, error = %detail, "Could not make workflow media.");
            match failure {
                GenerationFailure::UsageLimit { .. } => AgentError::text("error.provider.usageLimitReached"),
                failure => AgentError::new(workflow_error::media_error(&failure, &provider)),
            }
        })?;
    let item = made.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    let not_made = || {
        let said = redacted(host, &answer).split_whitespace().collect::<Vec<_>>().join(" ");
        if said.is_empty() {
            return AgentError::text("error.workflow.mediaFailed");
        }
        AgentError::new(text_with("error.workflow.mediaNotMade", &[("answer", Param::Text(&shortened(&said, 500)))]))
    };
    let Some(item) = item else { return Err(not_made()) };
    if crate::images::usage_limited(&item) {
        return Err(AgentError::text("error.provider.usageLimitReached"));
    }
    if let Some(failure) = crate::images::item_failure(&item).filter(|failure| !failure.is_empty()) {
        return Err(AgentError::new(redacted(host, &failure)));
    }
    if text_of(&item, "status") == Some("failed") {
        return Err(not_made());
    }
    if provider == "grok" && media == Kind::Image && input.pointer("/specs/transparent") == Some(&Value::Bool(true)) {
        match clear_background(host, &item).await {
            Some(id) => return Ok(id),
            None => tracing::warn!("The background of a picture from Grok could not be made clear."),
        }
    }
    let stored = if let Some(path) = item_text(&item, "saved_path") {
        let name = match media {
            Kind::Image => crate::images::generated_image_name(path),
            Kind::Video => crate::images::generated_video_name(path, text_of(input, "prompt")),
        };
        let input = crate::mailbox::files::GeneratedInput {
            source_path: Some(path.to_string()),
            kind: Some(kind.into()),
            name: Some(name),
            ..crate::mailbox::files::GeneratedInput::default()
        };
        host.mailbox().store_generated_attachment(input, crate::mailbox::Io::Spawn).await.ok()
    } else {
        None
    };
    let stored = match (stored, item_text(&item, "result").filter(|_| media == Kind::Image)) {
        (Some(attachment), _) => attachment,
        (None, Some(result)) => {
            let bytes = crate::images::decode_generated_image(result).map_err(|_| AgentError::text("error.workflow.mediaFailed"))?;
            let input = crate::mailbox::files::GeneratedInput {
                bytes: Some(bytes),
                name: Some("generated-image.png".into()),
                mime_type: Some("image/png".into()),
                ..crate::mailbox::files::GeneratedInput::default()
            };
            host.mailbox().store_generated_attachment(input, crate::mailbox::Io::Spawn).await.map_err(|_| AgentError::text("error.workflow.mediaFailed"))?
        }
        (None, None) => return Err(AgentError::text("error.workflow.mediaFailed")),
    };
    stored.get("id").and_then(Value::as_str).map(str::to_string).ok_or_else(|| AgentError::text("error.workflow.mediaFailed"))
}

#[cfg(test)]
mod size_tests {
    use super::crop_to_size;

    #[test]
    fn a_picture_is_cut_to_the_size() {
        let source = image::RgbaImage::from_pixel(40, 20, image::Rgba([10, 20, 30, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(source).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let out = crop_to_size(png.get_ref(), 10, 10).unwrap();
        let back = image::load_from_memory(&out).unwrap();
        assert_eq!((back.width(), back.height()), (10, 10));
        assert!(crop_to_size(b"not a picture", 10, 10).is_err());
    }
}
