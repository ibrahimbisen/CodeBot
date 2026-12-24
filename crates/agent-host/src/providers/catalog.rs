//! `ModelCatalog` (`src/backend/agent/model-catalog.ts`): the listed models of the running providers, merged with the
//! fallback models, with the reading rules of `codebot_providers::models`.
use super::client::{ClientFailure, ClientHandle};
use super::drivers::{BUILT_IN_PROVIDERS, CODEX_VARIABLE_PROVIDER};
use codebot_providers::models::{
    self, CatalogSpec, ModelListPage, ModelOption, ReadError, ReadResult, build_models, catalog_spec, decode_model_list,
    fallback_models, refresh_outcome,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

const LIST_TIMEOUT: Duration = Duration::from_millis(5_000);
const OPENAI_PROVIDER_ID: &str = "openai";
/// `PROVIDER_MODEL_SOURCE_NAME_LIMIT`.
const SOURCE_NAME_LIMIT: usize = 80;
/// The names of `DEFAULT_MODEL_SERVERS`.
const SERVER_NAMES: [(&str, &str); 3] = [("ollama", "Ollama"), ("lmstudio", "LM Studio"), ("vllm", "vLLM")];

/// `{ source, startSettings }` of `readCodexModelSource`: where the models come from, and a key of the settings that the
/// process reads only at its start.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct SourceRead {
    pub source: Option<Value>,
    pub start_settings: Option<String>,
}

/// The result of [`ModelCatalog::apply_refresh`] (`{ fresh, timedOut, failed }`).
#[derive(Debug, Default)]
pub struct Refresh {
    pub fresh: HashSet<String>,
    pub timed_out: HashMap<String, ClientFailure>,
    pub failed: HashSet<String>,
    pub failures: HashMap<String, ClientFailure>,
}

pub struct ModelCatalog {
    models: Vec<ModelOption>,
    sources: HashMap<String, Value>,
}

impl Default for ModelCatalog {
    fn default() -> Self {
        Self { models: fallback_models(), sources: HashMap::new() }
    }
}

fn page_of(value: &Value) -> ModelListPage {
    decode_model_list(value).unwrap_or_else(|| ModelListPage {
        next_cursor: value.get("nextCursor").and_then(Value::as_str).filter(|cursor| !cursor.is_empty()).map(String::from),
        steers_turns: value.get("steersTurns") == Some(&Value::Bool(true)),
        data: Vec::new(),
    })
}

/// `ModelCatalog.read(client, catalog, timeoutMs)`: every page of `model/list`, then the merged and ordered list.
pub async fn read(
    client: &ClientHandle,
    request_timeout: Duration,
    timeout: Option<Duration>,
) -> Result<ReadResult, ClientFailure> {
    let provider = client.provider().to_string();
    let spec: CatalogSpec = catalog_spec(&provider);
    let wait = timeout.unwrap_or(if spec.slow_list { request_timeout } else { LIST_TIMEOUT });
    let mut pages = Vec::new();
    let mut cursors = HashSet::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut params = json!({ "limit": 100, "includeHidden": true });
        if let Some(cursor) = &cursor {
            params["cursor"] = json!(cursor);
        }
        let answer = client.client.request("model/list", params, Some(wait)).await?;
        let page = page_of(&answer);
        cursor = if spec.paged { page.next_cursor.clone() } else { None };
        pages.push(page);
        match &cursor {
            Some(next) if cursors.contains(next) => {
                return Err(ClientFailure::Other("Model discovery repeated a pagination cursor.".into()));
            }
            Some(next) => {
                cursors.insert(next.clone());
            }
            None => break,
        }
    }
    Ok(build_models(&provider, spec, &pages))
}

fn setting<'a>(config: &'a Value, name: &str) -> Option<&'a str> {
    config.get(name).and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty())
}

