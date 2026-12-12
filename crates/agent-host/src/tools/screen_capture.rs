//! `capture_screen` and `list_capture_sources` (`#screenCaptureTool`, `#captureApprovalReason`, `#showCapture` of
//! `codebot-tool-router.ts`). The capture itself is the shell's ([`codebot_app_services::native_tools::ScreenCapture`]);
//! without it the tool answers `error.agent.screenCaptureUnavailable`, as the TypeScript does without
//! `options.screenCapture`. The image is made smaller here when it has more than [`MAX_CAPTURE_PIXELS`] (`bounded`
//! of `src/main/screen-capture.ts`).
use super::env::{Res, ToolEnv};
use super::host_env::HostEnv;
use super::request::ToolRequest;
use crate::mailbox::Io;
use crate::mailbox::files::GeneratedInput;
use crate::texts::{Param, text, text_with};
use base64::Engine;
use codebot_app_services::native_tools::ScreenCapture;
use codebot_runtime::tools::zod::S;
use codebot_runtime::tools::{ToolError, tool_failure, tool_result};
use serde_json::{Value, json};

const MAX_CAPTURE_PIXELS: u64 = 4_194_304;

fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn failure(key: &str) -> Value {
    tool_failure(&text(key))
}

/// `captureScreenToolSchema`: the request, or the failure that the model gets (`profileToolErrorMessage`).
fn parse_request(arguments: Option<&Value>) -> Result<Value, Value> {
    let number = || S::Num { int: false, gt: None, gte: None, max: None };
    let positive = || S::Num { int: false, gt: Some(0.0), gte: None, max: None };
    let schema = S::strict(vec![
        ("target", S::Enum(&["screen", "window", "region"])),
        ("displayId", S::bounded(1, 64).opt()),
        ("windowId", S::bounded(1, 256).opt()),
        ("region", S::strict(vec![("x", number()), ("y", number()), ("width", positive()), ("height", positive())]).opt()),
    ]);
    let parsed = schema
        .safe_parse(arguments)
        .map_err(|issues| tool_failure(&super::errors::profile_error_message(&super::errors::invalid(issues, true))))?;
    let target = string(&parsed, "target");
    let present = |key: &str| parsed.get(key).filter(|value| !value.is_null()).cloned();
    match target {
        "screen" => Ok(match present("displayId") {
            Some(id) => json!({ "target": "screen", "displayId": id }),
            None => json!({ "target": "screen" }),
        }),
        "window" if present("windowId").is_some() => Ok(json!({ "target": "window", "windowId": parsed["windowId"] })),
        "region" if present("region").is_some() => Ok(json!({ "target": "region", "region": parsed["region"] })),
        _ => {
            let needed = if target == "window" { "windowId" } else { "region" };
            Err(tool_failure(&format!("arguments: {target} needs {needed}. Correct the arguments and retry.")))
        }
    }
}

/// `#captureApprovalReason(host, capture)`: the text of the approval card, or the failure of the tool.
async fn approval_reason(host: &dyn ScreenCapture, capture: &Value) -> Result<String, Value> {
    match string(capture, "target") {
        "region" => {
            let region = &capture["region"];
            let number = |key: &str| Param::Number(region.get(key).and_then(Value::as_f64).unwrap_or_default());
            Ok(text_with(
                "status.agent.screenCaptureRegion",
                &[("x", number("x")), ("y", number("y")), ("width", number("width")), ("height", number("height"))],
            ))
        }
        "window" => {
            let listed = host.list_sources().await.map_err(|reason| tool_failure(&reason))?;
            let windows = listed.get("windows").and_then(Value::as_array).cloned().unwrap_or_default();
            let window = windows.iter().find(|window| window.get("id") == capture.get("windowId"));
            match window {
                Some(window) => {
                    Ok(text_with("status.agent.screenCaptureWindow", &[("name", Param::Text(string(window, "name")))]))
                }
                None => Err(failure("error.agent.screenCaptureWindowMissing")),
            }
        }
        _ => {
            let displays = host.list_displays().await;
            let wanted = capture.get("displayId").and_then(Value::as_str);
            let display = match wanted {
                Some(id) => displays.iter().find(|display| string(display, "id") == id),
                None => displays.iter().find(|display| display.get("primary") == Some(&Value::Bool(true))),
            };
            if wanted.is_some() && display.is_none() {
                return Err(failure("error.agent.screenCaptureDisplayMissing"));
            }
            match display.map(|display| string(display, "name")).filter(|name| !name.is_empty()) {
                Some(name) => Ok(text_with("status.agent.screenCaptureDisplay", &[("name", Param::Text(name))])),
                None => Ok(text("status.agent.screenCaptureScreen")),
            }
        }
    }
}

