//! Cline's free and ClinePass models (`src/backend/cline-free-models.ts`): the models that the Cline agent serves
//! without listing them. They come from Cline's recommended-models page, with the last good list (or the built-in
//! list) when the page cannot be read. Each one carries the session config that selects it (`unlisted.config`).
//!
//! Owner: AGENT-PROV.
use crate::acp_config::AcpModel;
use crate::models::is_agent_model;
use serde_json::Value;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub const CLINE_RECOMMENDED_MODELS_URL: &str = "https://api.cline.bot/api/v1/ai/cline/recommended-models";

const FETCH_TIMEOUT: Duration = Duration::from_secs(3);

const FREE_FALLBACKS: [(&str, &str); 5] = [
    ("cline-free/minimax-m3.1-flash", "Minimax M3.1 Flash"),
    ("cline-free/nemotron-3.5-super-vl", "Nemotron 3.5 Super VL"),
    ("cline-free/mimo-v2.6-flash", "Mimo V2.6 Flash"),
    ("cline-free/muse-spark-1.3-contributor", "Muse Spark 1.3 Contributor"),
    ("cline-free/solar-mini4", "Solar Mini 4"),
];

const PASS_FALLBACKS: [&str; 9] = [
    "cline-pass/deepseek-v4.1-flash-1017",
    "cline-pass/deepseek-v4-pro",
    "cline-pass/glm-5.3",
    "cline-pass/glm-5.3-flash",
    "cline-pass/kimi-k3.1-pro",
    "cline-pass/muse-spark-1.3-contributor",
    "cline-pass/kimi-k3",
    "cline-pass/qwen3.8-max",
    "cline-pass/minimax-m3.1-flash",
];

/// One additional model and the session config that selects it.
#[derive(Debug, Clone)]
pub struct UnlistedModel {
    pub model: AcpModel,
    pub config: Vec<(String, String)>,
}

/// `clineFreeModels()`: the reader, with the last list it read.
#[derive(Debug, Clone)]
pub struct ClineModels {
    last: Arc<Mutex<Vec<UnlistedModel>>>,
    url: String,
}

impl Default for ClineModels {
    fn default() -> Self {
        Self::new(CLINE_RECOMMENDED_MODELS_URL)
    }
}

fn tier_model(id: &str, name: Option<&str>, description: Option<&str>, tier: &str, provider: &str) -> UnlistedModel {
    let given = name.map(str::trim).filter(|given| !given.is_empty() && *given != id);
    let name = given.map(str::to_string).unwrap_or_else(|| id[id.find('/').map_or(0, |at| at + 1)..].to_string());
    let suffix = format!("({})", tier.to_lowercase());
    let name = if name.to_lowercase().ends_with(&suffix) { name } else { format!("{name} ({tier})") };
    UnlistedModel {
        model: AcpModel {
            id: id.to_string(),
            name,
            description: description.map(str::trim).unwrap_or_default().to_string(),
            default_reasoning_effort: "medium".into(),
            supported_reasoning_efforts: vec!["medium".into()],
            reasoning_effort_configurable: false,
            reasoning_effort_wire_values: vec![("medium".into(), "medium".into())],
            uses_model_reasoning_effort: None,
        },
        config: vec![("provider".into(), provider.into())],
    }
}

fn fallbacks() -> Vec<UnlistedModel> {
    PASS_FALLBACKS
        .iter()
        .map(|id| tier_model(id, None, None, "ClinePass", "cline-pass"))
        .chain(FREE_FALLBACKS.iter().map(|(id, name)| tier_model(id, Some(name), None, "free", "cline")))
        .collect()
}