/// `codexModelSource(config)`.
fn codex_model_source(config: &Value) -> Option<Value> {
    let provider = setting(config, "model_provider").unwrap_or(OPENAI_PROVIDER_ID);
    if provider == OPENAI_PROVIDER_ID || provider == CODEX_VARIABLE_PROVIDER {
        return setting(config, "model_catalog_json").map(|_| json!({ "kind": "catalog" }));
    }
    let own_name = config.pointer("/model_providers").and_then(|providers| providers.get(provider)).and_then(|own| setting(own, "name"));
    let known_name = SERVER_NAMES.iter().find(|(id, _)| *id == provider).map(|(_, name)| *name);
    let mut name = String::new();
    let mut length = 0;
    for letter in own_name.or(known_name).unwrap_or(provider).chars() {
        length += letter.len_utf16();
        if length > SOURCE_NAME_LIMIT {
            break;
        }
        name.push(letter);
    }
    Some(json!({ "kind": "provider", "name": name }))
}

/// `codexStartSettings(config, timeoutMs)`: None when the file of the model list cannot be read now.
async fn codex_start_settings(config: &Value, timeout: Duration) -> Option<String> {
    let hash = |bytes: &[u8]| Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let provider = setting(config, "model_provider").unwrap_or(OPENAI_PROVIDER_ID);
    let own = config.get("model_providers").and_then(|providers| providers.get(provider));
    let list = setting(config, "model_catalog_json");
    let content = match list {
        None => None,
        Some(list) => {
            let file = url::Url::parse(list)
                .ok()
                .filter(|url| url.scheme() == "file")
                .and_then(|url| url.to_file_path().ok())
                .unwrap_or_else(|| PathBuf::from(list));
            match tokio::time::timeout(timeout, tokio::fs::read(file)).await {
                Ok(Ok(bytes)) => Some(hash(&bytes)),
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => Some("missing".to_string()),
                _ => return None,
            }
        }
    };
    Some(hash(json!([provider, own, list, content]).to_string().as_bytes()))
}

/// `readCodexModelSource(client, timeoutMs)`. Only Codex tells where its models come from: None for the others.
pub async fn read_source(client: &ClientHandle) -> Option<SourceRead> {
    if client.provider() != "codex" {
        return None;
    }
    let answer = client.client.request("config/read", json!({ "includeLayers": false }), Some(LIST_TIMEOUT)).await;
    let config = match answer {
        Ok(answer) => answer.get("config").cloned().unwrap_or(Value::Null),
        Err(failure) => {
            tracing::warn!(provider = "codex", timeout = failure.is_timeout(), "A provider did not give the source of its models.");
            return Some(SourceRead::default());
        }
    };
    Some(SourceRead { source: codex_model_source(&config), start_settings: codex_start_settings(&config, LIST_TIMEOUT).await })
}

impl ModelCatalog {
    /// Keeps the source of a provider's models; true when it is another one.
    pub fn set_source(&mut self, provider: &str, source: Option<Value>) -> bool {
        let before = match source.clone() {
            Some(source) => self.sources.insert(provider.to_string(), source),
            None => self.sources.remove(provider),
        };
        before != source
    }

    /// `list()`.
    pub fn list(&self) -> Vec<Value> {
        self.models.iter().map(|model| serde_json::to_value(model).unwrap_or(Value::Null)).collect()
    }

    /// `lists(provider, id)`.
    pub fn lists(&self, provider: &str, id: &str) -> bool {
        self.models.iter().any(|model| model.provider == provider && model.id == id)
    }

    /// `source(provider)`.
    pub fn source(&self, provider: &str) -> Option<Value> {
        self.sources.get(provider).cloned()
    }

    pub fn models_of(&self, provider: &str) -> Vec<ModelOption> {
        self.models.iter().filter(|model| model.provider == provider).cloned().collect()
    }

    pub fn forget(&mut self, provider: &str) {
        self.models.retain(|model| model.provider != provider);
    }

