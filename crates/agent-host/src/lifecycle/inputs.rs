//! The payload decoders of the lifecycle channels (`parseCreateAgent`, `parseUpdateAgent`, `parseSetAgentAvatar` of
//! `src/main/ipc/agent-inputs.ts`, `parseAvatarImage` of `src/main/ipc/avatar-inputs.ts`), with Electron's error texts
//! and the key order of the objects that they build.
use crate::contracts::{
    AGENT_DESCRIPTION_LIMIT, AGENT_NAME_LIMIT, AGENT_TITLE_LIMIT, IDENTIFIER_LIMIT, MESSAGE_TEXT_LIMIT, is_agent_access,
    is_agent_backup_models, is_agent_model, is_agent_provider, is_agent_task_limit, is_avatar_color, is_avatar_hue,
    is_avatar_mime_type, is_avatar_seed, is_busy_message_mode, is_provider_account_id, is_reasoning_effort,
    is_valid_avatar_image,
};
use crate::error::{AgentError, AgentResult};
use crate::request::{object, require_string};
use codebot_runtime::js_text::utf16_len;
use serde_json::{Map, Value};

/// `CreateAgentInput` as `parseCreateAgent` builds it: `name`, `description`, `avatarSeed`, `avatarHue`,
/// `avatarColor?`, `initialMessage`, then `provider?`, `model?`, `reasoningEffort?`, `providerAccountId?`.
pub type CreateAgentInput = Map<String, Value>;

/// `UpdateAgentInput` as `parseUpdateAgent` builds it (`agentId` first, then the given fields in the decoder's order).
pub type UpdateAgentInput = Map<String, Value>;

/// `SetAgentAvatarInput`: the agent and the new picture (`None`: back to the drawn avatar).
#[derive(Debug, Clone, PartialEq)]
pub struct SetAgentAvatarInput {
    pub agent_id: String,
    pub image: Option<AvatarImage>,
}

/// `AvatarImageInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct AvatarImage {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// A contract check of one field.
type Check = fn(Option<&Value>) -> bool;

fn invalid(message: &str) -> AgentError {
    AgentError::invalid(message)
}

fn is_boolean(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Bool(_)))
}

/// `parseCreateAgent`.
pub fn parse_create_agent(value: &Value) -> AgentResult<CreateAgentInput> {
    let Some(value) = object(value) else {
        return Err(invalid("Invalid agent creation request."));
    };
    let avatar_hue = value.get("avatarHue");
    if !is_avatar_seed(value.get("avatarSeed")) {
        return Err(invalid("Invalid avatar seed."));
    }
    if avatar_hue != Some(&Value::Null) && !is_avatar_hue(avatar_hue) {
        return Err(invalid("Invalid avatar hue."));
    }
    let avatar_color = value.get("avatarColor");
    if avatar_color.is_some_and(|color| !color.is_null()) && !is_avatar_color(avatar_color) {
        return Err(invalid("Invalid avatar color."));
    }
    let mut result = Map::new();
    result.insert("name".into(), Value::String(require_string(value.get("name"), "name", AGENT_NAME_LIMIT)?));
    result.insert(
        "description".into(),
        Value::String(require_string(value.get("description"), "description", AGENT_DESCRIPTION_LIMIT)?),
    );
    result.insert("avatarSeed".into(), value["avatarSeed"].clone());
    result.insert("avatarHue".into(), avatar_hue.cloned().unwrap_or(Value::Null));
    if let Some(color) = avatar_color {
        result.insert("avatarColor".into(), color.clone());
    }
    result.insert(
        "initialMessage".into(),
        Value::String(require_string(value.get("initialMessage"), "initialMessage", MESSAGE_TEXT_LIMIT)?),
    );
    let checks: [(&str, Check, &str); 4] = [
        ("provider", is_agent_provider, "Invalid agent provider."),
        ("model", is_agent_model, "Invalid agent model."),
        ("reasoningEffort", is_reasoning_effort, "Invalid reasoning effort."),
        ("providerAccountId", is_provider_account_id, "Invalid provider account."),
    ];
    for (field, check, message) in checks {
        if let Some(given) = value.get(field) {
            if !check(Some(given)) {
                return Err(invalid(message));
            }
            result.insert(field.into(), given.clone());
        }
    }
    Ok(result)
}

