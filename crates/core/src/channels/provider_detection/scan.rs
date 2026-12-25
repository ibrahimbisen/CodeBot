//! The model server scan, the agent scan and the model list of an endpoint: `ProviderDiscovery`
//! (`src/main/provider-detection.ts`), `probeModels` (`src/main/model-server-probe.ts`), `scanAcpAgents`
//! (`src/backend/acp-agent-scan.ts`) and `parseDiscoverModels` (`src/main/ipc/provider-detection-inputs.ts`).
use crate::channels::local_model_servers::contract::{endpoint_key, product_name, suggest_server_id, url_host, with_limits};
use codebot_host_admin::picker::ReleaseCatalog;
use codebot_provider_admin::custom::{is_provider_id, parse_api_key, parse_base_url, same_origin};
use codebot_provider_admin::texts::{text, text_with};
use codebot_services::model_servers::{JSON_BODY_LIMIT, ReadFailure, ReadRequest, ServerReader, parse_model_list, server_credentials};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::watch;

pub const SCAN_TIMEOUT_MS: u64 = 1_500;
pub const DISCOVER_TIMEOUT_MS: u64 = 8_000;
const AGENT_SCAN_TIMEOUT: Duration = Duration::from_secs(10);
const AGENT_SCAN_CONCURRENCY: usize = 4;
const HEADERS_LIMIT: usize = 32;
const HEADER_VALUE_LIMIT: usize = 4_096;
const IDENTIFIER_LIMIT: usize = 128;

type Boxed<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// A model server to read: `ModelServerTarget`.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub base_url: String,
    pub api_key: Option<String>,
    pub headers: Vec<(String, String)>,
}

/// `probe(target, timeoutMs)`: the models, or the error text.
pub type Probe = Arc<dyn Fn(Target, u64) -> Boxed<Result<Vec<Value>, String>> + Send + Sync>;
/// `recognize(baseUrl)`: the kind of server.
pub type Recognize = Arc<dyn Fn(String) -> Boxed<Option<String>> + Send + Sync>;
/// `resolveAgentCommand(name, { searchPath })` without its errors: the file that runs.
pub type Resolve = Arc<dyn Fn(String, Option<Vec<String>>) -> Option<String> + Send + Sync>;

/// `probeModels(target, timeoutMs)` over a reader.
pub fn probe_with(reader: Arc<dyn ServerReader + Send + Sync>) -> Probe {
    Arc::new(move |target, timeout_ms| {
        let reader = Arc::clone(&reader);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || probe_models(reader.as_ref(), &target, timeout_ms))
                .await
                .unwrap_or_else(|error| Err(error.to_string()))
        })
    })
}

/// `recognizeServerKind(baseUrl, SCAN_TIMEOUT_MS)` over a reader.
pub fn recognize_with(reader: Arc<dyn ServerReader + Send + Sync>) -> Recognize {
    Arc::new(move |base_url| {
        let reader = Arc::clone(&reader);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                codebot_services::model_servers::recognize_server_kind(&base_url, SCAN_TIMEOUT_MS, reader.as_ref())
            })
            .await
            .ok()
            .flatten()
        })
    })
}

/// `resolveAgentCommand` of the app (the login shell's `PATH`, or the folders).
pub fn app_resolve() -> Resolve {
    Arc::new(|name, folders| {
        codebot_app_catalog::custom_agents::command::resolve_agent_command_in(&name, folders.as_deref()).ok().flatten()
    })
}

/// `hostOf(baseUrl)`.
fn host_of(base_url: &str) -> String {
    url::Url::parse(base_url).map(|url| url_host(&url)).unwrap_or_else(|_| "?".to_owned())
}