/// `bounded(image)` and `toPNG()`: the PNG, its width and its height.
fn bounded(png: Vec<u8>) -> Result<(Vec<u8>, u32, u32), String> {
    let image = image::load_from_memory_with_format(&png, image::ImageFormat::Png).map_err(|error| error.to_string())?;
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err("The capture is empty.".into());
    }
    let area = u64::from(width) * u64::from(height);
    if area <= MAX_CAPTURE_PIXELS {
        return Ok((png, width, height));
    }
    let scale = (MAX_CAPTURE_PIXELS as f64 / area as f64).sqrt();
    let w = ((f64::from(width) * scale).floor() as u32).max(1);
    let h = ((f64::from(height) * scale).floor() as u32).max(1);
    let resized = image.resize_exact(w, h, image::imageops::FilterType::Triangle);
    let mut out = std::io::Cursor::new(Vec::new());
    resized.write_to(&mut out, image::ImageFormat::Png).map_err(|error| error.to_string())?;
    Ok((out.into_inner(), w, h))
}

/// `#showCapture(agentId, threadId, params, messageId, image)`: the capture becomes one attachment message of the turn,
/// and the model gets the image.
async fn show_capture(
    env: &HostEnv,
    agent_id: &str,
    thread_id: &str,
    params: &Value,
    message_id: &str,
    png: Vec<u8>,
    source_name: &str,
) -> Res<Value> {
    let (png, width, height) = match tokio::task::spawn_blocking(move || bounded(png)).await {
        Ok(Ok(bounded)) => bounded,
        Ok(Err(error)) => {
            tracing::warn!(operation = "encode", cause = %error, "A screen capture failed.");
            return Ok(failure("error.agent.screenCaptureFailed"));
        }
        Err(error) => return Err(ToolError::Failed(error.to_string())),
    };
    let host = env.host();
    let turn_id = string(params, "turnId");
    let name = format!("Screen capture {}.png", codebot_db::schema::now_iso().replace([':', '.'], "-"));
    let input = GeneratedInput {
        source_path: None,
        bytes: Some(png.clone()),
        kind: None,
        name: Some(name),
        mime_type: Some("image/png".to_string()),
        owner_agent_id: Some(agent_id.to_string()),
        owner_thread_id: Some(Some(thread_id.to_string())),
    };
    let attachment =
        host.mailbox().stage_generated_file(input, Io::Spawn).await.map_err(|error| ToolError::Failed(error.message))?;
    let attachment_id = string(&attachment, "id").to_string();
    let mut snapshot = env.sender_snapshot(agent_id, thread_id)?;
    let mut messages: Vec<Value> = snapshot.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    messages.push(json!({
        "id": message_id,
        "turnId": turn_id,
        "author": "assistant",
        "source": "assistant",
        "text": "",
        "createdAt": codebot_db::schema::now_iso(),
        "status": "completed",
        "itemType": "agent_attachment",
        "attachments": [attachment],
    }));
    snapshot["messages"] = Value::Array(codebot_runtime::conversation_order::sort_conversation_messages(&messages));
    let detail = json!({ "turnId": turn_id, "messageId": message_id, "attachmentCount": 1 });
    let ids = vec![attachment_id];
    let persisted = host.mailbox().with(|store| {
        store.persist_generated_attachments_with_conversation(&snapshot, "response.attachments-added", &detail, &ids)
    });
    match persisted {
        Ok(saved) => env.emit_snapshot(&saved)?,
        Err(error) => {
            let _ = host.mailbox().discard_staged_generated_attachments(&ids, Io::Spawn).await;
            return Err(ToolError::Failed(error.message));
        }
    }
    let details = json!({ "status": "shown", "messageId": message_id, "source": source_name, "width": width, "height": height });
    Ok(json!({
        "success": true,
        "contentItems": [
            { "type": "inputText", "text": details.to_string() },
            { "type": "inputImage", "imageUrl": format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(&png)) },
        ],
    }))
}