/// `parseUpdateAgent`.
pub fn parse_update_agent(value: &Value) -> AgentResult<UpdateAgentInput> {
    let Some(value) = object(value) else {
        return Err(invalid("Invalid agent update request."));
    };
    if value.contains_key("role") {
        return Err(invalid("Invalid role."));
    }
    let mut result = Map::new();
    result.insert("agentId".into(), Value::String(require_string(value.get("agentId"), "agentId", IDENTIFIER_LIMIT)?));
    for (field, limit) in [("name", AGENT_NAME_LIMIT), ("title", AGENT_TITLE_LIMIT), ("description", AGENT_DESCRIPTION_LIMIT)] {
        match value.get(field) {
            None => {}
            Some(Value::String(text)) => {
                if utf16_len(text) > limit {
                    return Err(invalid(&format!("{field} is too long.")));
                }
                result.insert(field.into(), Value::String(text.clone()));
            }
            Some(_) => return Err(invalid(&format!("Invalid {field}."))),
        }
    }
    // (field, may be null, check, error) in the decoder's order.
    let checks: [(&str, bool, Check, &str); 13] = [
        ("notifications", false, is_boolean, "Invalid notifications value."),
        ("provider", false, is_agent_provider, "Invalid agent provider."),
        ("model", false, is_agent_model, "Invalid agent model."),
        ("reasoningEffort", false, is_reasoning_effort, "Invalid reasoning effort."),
        ("access", false, is_agent_access, "Invalid agent access."),
        ("computerUse", false, is_boolean, "Invalid Computer Use value."),
        ("allowAutomation", true, is_boolean, "Invalid automation value."),
        ("allowNewChat", true, is_boolean, "Invalid new chat value."),
        ("memory", false, is_boolean, "Invalid memory value."),
        ("quickAcknowledgement", true, is_boolean, "Invalid quick acknowledgement value."),
        ("fastMode", false, is_boolean, "Invalid fast mode value."),
        ("ultrafast", false, is_boolean, "Invalid fast mode value."),
        ("providerAccountId", true, is_provider_account_id, "Invalid provider account."),
    ];
    let check_all = |result: &mut Map<String, Value>, checks: &[(&str, bool, Check, &str)]| -> AgentResult<()> {
        for (field, nullable, check, message) in checks {
            if let Some(given) = value.get(*field) {
                if !(*nullable && given.is_null()) && !check(Some(given)) {
                    return Err(invalid(message));
                }
                result.insert((*field).into(), given.clone());
            }
        }
        Ok(())
    };
    check_all(&mut result, &checks)?;
    check_all(
        &mut result,
        &[
            ("busyMessageMode", true, is_busy_message_mode, "Invalid busy message mode."),
            ("taskLimit", true, is_agent_task_limit, "Invalid task limit."),
        ],
    )?;
    if let Some(given) = value.get("backupModels") {
        if !given.is_null() && !is_agent_backup_models(Some(given)) {
            return Err(invalid("Invalid backup models."));
        }
        result.insert("backupModels".into(), normalized_backup_models(given));
    }
    check_all(
        &mut result,
        &[
            ("leaveUsageLimit", false, is_boolean, "Invalid usage limit switch."),
            ("avatarSeed", false, is_avatar_seed, "Invalid avatar seed."),
            ("avatarHue", true, is_avatar_hue, "Invalid avatar hue."),
            ("avatarColor", true, is_avatar_color, "Invalid avatar color."),
            ("chatColor", true, is_avatar_color, "Invalid chat color."),
        ],
    )?;
    Ok(result)
}

/// `value.backupModels && { automatic, order: order.map(({ provider, model, providerAccountId }) => ...) }`.
fn normalized_backup_models(value: &Value) -> Value {
    let Some(models) = value.as_object() else {
        return value.clone();
    };
    let order: Vec<Value> = models
        .get("order")
        .and_then(Value::as_array)
        .map(|order| {
            order
                .iter()
                .map(|choice| {
                    let mut entry = Map::new();
                    for key in ["provider", "model"] {
                        // `{ provider, model }` of a missing key is `undefined`, which JSON leaves out.
                        if let Some(field) = choice.get(key) {
                            entry.insert(key.into(), field.clone());
                        }
                    }
                    if let Some(account) = choice.get("providerAccountId") {
                        entry.insert("providerAccountId".into(), account.clone());
                    }
                    Value::Object(entry)
                })
                .collect()
        })
        .unwrap_or_default();
    let mut result = Map::new();
    if let Some(automatic) = models.get("automatic") {
        result.insert("automatic".into(), automatic.clone());
    }
    result.insert("order".into(), Value::Array(order));
    Value::Object(result)
}