/// `probeModels(target, timeoutMs)`: `GET <baseUrl>/models` with the key and the headers, no redirect, 1 MiB at most.
pub fn probe_models(reader: &dyn ServerReader, target: &Target, timeout_ms: u64) -> Result<Vec<Value>, String> {
    let host = host_of(&target.base_url);
    let Ok(mut url) = url::Url::parse(&target.base_url) else { return Err(text("error.provider.baseUrlInvalid")) };
    let path = format!("{}/models", url.path().trim_end_matches('/'));
    url.set_path(&path);
    let host_param = || [("host", host.clone())];
    let credentials = server_credentials(&target.base_url, target.api_key.as_deref(), &target.headers);
    let answer = reader.read(&ReadRequest {
        url: &url,
        credentials: credentials.as_ref(),
        timeout_ms,
        body_limit: JSON_BODY_LIMIT,
        accept: "application/json",
    });
    let body = match answer {
        Ok(answer) => answer.body,
        Err(ReadFailure::Redirect) => return Err(text_with("error.provider.discoveryRedirect", &host_param())),
        Err(ReadFailure::Unauthorized(_)) => return Err(text_with("error.provider.discoveryRefused", &host_param())),
        Err(ReadFailure::Http(status)) => {
            return Err(text_with("error.provider.discoveryHttp", &[("host", host.clone()), ("status", status.to_string())]));
        }
        Err(ReadFailure::TooLarge) => return Err(text_with("error.provider.discoveryTooLarge", &host_param())),
        Err(ReadFailure::Timeout) => return Err(text_with("error.provider.discoveryTimeout", &host_param())),
        Err(_) => return Err(text_with("error.provider.discoveryUnreachable", &host_param())),
    };
    let invalid = || text_with("error.provider.discoveryInvalid", &host_param());
    let parsed: Value = serde_json::from_str(&body).map_err(|_| invalid())?;
    let data = parsed.as_object().and_then(|envelope| envelope.get("data")).and_then(Value::as_array).ok_or_else(invalid)?;
    Ok(parse_model_list(data))
}

// ---- the model server scan ---------------------------------------------------------------------------------

/// `KnownServer`.
#[derive(Debug, Clone)]
struct KnownServer {
    id: String,
    name: String,
    base_url: String,
    default_id: Option<&'static str>,
}

/// `DEFAULT_MODEL_SERVERS`.
const DEFAULT_MODEL_SERVERS: [(&str, &str, &str); 3] = [
    ("ollama", "Ollama", "http://127.0.0.1:11434/v1"),
    ("lmstudio", "LM Studio", "http://127.0.0.1:1234/v1"),
    ("vllm", "vLLM", "http://127.0.0.1:8000/v1"),
];

/// `scanTargets(addresses)`.
fn scan_targets(addresses: &[String]) -> Vec<KnownServer> {
    let mut targets = Vec::new();
    let mut keys = HashSet::new();
    let mut add = |server: KnownServer| {
        let Some(key) = endpoint_key(&server.base_url) else { return };
        if keys.insert(key) {
            targets.push(server);
        }
    };
    for (id, name, base_url) in DEFAULT_MODEL_SERVERS {
        add(KnownServer { id: id.to_owned(), name: name.to_owned(), base_url: base_url.to_owned(), default_id: Some(id) });
    }
    for address in addresses {
        let base_url = codebot_provider_admin::versions::js_trim(address);
        if base_url.is_empty() {
            continue;
        }
        let Ok(url) = url::Url::parse(base_url) else { continue };
        if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
            continue;
        }
        let port = url.port().map_or_else(|| url.scheme().to_owned(), |port| port.to_string());
        add(KnownServer {
            id: format!("server-{}-{port}", url.host_str().unwrap_or_default()),
            name: url_host(&url),
            base_url: base_url.to_owned(),
            default_id: None,
        });
    }
    targets
}

/// `defaultServerName(target, kind)`.
fn default_server_name(target: &KnownServer, kind: Option<&str>) -> String {
    if let Some(product) = kind.and_then(product_name) {
        return product.to_owned();
    }
    if target.default_id == Some("vllm") {
        return url::Url::parse(&target.base_url).map(|url| url_host(&url)).unwrap_or_default();
    }
    target.name.clone()
}

/// What the detection reads of the app.
pub struct Sources {
    /// `settings.get()`.
    pub settings: Arc<dyn Fn() -> Value + Send + Sync>,
    /// `customProviders.configs()`: `CustomProviderConfig` JSON (`id`, `baseUrl`, `apiKey`, `headers`).
    pub custom_providers: Arc<dyn Fn() -> Vec<Value> + Send + Sync>,
    /// `customAgents.configs()`: the ids of the custom agents.
    pub custom_agents: Arc<dyn Fn() -> Boxed<Vec<String>> + Send + Sync>,
    pub probe: Probe,
    pub recognize: Recognize,
    pub resolve: Resolve,
    pub home: String,
    pub catalog: Option<Arc<ReleaseCatalog>>,
}

