//! The page tools of the router: `html_render` (`#renderVisual`), `set_backdrop` (`#setBackdrop`) and `html_preview`
//! (`#previewVisual`). A page is a generated HTML attachment of one assistant message of the turn
//! (`#addGeneratedMessage`); a repeated call answers with the message it made before.
use super::env::{Res, ToolEnv};
use super::host_env::HostEnv;
use crate::mailbox::Io;
use crate::mailbox::files::GeneratedInput;
use codebot_runtime::tools::{ToolError, tool_failure, tool_result};
use serde_json::{Value, json};

const HTML_LIMIT: usize = 512_000;
const TITLE_LIMIT: usize = 200;
const MIN_HEIGHT: f64 = 80.0;
const MAX_HEIGHT: f64 = 2000.0;
const BACKDROP_ITEM_TYPE: &str = "window-backdrop";
const SIGNED_OUT_MEMBER_ID: &str = "local";

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn digest_id(prefix: &str, params: &Value) -> String {
    use sha2::{Digest, Sha256};
    let input = format!("{}\0{}\0{}", text(params, "threadId"), text(params, "turnId"), text(params, "callId"));
    let digest: String = Sha256::digest(input.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    format!("{prefix}:{}", &digest[..32])
}

/// The checks of `html`, `title` and the other members (zod's first issue, as `profileToolErrorMessage` words it).
fn refused(message: &str, path: &str) -> Value {
    tool_failure(&format!("{message} at {path}. Correct the arguments and retry."))
}

fn html_and_title(args: &Value) -> Result<(String, String), Value> {
    let html = match args.get("html") {
        Some(Value::String(html)) if !html.is_empty() && html.encode_utf16().count() <= HTML_LIMIT => html.clone(),
        Some(Value::String(html)) if html.is_empty() => return Err(refused("Too small: expected string to have >=1 characters", "html")),
        Some(Value::String(_)) => return Err(refused(&format!("Too big: expected string to have <={HTML_LIMIT} characters"), "html")),
        _ => return Err(refused("Invalid input: expected string", "html")),
    };
    let title = match args.get("title").and_then(Value::as_str).map(super::schema::js_trim) {
        Some(title) if !title.is_empty() && title.encode_utf16().count() <= TITLE_LIMIT => title.to_string(),
        Some(title) if title.is_empty() => return Err(refused("Too small: expected string to have >=1 characters", "title")),
        Some(_) => return Err(refused(&format!("Too big: expected string to have <={TITLE_LIMIT} characters"), "title")),
        None => return Err(refused("Invalid input: expected string", "title")),
    };
    Ok((html, title))
}

fn has_message(env: &HostEnv, agent_id: &str, thread_id: &str, message_id: &str) -> Res<bool> {
    let snapshot = env.sender_snapshot(agent_id, thread_id)?;
    Ok(snapshot.get("messages").and_then(Value::as_array).is_some_and(|messages| messages.iter().any(|m| text(m, "id") == message_id)))
}

/// `#addGeneratedMessage(message)`.
#[allow(clippy::too_many_arguments)]
async fn add_generated_message(
    env: &HostEnv,
    agent_id: &str,
    thread_id: &str,
    turn_id: &str,
    message_id: &str,
    bytes: Vec<u8>,
    name: String,
    text: &str,
    item_type: &str,
    event_type: &str,
) -> Res<()> {
    let host = env.host();
    let input = GeneratedInput {
        source_path: None,
        bytes: Some(bytes),
        kind: None,
        name: Some(name),
        mime_type: Some("text/html".to_string()),
        owner_agent_id: Some(agent_id.to_string()),
        owner_thread_id: Some(Some(thread_id.to_string())),
    };
    let attachment =
        host.mailbox().stage_generated_file(input, Io::Spawn).await.map_err(|error| ToolError::Failed(error.message))?;
    let attachment_id = attachment.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
    let mut snapshot = env.sender_snapshot(agent_id, thread_id)?;
    let mut messages: Vec<Value> = snapshot.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    messages.push(json!({
        "id": message_id,
        "turnId": turn_id,
        "author": "assistant",
        "source": "assistant",
        "text": text,
        "createdAt": codebot_db::schema::now_iso(),
        "status": "completed",
        "itemType": item_type,
        "attachments": [attachment],
    }));
    snapshot["messages"] = Value::Array(codebot_runtime::conversation_order::sort_conversation_messages(&messages));
    let detail = json!({ "turnId": turn_id, "messageId": message_id, "attachmentId": attachment_id });
    let ids = vec![attachment_id];
    let persisted = host
        .mailbox()
        .with(|store| store.persist_generated_attachments_with_conversation(&snapshot, event_type, &detail, &ids));
    match persisted {
        Ok(saved) => env.emit_snapshot(&saved),
        Err(error) => {
            let _ = host.mailbox().discard_staged_generated_attachments(&ids, Io::Spawn).await;
            Err(ToolError::Failed(error.message))
        }
    }
}

fn file_name(title: &str) -> String {
    format!("{}.html", codebot_runtime::prompts::visual_reply_file_name(title))
}

/// `#renderVisual(params, senderAgentId, executionThreadId)`.
pub async fn render(env: &HostEnv, params: &Value, sender: &str, execution: &str) -> Res<Value> {
    let args = params.get("arguments").cloned().unwrap_or(Value::Null);
    let (html, title) = match html_and_title(&args) {
        Ok(found) => found,
        Err(refusal) => return Ok(refusal),
    };
    let height = match args.get("height") {
        None => None,
        Some(Value::Number(number)) => match number.as_f64() {
            Some(height) if height.fract() == 0.0 && (MIN_HEIGHT..=MAX_HEIGHT).contains(&height) => Some(height),
            _ => return Ok(refused(&format!("Too big or too small: expected an integer from {MIN_HEIGHT} to {MAX_HEIGHT}"), "height")),
        },
        Some(_) => return Ok(refused("Invalid input: expected number", "height")),
    };
    let message_id = digest_id("visual-reply", params);
    if has_message(env, sender, execution, &message_id)? {
        return Ok(tool_result(&json!({ "status": "shown", "messageId": message_id })));
    }
    let item_type = match height {
        Some(height) => format!("visual-reply:{}", height.ceil().clamp(MIN_HEIGHT, MAX_HEIGHT) as i64),
        None => "visual-reply:".to_string(),
    };
    add_generated_message(
        env,
        sender,
        execution,
        text(params, "turnId"),
        &message_id,
        html.into_bytes(),
        file_name(&title),
        &title,
        &item_type,
        "response.visual-added",
    )
    .await?;
    Ok(tool_result(&json!({ "status": "shown", "messageId": message_id })))
}

fn bubble(args: &Value, key: &str) -> Result<Option<String>, Value> {
    match args.pointer(&format!("/bubbles/{key}")) {
        None => Ok(None),
        Some(Value::String(color))
            if color.len() == 7 && color.starts_with('#') && color[1..].chars().all(|c| c.is_ascii_hexdigit()) =>
        {
            Ok(Some(color.to_lowercase()))
        }
        Some(_) => Err(refused("Use a #rrggbb color.", &format!("bubbles.{key}"))),
    }
}

/// `<meta name="..." ...>` tags of a name, case-insensitive.
fn meta_pattern(name: &str) -> regex::Regex {
    regex::Regex::new(&format!(r#"(?i)<meta\b[^>]*\bname\s*=\s*["']{name}["'][^>]*>"#)).expect("the meta pattern")
}

/// `withLeadingMeta(page, tag)`: after the doctype, else first.
fn with_leading_meta(page: &str, tag: &str) -> String {
    let doctype = regex::Regex::new(r"(?i)^\s*<!doctype\b[^>]*>").expect("the doctype pattern");
    match doctype.find(page) {
        Some(found) => format!("{}{tag}{}", found.as_str(), &page[found.end()..]),
        None => format!("{tag}{page}"),
    }
}

/// `withChatBackdropBubbles(html, bubbles)`.
fn with_bubbles(html: &str, yours: Option<&str>, agents: Option<&str>) -> String {
    let page = meta_pattern("codebot-bubbles").replacen(html, 1, "").into_owned();
    let parts: Vec<String> =
        [yours.map(|c| format!("yours={c}")), agents.map(|c| format!("agents={c}"))].into_iter().flatten().collect();
    if parts.is_empty() {
        return page;
    }
    with_leading_meta(&page, &format!("<meta name=\"codebot-bubbles\" content=\"{}\">", parts.join("; ")))
}

/// `withChatBackdropRequesters(html, ids)`.
fn with_requesters(html: &str, ids: &[String]) -> String {
    let pattern = meta_pattern("codebot-backdrop-for");
    let mut page = html.to_string();
    loop {
        let next = pattern.replace_all(&page, "").into_owned();
        if next == page {
            break;
        }
        page = next;
    }
    let valid = |id: &&String| {
        !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_alphanumeric() || c == '_' || matches!(c, '.' | ':' | '@' | '-'))
    };
    let content = ids.iter().filter(valid).cloned().collect::<Vec<_>>().join(" ");
    let content = if content.is_empty() { SIGNED_OUT_MEMBER_ID.to_string() } else { content };
    with_leading_meta(&page, &format!("<meta name=\"codebot-backdrop-for\" content=\"{content}\">"))
}

/// `#setBackdrop(params, senderAgentId, executionThreadId)`.
pub async fn set_backdrop(env: &HostEnv, params: &Value, sender: &str, execution: &str) -> Res<Value> {
    if env.channel_for_thread(execution)?.is_some() || env.link_for_thread(execution)?.is_some() {
        return Ok(tool_failure("Only a turn in your own CodeBot chat can set the backdrop."));
    }
    if env.is_task_thread(execution)? {
        return Ok(tool_failure("Set the backdrop from your own chat, not from a task thread."));
    }
    let args = params.get("arguments").cloned().unwrap_or(Value::Null);
    let (html, title) = match html_and_title(&args) {
        Ok(found) => found,
        Err(refusal) => return Ok(refusal),
    };
    let (yours, agents) = match (bubble(&args, "yours"), bubble(&args, "agents")) {
        (Ok(yours), Ok(agents)) => (yours, agents),
        (Err(refusal), _) | (_, Err(refusal)) => return Ok(refusal),
    };
    let message_id = digest_id("window-backdrop", params);
    if has_message(env, sender, execution, &message_id)? {
        return Ok(tool_result(&json!({ "status": "set", "messageId": message_id })));
    }
    let requesters = super::turn::turn_requesters_in(env, sender, text(params, "turnId"))?;
    let page = with_requesters(&with_bubbles(&html, yours.as_deref(), agents.as_deref()), &requesters);
    add_generated_message(
        env,
        sender,
        execution,
        text(params, "turnId"),
        &message_id,
        page.into_bytes(),
        file_name(&title),
        &title,
        BACKDROP_ITEM_TYPE,
        "response.backdrop-set",
    )
    .await?;
    Ok(tool_result(&json!({ "status": "set", "messageId": message_id })))
}

/// `#previewVisual(params)`: the Rust app has no page renderer for agents yet (the TS answer without `visualPreview`).
pub fn preview(params: &Value) -> Value {
    let args = params.get("arguments").cloned().unwrap_or(Value::Null);
    if !matches!(args.get("html"), Some(Value::String(html)) if !html.is_empty()) {
        return refused("Invalid input: expected string", "html");
    }
    tool_failure("This CodeBot cannot draw a page. Call html_render without a preview.")
}