/// `parseSetAgentAvatar`.
pub fn parse_set_agent_avatar(value: &Value) -> AgentResult<SetAgentAvatarInput> {
    let Some(value) = object(value) else {
        return Err(invalid("Invalid agent avatar request."));
    };
    let agent_id = require_string(value.get("agentId"), "agentId", IDENTIFIER_LIMIT)?;
    let image = parse_avatar_image(value.get("image"))?;
    Ok(SetAgentAvatarInput { agent_id, image })
}

/// `parseAvatarImage`: null, or a supported picture whose bytes match its type. A `Uint8Array` comes through Tauri's
/// `invoke` as an object with index keys (`{"0":137,...}`, `JSON.stringify` of a typed array); a number list and
/// `{"$bytes": base64}` are taken too.
pub fn parse_avatar_image(value: Option<&Value>) -> AgentResult<Option<AvatarImage>> {
    if value == Some(&Value::Null) {
        return Ok(None);
    }
    let refused = || AgentError::invalid(crate::texts::text("error.team.logoInvalid"));
    let image = value.and_then(Value::as_object).ok_or_else(refused)?;
    let mime_type = image.get("mimeType").and_then(Value::as_str).filter(|mime| is_avatar_mime_type(mime));
    let bytes = image.get("bytes").and_then(byte_array);
    match (mime_type, bytes) {
        (Some(mime_type), Some(bytes)) if is_valid_avatar_image(mime_type, &bytes) => {
            Ok(Some(AvatarImage { mime_type: mime_type.to_string(), bytes }))
        }
        _ => Err(refused()),
    }
}

/// The bytes of a `Uint8Array` that came through `invoke` (see [`parse_avatar_image`]).
pub fn byte_array(value: &Value) -> Option<Vec<u8>> {
    let byte = |item: &Value| item.as_u64().filter(|n| *n <= 255).map(|n| n as u8);
    match value {
        Value::Array(items) => items.iter().map(byte).collect(),
        Value::Object(fields) => {
            if let Some(Value::String(encoded)) = fields.get("$bytes") {
                return (fields.len() == 1).then(|| base64_decode(encoded)).flatten();
            }
            let mut bytes = vec![0; fields.len()];
            for (key, item) in fields {
                let index: usize = key.parse().ok().filter(|index: &usize| index.to_string() == *key)?;
                *bytes.get_mut(index)? = byte(item)?;
            }
            Some(bytes)
        }
        _ => None,
    }
}

