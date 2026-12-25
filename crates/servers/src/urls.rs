//! `remote-server-urls.ts`: the page query of a direct conversation, the local development API test, the app URLs of
//! remote pictures, attachments and server logos.
use serde_json::Value;
use url::Url;

/// `encodeURIComponent`.
pub fn encode_uri_component(value: &str) -> String {
    const KEEP: &[u8] = b"-_.!~*'()";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || KEEP.contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `decodeURIComponent` (`None` where JavaScript throws a `URIError`).
pub fn decode_uri_component(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `URLSearchParams` serialization of one value (application/x-www-form-urlencoded).
pub fn form_component(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// `pageQuery(anchor, limit)`: `?limit=<n>` and then `before` or `around`.
pub fn page_query(anchor: &Value, limit: i64) -> String {
    let mut query = format!("limit={}", form_component(&limit.to_string()));
    match anchor.get("type").and_then(Value::as_str) {
        Some("before") => {
            let cursor = anchor.get("cursor").and_then(Value::as_str).unwrap_or_default();
            query.push_str(&format!("&before={}", form_component(cursor)));
        }
        Some("around") => {
            let message_id = anchor.get("messageId").and_then(Value::as_str).unwrap_or_default();
            query.push_str(&format!("&around={}", form_component(message_id)));
        }
        _ => {}
    }
    format!("?{query}")
}

/// `isLocalDevelopmentApi(value)`.
pub fn is_local_development_api(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| {
        url.scheme() == "http" && matches!(url.host_str(), Some("localhost") | Some("127.0.0.1"))
    })
}

/// `remoteServerLogoUrl(serverId, version)`.
pub fn remote_server_logo_url(server_id: &str, version: &str) -> String {
    format!("codebot-remote-server-logo://{}/logo?v={}", encode_uri_component(server_id), form_component(version))
}

fn is_uuid_v4(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        let ok = match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            14 => *byte == b'4',
            19 => matches!(byte.to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b'),
            _ => byte.is_ascii_hexdigit(),
        };
        if !ok {
            return false;
        }
    }
    true
}

fn search_param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned())
}

/// `addRemotePreviewUrls(value, serverId)`: the attachment, agent picture and channel picture URLs of a host's answer
/// become the app's own URLs.
pub fn add_remote_preview_urls(value: &mut Value, server_id: &str) {
    match value {
        Value::Array(items) => {
            for item in items {
                add_remote_preview_urls(item, server_id);
            }
        }
        Value::Object(record) => {
            // An agent that another person brought into a chat is listed with `agentId`.
            if let Some(id) = record.get("agentId").and_then(Value::as_str).filter(|id| id.starts_with("visiting:")).map(str::to_string)
                && let Some(avatar) = record.get("avatarUrl").and_then(Value::as_str).filter(|url| url.starts_with("codebot-avatar:"))
            {
                let avatar = remote_agent_avatar_url(server_id, &id, avatar);
                record.insert("avatarUrl".into(), avatar.map_or(Value::Null, Value::String));
            }
            if let Some(id) = record.get("id").and_then(Value::as_str).map(str::to_string) {
                if record.contains_key("previewUrl") {
                    let media_size = record
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .filter(|mime| mime.starts_with("audio/") || mime.starts_with("video/"))
                        .and_then(|_| record.get("size"))
                        .and_then(Value::as_f64);
                    let mut url = format!("codebot-remote-attachment://{}/{}", encode_uri_component(server_id), encode_uri_component(&id));
                    if let Some(size) = media_size {
                        url.push_str(&format!("?size={}", codebot_team::js::format_number(size)));
                    }
                    record.insert("previewUrl".into(), Value::String(url));
                }
                if let Some(avatar) = record.get("avatarUrl").and_then(Value::as_str).filter(|url| url.starts_with("codebot-avatar:")) {
                    let avatar = remote_agent_avatar_url(server_id, &id, avatar);
                    record.insert("avatarUrl".into(), avatar.map_or(Value::Null, Value::String));
                }
                if let Some(image) = record.get("imageUrl").and_then(Value::as_str).filter(|url| url.starts_with("codebot-avatar:")) {
                    let image = remote_channel_picture_url(server_id, &id, image);
                    record.insert("imageUrl".into(), image.map_or(Value::Null, Value::String));
                }
            }
            for (_, item) in record.iter_mut() {
                add_remote_preview_urls(item, server_id);
            }
        }
        _ => {}
    }
}

/// `remoteAgentAvatarUrl`: the search of the source URL is kept. (`new URL` of an invalid source throws in
/// TypeScript; such a value never comes from a host's codec, and here it gives `null`.)
fn remote_agent_avatar_url(server_id: &str, agent_id: &str, source: &str) -> Option<String> {
    let source = Url::parse(source).ok()?;
    let mut target = Url::parse(&format!("codebot-remote-avatar://{}/{}", encode_uri_component(server_id), encode_uri_component(agent_id))).ok()?;
    target.set_query(source.query());
    Some(target.to_string())
}

fn remote_channel_picture_url(server_id: &str, channel_id: &str, source: &str) -> Option<String> {
    let version = channel_picture_version(source, channel_id)?;
    let mut target = Url::parse(&format!(
        "codebot-remote-avatar://{}/channel/{}",
        encode_uri_component(server_id),
        encode_uri_component(channel_id)
    ))
    .ok()?;
    target.query_pairs_mut().append_pair("v", &version);
    Some(target.to_string())
}

fn channel_picture_version(value: &str, channel_id: &str) -> Option<String> {
    if codebot_team::js::utf16_len(value) > 2048 {
        return None;
    }
    let url = Url::parse(value).ok()?;
    let segments: Vec<&str> = url.path().split('/').filter(|segment| !segment.is_empty()).collect();
    let version = search_param(&url, "v").unwrap_or_default();
    let matches = url.scheme() == "codebot-avatar"
        && url.host_str() == Some("channel")
        && segments.len() == 1
        && decode_uri_component(segments[0]).as_deref() == Some(channel_id)
        && is_uuid_v4(&version);
    matches.then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn page_queries() {
        assert_eq!(page_query(&json!({"type": "latest"}), 50), "?limit=50");
        assert_eq!(page_query(&json!({"type": "before", "cursor": "a b/c"}), 20), "?limit=20&before=a+b%2Fc");
        assert_eq!(page_query(&json!({"type": "around", "messageId": "m"}), 1), "?limit=1&around=m");
    }

    #[test]
    fn logo_and_preview_urls() {
        assert_eq!(remote_server_logo_url("s 1", "v/2"), "codebot-remote-server-logo://s%201/logo?v=v%2F2");
        let mut value = json!([{"id": "a1", "previewUrl": null, "mimeType": "video/mp4", "size": 12},
            {"id": "ag", "avatarUrl": "codebot-avatar://agent/ag?v=3"}]);
        add_remote_preview_urls(&mut value, "srv");
        assert_eq!(value[0]["previewUrl"], "codebot-remote-attachment://srv/a1?size=12");
        assert_eq!(value[1]["avatarUrl"], "codebot-remote-avatar://srv/ag?v=3");
        let mut visiting = json!({"agents": [{"agentId": "visiting:1", "avatarUrl": "codebot-avatar://agent/visiting%3A1?v=4"}]});
        add_remote_preview_urls(&mut visiting, "srv");
        assert_eq!(visiting["agents"][0]["avatarUrl"], "codebot-remote-avatar://srv/visiting%3A1?v=4");
        assert!(is_local_development_api("http://localhost:3000"));
        assert!(!is_local_development_api("https://localhost"));
    }
}