/// One scan at a time: a second call gets the answer of the running one (`Fiber.join`). The scan task clears the slot
/// when it ends, so a dropped caller never leaves an old answer behind.
#[derive(Default)]
struct Running(Arc<Mutex<Option<watch::Receiver<Option<Value>>>>>);

impl Running {
    async fn join_or_run(&self, run: impl Future<Output = Value> + Send + 'static) -> Value {
        let mut receiver = {
            let mut running = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            match running.as_ref() {
                Some(receiver) => receiver.clone(),
                None => {
                    let (sender, receiver) = watch::channel(None);
                    *running = Some(receiver.clone());
                    let slot = Arc::clone(&self.0);
                    let mine = receiver.clone();
                    tokio::spawn(async move {
                        let value = run.await;
                        let mut running = slot.lock().unwrap_or_else(PoisonError::into_inner);
                        if running.as_ref().is_some_and(|current| current.same_channel(&mine)) {
                            *running = None;
                        }
                        drop(running);
                        let _ = sender.send(Some(value));
                    });
                    receiver
                }
            }
        };
        receiver.wait_for(Option::is_some).await.map(|value| value.clone()).ok().flatten().unwrap_or(json!([]))
    }
}

/// `ProviderDiscovery`.
pub struct Detection {
    sources: Arc<Sources>,
    model_scan: Running,
    agent_scan: Running,
}

impl Detection {
    pub fn new(sources: Sources) -> Self {
        Self { sources: Arc::new(sources), model_scan: Running::default(), agent_scan: Running::default() }
    }

    /// `scanModelServers()`: the model servers that answer on the usual local ports and the saved addresses.
    pub async fn scan_model_servers(&self) -> Value {
        let sources = Arc::clone(&self.sources);
        self.model_scan.join_or_run(async move { scan_model_servers(&sources).await }).await
    }

    /// `scanAgents()`: the ACP agents on this computer that are not custom agents yet.
    pub async fn scan_agents(&self) -> Value {
        let sources = Arc::clone(&self.sources);
        self.agent_scan
            .join_or_run(async move {
                let settings = (sources.settings)();
                if settings["enabled"] != true {
                    return json!([]);
                }
                let folders: Vec<String> = settings["folders"].as_array().map_or_else(Vec::new, |folders| {
                    folders.iter().filter_map(Value::as_str).map(str::to_owned).collect()
                });
                let taken: HashSet<String> = (sources.custom_agents)().await.into_iter().collect();
                let rows = scan_acp_agents(&folders, &taken, &PRESETS, &sources.home, Arc::clone(&sources.resolve), AGENT_SCAN_TIMEOUT).await;
                Value::Array(rows)
            })
            .await
    }

    /// `discoverModels(input)`: the models of an endpoint (the saved key and headers fill the empty ones).
    pub async fn discover_models(&self, input: DiscoverInput) -> Result<Value, String> {
        let mut api_key = input.api_key.clone();
        let mut headers = input.headers.clone();
        let configs = (self.sources.custom_providers)();
        let saved = input.saved_provider_id.as_deref().and_then(|id| configs.iter().find(|config| config["id"] == id));
        if let Some(saved) = saved.filter(|saved| same_origin(saved["baseUrl"].as_str().unwrap_or_default(), &input.base_url)) {
            if api_key.as_deref().is_none_or(str::is_empty) {
                api_key = saved["apiKey"].as_str().map(str::to_owned);
            }
            let saved_headers = header_pairs(&saved["headers"]);
            headers = headers
                .into_iter()
                .map(|(name, value)| {
                    if !value.is_empty() {
                        return (name, value);
                    }
                    saved_headers.iter().find(|(saved, _)| *saved == name).cloned().unwrap_or((name, value))
                })
                .collect();
        }
        headers.retain(|(_, value)| !value.is_empty());
        let target = Target { base_url: input.base_url.clone(), api_key: api_key.filter(|key| !key.is_empty()), headers };
        let models = (self.sources.probe)(target, DISCOVER_TIMEOUT_MS).await?;
        Ok(json!({ "models": match &self.sources.catalog {
            Some(catalog) => with_limits(models, Some(catalog)),
            None => models,
        } }))
    }
}