/// The models of the recommended-models answer, or `None` when it has not the expected form.
fn parse(body: &Value) -> Option<Vec<UnlistedModel>> {
    let entries = |key: &str, required: bool| -> Option<Vec<(String, Option<String>, Option<String>)>> {
        let Some(list) = body.get(key) else { return if required { None } else { Some(Vec::new()) } };
        let list = list.as_array()?;
        list.iter()
            .map(|entry| {
                let id = entry.get("id")?.as_str()?.to_string();
                let text = |name: &str| match entry.get(name) {
                    None => Some(None),
                    Some(Value::String(text)) => Some(Some(text.clone())),
                    Some(_) => None,
                };
                Some((id, text("name")?, text("description")?))
            })
            .collect()
    };
    let free = entries("free", true)?;
    let pass = entries("clinePass", false)?;
    Some(
        pass.iter()
            .filter(|(id, ..)| is_agent_model(id))
            .map(|(id, name, description)| tier_model(id, name.as_deref(), description.as_deref(), "ClinePass", "cline-pass"))
            .chain(
                free.iter()
                    .filter(|(id, ..)| is_agent_model(id))
                    .map(|(id, name, description)| tier_model(id, name.as_deref(), description.as_deref(), "free", "cline")),
            )
            .collect(),
    )
}

fn fetch(url: &str) -> Result<Value, String> {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .tls_config(codebot_tls::for_ureq())
        .timeout_global(Some(FETCH_TIMEOUT))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut response = agent.get(url).header("accept", "application/json").call().map_err(|error| error.to_string())?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    let body = response.body_mut().read_to_vec().map_err(|error| error.to_string())?;
    serde_json::from_slice(&body).map_err(|error| error.to_string())
}

impl ClineModels {
    pub fn new(url: &str) -> Self {
        Self { last: Arc::new(Mutex::new(fallbacks())), url: url.to_string() }
    }

    /// The models of now: the page's list, or the last good list when it cannot be read.
    pub async fn read(&self) -> Vec<UnlistedModel> {
        let url = self.url.clone();
        let read = tokio::task::spawn_blocking(move || fetch(&url)).await.map_err(|error| error.to_string()).and_then(|body| body);
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(models) = read.ok().as_ref().and_then(parse) {
            *last = models;
        }
        last.clone()
    }

    /// The session config of an additional model (`unlisted.config`).
    pub fn unlisted(&self, id: &str) -> Option<Vec<(String, String)>> {
        let last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.iter().find(|entry| entry.model.id == id).map(|entry| entry.config.clone())
    }
}

/// `encodedModelId("", value)`: the value itself when the app can keep it, else `b64:` and its base64url form.
pub fn encoded_model_id(value: &str) -> String {
    use base64::Engine;
    if is_agent_model(value) && !value.starts_with(ENCODED_MODEL) {
        return value.to_string();
    }
    format!("{ENCODED_MODEL}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.as_bytes()))
}

const ENCODED_MODEL: &str = "b64:";

/// `providerModelValue(model)`: the agent's own value of an encoded model id.
pub fn provider_model_value(model: &str) -> String {
    use base64::Engine;
    let Some(encoded) = model.strip_prefix(ENCODED_MODEL) else { return model.to_string() };
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded.trim_end_matches('='))
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_else(|| model.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_page_gives_pass_models_first_and_names_with_their_tier() {
        let models = parse(&json!({
            "free": [{ "id": "cline-free/a", "name": "A" }],
            "clinePass": [{ "id": "cline-pass/b" }],
        }))
        .expect("valid page");
        let names: Vec<_> = models.iter().map(|entry| entry.model.name.as_str()).collect();
        assert_eq!(names, ["b (ClinePass)", "A (free)"]);
        assert_eq!(models[1].config, vec![("provider".to_string(), "cline".to_string())]);
        assert!(parse(&json!({ "clinePass": [] })).is_none());
    }

    #[test]
    fn encoded_ids_round_trip() {
        assert_eq!(encoded_model_id("cline/x"), "cline/x");
        let encoded = encoded_model_id("a b");
        assert!(encoded.starts_with("b64:"));
        assert_eq!(provider_model_value(&encoded), "a b");
    }
}