/// `#screenCaptureTool(client, request, params)`.
pub async fn handle(env: &HostEnv, request: &ToolRequest, params: &Value) -> Res<Value> {
    let call_thread = string(params, "threadId");
    let agent_id = env.agent_for_thread(call_thread)?;
    let agent = match agent_id {
        Some(id) => env.store_list()?.into_iter().find(|agent| string(agent, "id") == id),
        None => None,
    };
    let Some(agent) = agent else {
        return Ok(failure("error.agent.toolRequestInvalid"));
    };
    if agent.get("computerUse") == Some(&Value::Bool(false)) {
        return Ok(failure("error.agent.screenCaptureOff"));
    }
    let Some(host) = env.host().services().shell().screen_capture() else {
        return Ok(failure("error.agent.screenCaptureUnavailable"));
    };
    let agent_id = string(&agent, "id").to_string();
    let thread_id = env.public_thread_id(&agent_id, call_thread)?;
    if env.link_for_thread(&thread_id)?.is_some() {
        return Ok(failure("error.agent.screenCaptureShared"));
    }
    let channel_id = env.channel_for_thread(&thread_id)?;
    if string(params, "tool") == "list_capture_sources" {
        return Ok(match host.list_sources().await {
            Ok(sources) => tool_result(&sources),
            Err(reason) => tool_failure(&reason),
        });
    }
    let capture = match parse_request(params.get("arguments")) {
        Ok(capture) => capture,
        Err(refused) => return Ok(refused),
    };
    let message_id = super::attachments::response_attachment_message_id(call_thread, string(params, "turnId"), string(params, "callId"));
    let snapshot = env.sender_snapshot(&agent_id, &thread_id)?;
    if snapshot.get("messages").and_then(Value::as_array).is_some_and(|messages| messages.iter().any(|m| string(m, "id") == message_id)) {
        return Ok(tool_result(&json!({ "status": "shown", "messageId": message_id })));
    }
    let target = match approval_reason(host.as_ref(), &capture).await {
        Ok(target) => target,
        Err(refused) => return Ok(refused),
    };
    let prompts_for_permission = host.prompts_for_permission().await;
    let channel_name = match &channel_id {
        Some(channel) => Some(
            crate::channels::store::store(env.host())
                .channel(channel)
                .map_err(super::host_env::failed)?
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        ),
        None => None,
    };
    let mut reason = vec![target];
    if prompts_for_permission {
        reason.push(text("status.agent.screenCapturePermissionNext"));
    }
    if let Some(channel) = &channel_name {
        reason.push(text_with("status.agent.screenCaptureChannel", &[("channel", Param::Text(channel))]));
    }
    let approval = json!({
        "requestId": request.id_json(),
        "agentId": agent_id,
        "threadId": thread_id,
        "turnId": params.get("turnId").cloned().unwrap_or(Value::Null),
        "kind": "permissions",
        "command": null,
        "cwd": null,
        "reason": reason.join(" "),
        "grantRoot": null,
        "permissions": null,
    });
    let decision = crate::attention::await_tool_approval(
        env.host(),
        env.client()?,
        &request.to_json(),
        request.signal.is_cancelled(),
        &approval,
        channel_id.is_some() || prompts_for_permission,
        false,
    )
    .await
    .map_err(super::host_env::failed)?;
    if decision != "accept" {
        return Ok(failure("error.agent.screenCaptureDeclined"));
    }
    let image = match host.capture(&capture).await {
        Ok(image) => image,
        Err(reason) => return Ok(tool_failure(&reason)),
    };
    show_capture(env, &agent_id, &thread_id, params, &message_id, image.png, &image.source_name).await
}

#[cfg(test)]
mod tests {
    use super::parse_request;
    use serde_json::json;

    #[test]
    fn a_window_capture_needs_its_window_id() {
        let refused = parse_request(Some(&json!({ "target": "window" }))).expect_err("refused");
        assert!(refused.to_string().contains("arguments: window needs windowId."));
        let screen = parse_request(Some(&json!({ "target": "screen" }))).expect("screen");
        assert_eq!(screen, json!({ "target": "screen" }));
    }
}