fn header_pairs(value: &Value) -> Vec<(String, String)> {
    value.as_array().map_or_else(Vec::new, |headers| {
        headers
            .iter()
            .map(|header| {
                (header["name"].as_str().unwrap_or_default().to_owned(), header["value"].as_str().unwrap_or_default().to_owned())
            })
            .collect()
    })
}

async fn scan_model_servers(sources: &Sources) -> Value {
    let settings = (sources.settings)();
    if settings["enabled"] != true {
        return json!([]);
    }
    let addresses: Vec<String> =
        settings["addresses"].as_array().map_or_else(Vec::new, |list| list.iter().filter_map(Value::as_str).map(str::to_owned).collect());
    let targets = scan_targets(&addresses);
    let mut set = tokio::task::JoinSet::new();
    for (index, target) in targets.iter().cloned().enumerate() {
        let (probe, recognize) = (Arc::clone(&sources.probe), Arc::clone(&sources.recognize));
        set.spawn(async move {
            let probed = Target { base_url: target.base_url.clone(), api_key: None, headers: Vec::new() };
            let Ok(models) = probe(probed, SCAN_TIMEOUT_MS).await else { return (index, None) };
            let name = match target.default_id {
                None => target.name.clone(),
                Some(_) => default_server_name(&target, recognize(target.base_url.clone()).await.as_deref()),
            };
            (index, Some((models, name)))
        });
    }
    let mut results: Vec<Option<(Vec<Value>, String)>> = vec![None; targets.len()];
    while let Some(joined) = set.join_next().await {
        if let Ok((index, result)) = joined {
            results[index] = result;
        }
    }
    let mut taken: HashSet<String> =
        (sources.custom_providers)().iter().filter_map(|config| config["id"].as_str().map(str::to_owned)).collect();
    let mut found = Vec::new();
    for (target, result) in targets.iter().zip(results) {
        let Some((models, name)) = result else { continue };
        let id = suggest_server_id(&target.id, &|id| taken.contains(id));
        taken.insert(id.clone());
        found.push(json!({ "id": id, "name": name, "baseUrl": target.base_url, "models": models }));
    }
    Value::Array(found)
}

// ---- the agent scan ----------------------------------------------------------------------------------------

/// `AcpAgentPreset`.
pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub command: &'static str,
    pub args: &'static [&'static str],
}

/// `ACP_AGENT_PRESETS`.
pub const PRESETS: [Preset; 3] = [
    Preset { id: "goose", name: "Goose", command: "goose", args: &["acp"] },
    Preset { id: "qwen", name: "Qwen Code", command: "qwen", args: &["--acp"] },
    Preset { id: "omp", name: "Oh My Pi", command: "omp", args: &["acp"] },
];

/// `scanAcpAgents({ folders, takenIds })`: each preset's command, first in the folders, then in the `PATH`.
pub async fn scan_acp_agents(
    folders: &[String],
    taken_ids: &HashSet<String>,
    presets: &[Preset],
    home: &str,
    resolve: Resolve,
    timeout: Duration,
) -> Vec<Value> {
    let folders: Vec<String> = folders
        .iter()
        .map(|folder| {
            if folder == "~" {
                home.to_owned()
            } else if let Some(rest) = folder.strip_prefix("~/") {
                std::path::Path::new(home).join(rest).to_string_lossy().into_owned()
            } else {
                folder.clone()
            }
        })
        .collect();
    let windows = cfg!(windows);
    let gate = Arc::new(tokio::sync::Semaphore::new(AGENT_SCAN_CONCURRENCY));
    let mut set = tokio::task::JoinSet::new();
    for (index, preset) in presets.iter().enumerate() {
        let (resolve, gate, folders) = (Arc::clone(&resolve), Arc::clone(&gate), folders.clone());
        let command = preset.command.to_owned();
        set.spawn(async move {
            let _permit = gate.acquire_owned().await;
            let found = tokio::task::spawn_blocking(move || {
                let names = if windows { vec![format!("{command}.exe"), format!("{command}.cmd")] } else { vec![command.clone()] };
                if !folders.is_empty() {
                    for name in names {
                        if let Some(found) = resolve(name, Some(folders.clone())) {
                            return Some(found);
                        }
                    }
                }
                resolve(command, None)
            })
            .await
            .ok()
            .flatten();
            (index, found)
        });
    }
    let mut found: Vec<Option<String>> = vec![None; presets.len()];
    let collect = async {
        while let Some(joined) = set.join_next().await {
            if let Ok((index, command)) = joined {
                found[index] = command;
            }
        }
    };
    if tokio::time::timeout(timeout, collect).await.is_err() {
        found = vec![None; presets.len()];
    }
    let mut taken = taken_ids.clone();
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for (preset, command) in presets.iter().zip(found) {
        let Some(command) = command else { continue };
        if !seen.insert(command.clone()) {
            continue;
        }
        let Some(id) = free_id(preset.id, &taken) else { continue };
        taken.insert(id.clone());
        rows.push(json!({ "id": id, "name": preset.name, "command": command, "args": preset.args }));
    }
    rows
}