/// Standard base64 with padding (`Buffer.from(text, "base64")` of a well-formed text); None for any other text.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    use base64::engine::{GeneralPurpose, GeneralPurposeConfig};
    const ENGINE: GeneralPurpose =
        GeneralPurpose::new(&base64::alphabet::STANDARD, GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true));
    base64::Engine::decode(&ENGINE, text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn create() -> Value {
        json!({ "name": "Ada", "description": "Helps", "avatarSeed": "seed-1", "avatarHue": null, "initialMessage": "Hi" })
    }

    fn error(result: AgentResult<impl std::fmt::Debug>) -> String {
        result.unwrap_err().message
    }

    #[test]
    fn create_requests_are_checked_in_the_decoders_order() {
        assert_eq!(error(parse_create_agent(&json!([]))), "Invalid agent creation request.");
        let mut input = create();
        input["avatarSeed"] = json!("Bad Seed");
        input["name"] = json!(" ");
        assert_eq!(error(parse_create_agent(&input)), "Invalid avatar seed.");
        let mut input = create();
        input.as_object_mut().unwrap().remove("avatarHue");
        assert_eq!(error(parse_create_agent(&input)), "Invalid avatar hue.", "the hue is required (null or a hue)");
        let mut input = create();
        input["avatarColor"] = json!("#ABCDEF");
        assert_eq!(error(parse_create_agent(&input)), "Invalid avatar color.");
        let mut input = create();
        input["name"] = json!(" \u{feff}");
        assert_eq!(error(parse_create_agent(&input)), "name is required.");
        let mut input = create();
        input["initialMessage"] = json!("");
        assert_eq!(error(parse_create_agent(&input)), "initialMessage is required.");
        let mut input = create();
        input["model"] = json!(7);
        assert_eq!(error(parse_create_agent(&input)), "Invalid agent model.");
    }

    #[test]
    fn a_create_request_keeps_the_key_order_of_the_decoder() {
        let mut input = create();
        input["providerAccountId"] = json!("default");
        input["avatarColor"] = json!(null);
        input["extra"] = json!(true);
        let parsed = parse_create_agent(&input).unwrap();
        let keys: Vec<&str> = parsed.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["name", "description", "avatarSeed", "avatarHue", "avatarColor", "initialMessage", "providerAccountId"]
        );
    }

    #[test]
    fn update_requests() {
        assert_eq!(error(parse_update_agent(&json!({ "agentId": "a", "role": "x" }))), "Invalid role.");
        assert_eq!(error(parse_update_agent(&json!({ "agentId": "a", "title": 3 }))), "Invalid title.");
        let long = "x".repeat(81);
        assert_eq!(error(parse_update_agent(&json!({ "agentId": "a", "name": long }))), "name is too long.");
        assert_eq!(
            error(parse_update_agent(&json!({ "agentId": "a", "ultrafast": "yes" }))),
            "Invalid fast mode value."
        );
        let parsed = parse_update_agent(&json!({
            "chatColor": null, "name": "", "agentId": "a", "allowAutomation": null,
            "backupModels": { "order": [{ "model": "gpt-5.5", "provider": "codex", "x": 1 }], "automatic": true },
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_string(&parsed).unwrap(),
            r#"{"agentId":"a","name":"","allowAutomation":null,"backupModels":{"automatic":true,"order":[{"provider":"codex","model":"gpt-5.5"}]},"chatColor":null}"#
        );
    }

    #[test]
    fn avatar_requests() {
        let png = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0];
        let indexed: Map<String, Value> = png.iter().enumerate().map(|(i, b)| (i.to_string(), json!(b))).collect();
        let parsed = parse_set_agent_avatar(&json!({ "agentId": "a", "image": { "mimeType": "image/png", "bytes": indexed } }))
            .unwrap();
        assert_eq!(parsed.image.unwrap().bytes, png);
        assert_eq!(parse_set_agent_avatar(&json!({ "agentId": "a", "image": null })).unwrap().image, None);
        let refused = crate::texts::text("error.team.logoInvalid");
        assert_eq!(error(parse_set_agent_avatar(&json!({ "agentId": "a" }))), refused);
        assert_eq!(
            error(parse_set_agent_avatar(&json!({ "agentId": "a", "image": { "mimeType": "image/jpeg", "bytes": png } }))),
            refused
        );
        assert_eq!(error(parse_set_agent_avatar(&json!(null))), "Invalid agent avatar request.");
        assert_eq!(byte_array(&json!({ "$bytes": "iVBORw==" })), Some(vec![0x89, 0x50, 0x4e, 0x47]));
        assert_eq!(byte_array(&json!({ "0": 1, "2": 3 })), None);
        assert_eq!(byte_array(&json!({ "00": 1 })), None);
    }
    #[test]
    fn base64_decode_keeps_the_old_rules() {
        assert_eq!(base64_decode(""), Some(vec![]));
        assert_eq!(base64_decode("aGk="), Some(b"hi".to_vec()));
        assert_eq!(base64_decode("aGVsbG8="), Some(b"hello".to_vec()));
        assert_eq!(base64_decode("aGk"), None, "length not a multiple of 4");
        assert_eq!(base64_decode("a==="), None, "3 padding letters");
        assert_eq!(base64_decode("aG k"), None, "a space");
        assert_eq!(base64_decode("aG-_"), None, "the url alphabet");
        assert_eq!(base64_decode("aGl="), Some(b"hi".to_vec()), "trailing bits are ignored, as before");
        let all: Vec<u8> = (0..=255).collect();
        let text = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &all);
        assert_eq!(base64_decode(&text), Some(all));
    }
}