    /// The per-provider reads of `refresh()`, done by the caller (`reads`: the result of [`read`] for each provider
    /// with a client); this applies the TS decisions and keeps the new list.
    pub fn apply_refresh(
        &mut self,
        signed_out: &dyn Fn(&str) -> bool,
        mut reads: HashMap<String, Result<ReadResult, ClientFailure>>,
    ) -> Refresh {
        let mut outcome = Refresh::default();
        let mut next = Vec::new();
        for provider in BUILT_IN_PROVIDERS {
            let previous = self.models_of(provider);
            let read = reads.remove(provider).map(|read| {
                read.map_err(|failure| {
                    let timeout = failure.is_timeout();
                    if timeout && !models::catalog_spec(provider).slow_list {
                        outcome.timed_out.insert(provider.to_string(), failure.clone());
                    } else {
                        outcome.failures.insert(provider.to_string(), failure.clone());
                    }
                    ReadError { message: failure.message(), timeout }
                })
            });
            let decided = refresh_outcome(provider, previous, signed_out(provider), read);
            if decided.fresh {
                outcome.fresh.insert(provider.to_string());
            }
            if decided.failed {
                outcome.failed.insert(provider.to_string());
            }
            next.extend(decided.models);
        }
        self.models = next;
        outcome
    }

    /// The end of `relist(provider)` after a successful read: false when nothing changed (`fallback` or `quiet` with no
    /// listed model).
    pub fn apply_relist(&mut self, provider: &str, read: ReadResult, quiet: bool) -> bool {
        let spec = catalog_spec(provider);
        if (spec.opencode_fallback || quiet) && read.listed == 0 {
            return false;
        }
        let current = std::mem::take(&mut self.models);
        let mut next = Vec::new();
        for id in BUILT_IN_PROVIDERS {
            if id == provider {
                next.extend(read.models.iter().cloned());
            } else {
                next.extend(current.iter().filter(|model| model.provider == id).cloned());
            }
        }
        self.models = next;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_source_of_codex_is_named_only_when_the_settings_choose_another_one() {
        assert_eq!(codex_model_source(&json!({})), None);
        assert_eq!(codex_model_source(&json!({ "model_provider": " openai " })), None);
        assert_eq!(codex_model_source(&json!({ "model_provider": CODEX_VARIABLE_PROVIDER })), None);
        assert_eq!(codex_model_source(&json!({ "model_catalog_json": "/models.json" })), Some(json!({ "kind": "catalog" })));
        let named = json!({ "model_provider": "corp", "model_providers": { "corp": { "name": " Our gateway " } } });
        assert_eq!(codex_model_source(&named), Some(json!({ "kind": "provider", "name": "Our gateway" })));
        assert_eq!(codex_model_source(&json!({ "model_provider": "lmstudio" })), Some(json!({ "kind": "provider", "name": "LM Studio" })));
        let long = codex_model_source(&json!({ "model_provider": "\u{1f600}".repeat(60) })).unwrap();
        assert_eq!(long["name"].as_str().unwrap().encode_utf16().count(), 80);
    }

    #[tokio::test]
    async fn the_start_settings_of_codex_follow_the_provider_and_the_content_of_its_model_list() {
        let folder = tempfile::tempdir().unwrap();
        let list = folder.path().join("models.json");
        let config = json!({ "model_provider": "corp", "model_providers": { "corp": { "base_url": "http://one" } }, "model_catalog_json": list });
        let read = |config: Value| async move { codex_start_settings(&config, LIST_TIMEOUT).await.unwrap() };
        let missing = read(config.clone()).await;
        std::fs::write(&list, "one").unwrap();
        let one = read(config.clone()).await;
        assert_ne!(missing, one);
        assert_eq!(one, read(config.clone()).await);
        std::fs::write(&list, "two").unwrap();
        assert_ne!(one, read(config.clone()).await);
        let mut moved = config.clone();
        moved["model_providers"]["corp"]["base_url"] = json!("http://two");
        assert_ne!(read(config).await, read(moved).await);
    }
}