/// `freeId(base, taken)`.
fn free_id(base: &str, taken: &HashSet<String>) -> Option<String> {
    (1..=99).map(|suffix| if suffix == 1 { base.to_owned() } else { format!("{base}-{suffix}") }).find(|id| {
        !taken.contains(id) && codebot_services::custom_agents::is_new_custom_agent_id(id)
    })
}

// ---- parseDiscoverModels -----------------------------------------------------------------------------------

/// `DiscoverModelsInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoverInput {
    pub base_url: String,
    pub api_key: Option<String>,
    pub headers: Vec<(String, String)>,
    pub saved_provider_id: Option<String>,
}

impl DiscoverInput {
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "baseUrl": self.base_url,
            "apiKey": self.api_key,
            "headers": self.headers.iter().map(|(name, value)| json!({ "name": name, "value": value })).collect::<Vec<_>>(),
        });
        if let Some(id) = &self.saved_provider_id {
            value["savedProviderId"] = json!(id);
        }
        value
    }
}

/// `isCustomProviderHeaderName`.
fn is_header_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c))
}

/// `parseHeaders(value)` of `custom-provider-inputs.ts` (the same rules as PROV-ADMIN's private
/// `parse_header_list` in `codebot_provider_admin::custom`).
fn parse_headers(value: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    let Some(value) = value else { return Ok(Vec::new()) };
    let Some(entries) = value.as_array() else { return Err("The headers are not a list.".to_owned()) };
    if entries.len() > HEADERS_LIMIT {
        return Err(text("error.provider.headersTooMany"));
    }
    let mut headers = Vec::new();
    let mut seen = HashSet::new();
    for entry in entries {
        let Some(entry) = entry.as_object() else { return Err("Every header needs a name and a value.".to_owned()) };
        let Some(name) = entry.get("name").and_then(Value::as_str).filter(|name| is_header_name(name)) else {
            return Err(text("error.provider.headerNameCharacter"));
        };
        if name.encode_utf16().count() > IDENTIFIER_LIMIT {
            return Err(text("error.provider.headerNameTooLong"));
        }
        if !seen.insert(name.to_lowercase()) {
            return Err(text("error.provider.headerNameDuplicate"));
        }
        let header_value = match entry.get("value").and_then(Value::as_str) {
            Some(text) if text.encode_utf16().count() <= HEADER_VALUE_LIMIT => text.to_owned(),
            _ => return Err(text("error.provider.headerValueInvalid")),
        };
        headers.push((name.to_owned(), header_value));
    }
    Ok(headers)
}

/// `parseDiscoverModels(input)`.
pub fn parse_discover(input: &Value) -> Result<DiscoverInput, String> {
    let input: &Map<String, Value> = input.as_object().ok_or_else(|| "Invalid endpoint.".to_owned())?;
    let saved_provider_id = match input.get("savedProviderId") {
        None => None,
        Some(value) if is_provider_id(value) => value.as_str().map(str::to_owned),
        Some(_) => return Err(text("error.provider.idInvalid")),
    };
    Ok(DiscoverInput {
        base_url: parse_base_url(input.get("baseUrl")).map_err(|failure| failure.message)?,
        api_key: parse_api_key(input.get("apiKey")).map_err(|failure| failure.message)?,
        headers: parse_headers(input.get("headers"))?,
        saved_provider_id,
    })
}

#[cfg(test)]
mod tests {
    //! Parity with `crates/core/tests/fixtures/client-b-provider-detection.json`, recorded by
    //! `crates/core/tests/ts/record-provider-detection.ts` (every address but the mock's is refused, here too).
    use super::*;
    use codebot_services::model_server_http::HttpServerReader;
    use codebot_services::model_servers::Answer;
    use std::collections::HashMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../../../tests/fixtures/client-b-provider-detection.json")).unwrap()
    }

    fn outcome(result: Result<Value, String>) -> Value {
        match result {
            Ok(value) => json!({ "ok": value }),
            Err(error) => json!({ "error": error }),
        }
    }

    #[test]
    fn discover_input_parses_like_ts() {
        for case in fixture()["parsers"].as_array().unwrap() {
            let input = case.get("input").cloned().unwrap_or(Value::Null);
            let mut actual = json!({ "input": input });
            actual.as_object_mut().unwrap().extend(outcome(parse_discover(&input).map(|input| input.to_json())).as_object().unwrap().clone());
            assert_eq!(actual, *case, "{input}");
        }
    }

    fn lookup(table: &Value) -> Resolve {
        let table = table.clone();
        Arc::new(move |name, folders| {
            let place = folders.map_or_else(|| "PATH".to_owned(), |folders| folders.join(","));
            table.get(format!("{name}@{place}")).and_then(Value::as_str).map(str::to_owned)
        })
    }

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[tokio::test]
    async fn the_agent_scan_finds_like_ts() {
        for case in fixture()["agents"].as_array().unwrap() {
            let folders: Vec<String> = serde_json::from_value(case["folders"].clone()).unwrap();
            let taken: HashSet<String> = serde_json::from_value(case["taken"].clone()).unwrap();
            let rows = scan_acp_agents(&folders, &taken, &PRESETS, "/home/me", lookup(&case["table"]), AGENT_SCAN_TIMEOUT).await;
            assert_eq!(Value::Array(rows), case["rows"], "{case}");
        }
    }

    #[derive(Default)]
    struct MockState {
        routes: HashMap<String, Value>,
        requests: Vec<String>,
    }

    async fn mock() -> (String, Arc<Mutex<MockState>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(MockState::default()));
        let shared = Arc::clone(&state);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else { return };
                let state = Arc::clone(&shared);
                tokio::spawn(async move {
                    let mut received = Vec::new();
                    let mut buffer = [0u8; 4096];
                    let head = loop {
                        let Ok(read) = socket.read(&mut buffer).await else { return };
                        if read == 0 {
                            return;
                        }
                        received.extend_from_slice(&buffer[..read]);
                        if let Some(end) = received.windows(4).position(|window| window == b"\r\n\r\n") {
                            break String::from_utf8_lossy(&received[..end]).into_owned();
                        }
                    };
                    let mut lines = head.split("\r\n");
                    let first: Vec<&str> = lines.next().unwrap_or_default().split(' ').collect();
                    let route = format!("{} {}", first[0], first.get(1).copied().unwrap_or_default());
                    let mut headers: Vec<(String, String)> = lines
                        .filter_map(|line| line.split_once(':'))
                        .map(|(name, value)| (name.trim().to_lowercase(), value.trim().to_owned()))
                        .collect();
                    headers.sort();
                    let accept = headers.iter().find(|(name, _)| name == "accept").map(|(_, value)| value.clone()).unwrap_or_default();
                    let mut line = vec![route.clone(), format!("accept={accept}")];
                    line.extend(
                        headers
                            .iter()
                            .filter(|(name, _)| name == "authorization" || name.starts_with("x-"))
                            .map(|(name, value)| format!("{name}={value}")),
                    );
                    let answer = {
                        let mut state = state.lock().unwrap();
                        state.requests.push(line.join(" "));
                        state.routes.get(&route).cloned().unwrap_or_else(|| json!({ "status": 404, "body": "not found" }))
                    };
                    let body = answer["body"].as_str().unwrap_or_default().to_owned();
                    let status = answer["status"].as_u64().unwrap_or(200);
                    let mut head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
                    match answer["headers"].as_array() {
                        Some(headers) => {
                            for header in headers {
                                head.push_str(&format!("{}: {}\r\n", header[0].as_str().unwrap(), header[1].as_str().unwrap()));
                            }
                        }
                        None => head.push_str("Content-Type: application/json\r\n"),
                    }
                    let _ = socket.write_all(format!("{head}\r\n{body}").as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (origin, state)
    }

    struct OnlyMock(String);

    impl ServerReader for OnlyMock {
        fn read(&self, request: &ReadRequest) -> Result<Answer, ReadFailure> {
            if request.url.origin().ascii_serialization() != self.0 {
                return Err(ReadFailure::Refused);
            }
            HttpServerReader.read(request)
        }
    }

    fn replace(value: &Value, swaps: &[(&str, &str)]) -> Value {
        match value {
            Value::String(text) => json!(swaps.iter().fold(text.clone(), |text, (from, to)| text.replace(from, to))),
            Value::Array(items) => Value::Array(items.iter().map(|item| replace(item, swaps)).collect()),
            Value::Object(map) => Value::Object(map.iter().map(|(key, item)| (key.clone(), replace(item, swaps))).collect()),
            other => other.clone(),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_detection_reads_like_ts() {
        let (origin, mock) = mock().await;
        let host = origin.trim_start_matches("http://").to_owned();
        let port = host.split(':').nth(1).unwrap().to_owned();
        let fill = [("{origin}", origin.as_str()), ("{host}", host.as_str())];
        let back = [(origin.as_str(), "{origin}"), (host.as_str(), "{host}"), (port.as_str(), "{port}")];
        let cache = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(cache.path().join("opencode")).unwrap();
        std::fs::write(
            cache.path().join("opencode/models.json"),
            json!({
                "ollama": { "models": { "llama3:8b": { "limit": { "context": 8192, "output": 2048 } } } },
                "openai": { "models": { "gpt-x": { "limit": { "context": 128000 } } } },
            })
            .to_string(),
        )
        .unwrap();
        let settings: Arc<Mutex<Value>> = Arc::new(Mutex::new(json!({ "enabled": true, "addresses": [], "folders": [], "hiddenIds": [] })));
        let providers: Arc<Mutex<Vec<Value>>> = Arc::default();
        let agents: Arc<Mutex<Vec<String>>> = Arc::default();
        let reader: Arc<dyn ServerReader + Send + Sync> = Arc::new(OnlyMock(origin.clone()));
        let (settings_of, providers_of, agents_of) = (Arc::clone(&settings), Arc::clone(&providers), Arc::clone(&agents));
        let detection = Detection::new(Sources {
            settings: Arc::new(move || settings_of.lock().unwrap().clone()),
            custom_providers: Arc::new(move || providers_of.lock().unwrap().clone()),
            custom_agents: Arc::new(move || {
                let ids = agents_of.lock().unwrap().clone();
                Box::pin(async move { ids })
            }),
            probe: probe_with(Arc::clone(&reader)),
            recognize: recognize_with(reader),
            resolve: lookup(&json!({ "goose@PATH": "/usr/bin/goose", "qwen@/f": "/f/qwen" })),
            home: "/home/me".to_owned(),
            catalog: Some(Arc::new(ReleaseCatalog::new(Some(&cache.path().to_string_lossy()), std::path::Path::new("/nowhere"), None))),
        });
        for (index, expected) in fixture()["steps"].as_array().unwrap().iter().enumerate() {
            mock.lock().unwrap().requests.clear();
            let step = replace(expected, &fill);
            let mut result = None;
            match step["do"].as_str().unwrap() {
                "routes" => mock.lock().unwrap().routes = step["routes"].as_object().unwrap().clone().into_iter().collect(),
                "settings" => *settings.lock().unwrap() = step["settings"].clone(),
                "providers" => *providers.lock().unwrap() = step["providers"].as_array().unwrap().clone(),
                "agents" => {
                    *agents.lock().unwrap() =
                        step["agents"].as_array().unwrap().iter().map(|agent| agent["id"].as_str().unwrap().to_owned()).collect();
                }
                "scanModelServers" => result = Some(json!({ "ok": detection.scan_model_servers().await })),
                "scanAgents" => result = Some(json!({ "ok": detection.scan_agents().await })),
                "discover" => {
                    let input = parse_discover(&step["input"]).unwrap();
                    result = Some(outcome(detection.discover_models(input).await));
                }
                other => panic!("unknown step {other}"),
            }
            let mut requests = mock.lock().unwrap().requests.clone();
            requests.sort();
            let mut actual = expected.as_object().unwrap().clone();
            actual.remove("result");
            if let Some(result) = result {
                actual.insert("result".into(), replace(&result, &back));
            }
            actual.insert("requests".into(), replace(&json!(requests), &back));
            assert_eq!(Value::Object(actual), *expected, "step {index}");
        }
    }
}
