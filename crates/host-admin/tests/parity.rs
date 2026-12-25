//! Replays `fixtures/host-admin-cases.json`, recorded from the Electron handlers of `host-admin-handlers.ts` by
//! `tools/record-host-admin.ts`, against `HostAdmin`: the same files, the same fakes of the other services, the same
//! calls. Each step must give the same answer or error (text and reference), the same calls to the other services in
//! the same order, and the same files at the end.
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use codebot_app_services::{
    AgentService, AppServices, CentralAuth, HostService, RemoteRequestInit, RemoteServers, ServiceError,
};
use codebot_host_admin::fail::{Failure, Outcome};
use codebot_host_admin::ports::{BrowserControl, ProviderSecrets, SecretsFailure, UserBrowsing};
use codebot_host_admin::signal_home::SignalFetch;
use codebot_host_admin::values::js_order;
use codebot_host_admin::voice::VoiceModels;
use codebot_host_admin::{HostAdmin, HostAdminConfig};
use regex::Regex;
use serde_json::{Map, Value, json};

/// The state of the fakes (the `State` of `tools/host-admin-cases.ts`) and the calls they noted.
struct World {
    state: Mutex<Value>,
    calls: Mutex<Vec<Value>>,
}

impl World {
    fn note(&self, call: Value) {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).push(call);
    }

    fn get(&self, name: &str) -> Value {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).get(name).cloned().unwrap_or(Value::Null)
    }

    fn take_calls(&self) -> Vec<Value> {
        std::mem::take(&mut *self.calls.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn members(&self) -> Vec<Value> {
        if self.get("teamServerId").is_null() {
            return Vec::new();
        }
        self.get("members").as_array().cloned().unwrap_or_default()
    }
}

/// `{ __error: { message, reference } }` of the cases.
fn failure(value: &Value) -> Option<ServiceError> {
    let error = value.get("__error")?;
    Some(ServiceError {
        message: error["message"].as_str().unwrap_or_default().to_owned(),
        reference: error.get("reference").and_then(Value::as_str).map(str::to_owned),
    })
}

fn answer(value: Value) -> Result<Value, ServiceError> {
    failure(&value).map_or(Ok(value), Err)
}

#[derive(Clone)]
struct Fakes(Arc<World>);

#[async_trait]
impl AgentService for Fakes {
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.0.get("agents").as_array().cloned().unwrap_or_default())
    }

    async fn list_models(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.0.get("models").as_array().cloned().unwrap_or_default())
    }

    async fn get_status(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "providers": self.0.get("providers") }))
    }

    async fn response_style_changed(&self) {
        self.0.note(json!(["response_style_changed"]));
    }

    async fn turn_limits_changed(&self) {
        self.0.note(json!(["turn_limits_changed"]));
    }

    async fn skill_revision_changed(&self) {
        self.0.note(json!(["skill_revision_changed"]));
    }

    async fn memory_limit_changed(&self) {
        self.0.note(json!(["memory_limit_changed"]));
    }

    async fn notify_provider_settings_changed(&self) {
        self.0.note(json!(["notify_provider_settings_changed"]));
    }

    async fn provider_spawn_settings_changed(&self, provider: &str) -> Result<(), ServiceError> {
        self.0.note(json!(["provider_spawn_settings_changed", provider]));
        Ok(())
    }

    async fn add_provider_instance(&self, provider: &str, label: Option<&str>) -> Result<String, ServiceError> {
        self.0.note(json!(["add_provider_instance", provider, label]));
        let added = self.0.get("addedInstance");
        if let Some(error) = failure(&added) {
            return Err(error);
        }
        let id = added.as_str().unwrap_or_default().to_owned();
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(rows) = state.get_mut("providers").and_then(Value::as_array_mut)
            && let Some(row) = rows.iter_mut().find(|row| row["id"] == provider)
        {
            let mut accounts = row["accounts"].as_array().cloned().unwrap_or_default();
            accounts.push(json!({ "id": id }));
            row["accounts"] = Value::Array(accounts);
        }
        Ok(id)
    }

    async fn provider_instance_changed(&self, provider: &str, account_id: &str) {
        self.0.note(json!(["provider_instance_changed", provider, account_id]));
    }
}

#[async_trait]
impl HostService for Fakes {
    async fn update_identity(&self, input: Value) -> Result<Value, ServiceError> {
        self.0.note(json!(["update_identity", input]));
        answer(self.0.get("hostStatus"))
    }

    async fn rotate_identity_key(&self) -> Result<Value, ServiceError> {
        self.0.note(json!(["rotate_identity_key"]));
        let error = self.0.get("rotateKeyError");
        if error.is_null() {
            return Ok(Value::Null);
        }
        Err(failure(&json!({ "__error": error })).unwrap_or_else(|| ServiceError::new("")))
    }

    async fn team_server_id(&self) -> Option<String> {
        self.0.get("teamServerId").as_str().map(str::to_owned)
    }

    async fn team_members(&self) -> Vec<Value> {
        self.0.members()
    }

    async fn api_online(&self) -> bool {
        self.0.get("apiOnline").as_bool().unwrap_or(false)
    }

    async fn signal_home(&self) -> Option<String> {
        self.0.get("currentSignalHome").as_str().map(str::to_owned)
    }

    async fn follow_signal_home(&self) {
        self.0.note(json!(["follow_signal_home"]));
    }
}

#[async_trait]
impl CentralAuth for Fakes {
    async fn list_remote_signal_homes(&self, host_id: &str) -> Result<Vec<Value>, ServiceError> {
        self.0.note(json!(["list_remote_signal_homes", host_id]));
        answer(self.0.get("signalHomes")).map(|homes| homes.as_array().cloned().unwrap_or_default())
    }
}

#[async_trait]
impl RemoteServers for Fakes {
    async fn list(&self) -> Vec<Value> {
        self.0.get("servers").as_array().cloned().unwrap_or_default()
    }

    async fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
        let capabilities = self.0.get("capabilities");
        capabilities[server_id].as_array().is_some_and(|list| list.iter().any(|known| known == capability))
    }

    async fn request(&self, server_id: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
        self.0.note(json!(["request", server_id, path, init.body.unwrap_or(Value::Null)]));
        match self.0.get("answers").get(format!("{server_id} {path}")) {
            None => Err(ServiceError { message: "No answer.".into(), reference: Some("code/no_answer".into()) }),
            Some(value) => answer(value.clone()),
        }
    }

    async fn refresh_identity(&self, server_id: &str) -> Result<Value, ServiceError> {
        self.0.note(json!(["refresh_identity", server_id]));
        answer(self.0.get("refreshIdentity"))
    }

    async fn apply_appearance(&self, server_id: &str, appearance: Value) -> Result<Value, ServiceError> {
        self.0.note(json!(["apply_appearance", server_id, appearance]));
        answer(self.0.get("applyAppearance"))
    }
}

fn model_status(model_id: &str) -> Value {
    json!({ "modelId": model_id, "phase": "missing", "progress": null, "message": null })
}

#[async_trait]
impl VoiceModels for Fakes {
    async fn get_model_statuses(&self) -> Outcome<Vec<Value>> {
        self.0.note(json!(["get_model_statuses"]));
        Ok(self.0.get("voice")["statuses"].as_array().cloned().unwrap_or_default())
    }

    async fn get_settings(&self) -> Outcome<Value> {
        Ok(self.0.get("voice")["settings"].clone())
    }

    async fn set_settings(&self, settings: Value) -> Outcome<Value> {
        self.0.note(json!(["set_settings", settings]));
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        state["voice"]["settings"] = settings.clone();
        Ok(settings)
    }

    async fn start_download(&self, model_id: &str) -> Outcome<()> {
        self.0.note(json!(["start_download", model_id]));
        Ok(())
    }

    async fn cancel_model_download(&self, model_id: &str) -> Outcome<Value> {
        self.0.note(json!(["cancel_model_download", model_id]));
        Ok(model_status(model_id))
    }

    async fn remove_model(&self, model_id: &str) -> Outcome<Value> {
        self.0.note(json!(["remove_model", model_id]));
        Ok(model_status(model_id))
    }
}

impl ProviderSecrets for Fakes {
    fn installed(&self) -> bool {
        true
    }

    fn secret(&self, name: &str) -> Option<String> {
        self.0.get("secrets").get(name).and_then(Value::as_str).map(str::to_owned)
    }

    fn set_secrets(&self, changes: &[(String, Option<String>)]) -> Result<(), SecretsFailure> {
        let noted: Vec<Value> = changes.iter().map(|(name, value)| json!([name, value])).collect();
        self.0.note(json!(["set_secrets", noted]));
        if self.0.get("secretsFailure") == "too-large" && changes.iter().any(|(_, value)| value.is_some()) {
            return Err(SecretsFailure::TooLarge);
        }
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(secrets) = state.get_mut("secrets").and_then(Value::as_object_mut) else { return Ok(()) };
        for (name, value) in changes {
            match value {
                Some(value) => secrets.insert(name.clone(), json!(value)),
                None => secrets.remove(name),
            };
        }
        Ok(())
    }
}

#[async_trait]
impl BrowserControl for Fakes {
    async fn close_all(&self) -> Outcome<()> {
        self.0.note(json!(["close_all"]));
        Ok(())
    }

    async fn apply_agent_tab_limit(&self) -> Outcome<()> {
        self.0.note(json!(["apply_agent_tab_limit"]));
        Ok(())
    }
}

impl UserBrowsing for Fakes {
    fn clear(&self) {
        self.0.note(json!(["clear"]));
    }
}

#[async_trait]
impl SignalFetch for Fakes {
    async fn measure_once(&self, url: &str) -> Result<Duration, String> {
        self.0.note(json!(["fetch", url]));
        let status = self.0.get("signalFetchStatus").as_u64().unwrap_or(200);
        if (200..300).contains(&status) { Ok(Duration::ZERO) } else { Err(format!("Signal health answered {status}.")) }
    }
}

/// The data folder, ids and times of a run in the form of the recorder (`normalize` of record-host-admin.ts).
struct Normalizer {
    folders: Vec<String>,
    ids: Vec<String>,
    started: i64,
    uuid: Regex,
    iso: Regex,
}

impl Normalizer {
    fn new(folder: &Path, started: i64) -> Self {
        let mut folders = vec![folder.display().to_string()];
        if let Ok(real) = folder.canonicalize() {
            folders.insert(0, real.display().to_string());
        }
        Self {
            folders,
            ids: Vec::new(),
            started,
            uuid: Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap(),
            iso: Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z").unwrap(),
        }
    }

    fn apply(&mut self, value: &Value) -> Value {
        let mut text = value.to_string();
        for folder in &self.folders {
            text = text.replace(folder.as_str(), "<data>");
        }
        let ids = &mut self.ids;
        let text = self.uuid.replace_all(&text, |found: &regex::Captures<'_>| {
            let id = found[0].to_owned();
            if !ids.contains(&id) {
                ids.push(id.clone());
            }
            format!("$id{}", ids.iter().position(|known| *known == id).unwrap_or(0))
        });
        let started = self.started;
        let text = self.iso.replace_all(&text, |found: &regex::Captures<'_>| {
            let time = found[0].to_owned();
            match codebot_workflows::jsdate::parse_local(&time) {
                Some(ms) if ms >= started - 1000 => "<now>".to_owned(),
                _ => time,
            }
        });
        serde_json::from_str(&text).expect("normalized JSON")
    }
}

/// Equal with the keys in the same order, as the JSON texts of the two apps.
fn same(actual: &Value, expected: &Value) -> bool {
    serde_json::to_string(actual).ok() == serde_json::to_string(expected).ok()
}

fn now_ms() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    i64::try_from(since.as_millis()).unwrap()
}

fn outcome(answer: Outcome<Value>) -> Value {
    match answer {
        Ok(value) => json!({ "result": js_order(value) }),
        Err(Failure { message, reference, .. }) => json!({ "error": { "message": message, "reference": reference } }),
    }
}

fn files(folder: &Path) -> Value {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect();
    names.sort();
    let mut files = Map::new();
    for name in names {
        files.insert(name.clone(), json!(std::fs::read_to_string(folder.join(&name)).unwrap_or_default()));
    }
    Value::Object(files)
}

#[cfg(unix)]
fn set_mode(folder: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
}

async fn replay(case: &Value) -> Vec<String> {
    let name = case["name"].as_str().unwrap_or_default();
    let folder = tempfile::Builder::new().prefix("host-admin-replay-").tempdir().unwrap();
    let started = now_ms();
    for (file, text) in case["inputFiles"].as_object().into_iter().flatten() {
        std::fs::write(folder.path().join(file), text.as_str().unwrap_or_default()).unwrap();
    }
    let world = Arc::new(World { state: Mutex::new(case["state"].clone()), calls: Mutex::default() });
    let fakes = Fakes(Arc::clone(&world));
    let services = AppServices::not_ready();
    services.install_agents(Arc::new(fakes.clone()));
    services.install_host(Arc::new(fakes.clone()));
    services.install_account(Arc::new(fakes.clone()));
    services.install_servers(Arc::new(fakes.clone()));
    let mut config = HostAdminConfig::new(folder.path(), services);
    let zone = case["state"]["systemTimezone"].as_str().unwrap_or("UTC").to_owned();
    config.system_timezone = Some(Arc::new(move || zone.clone()));
    let events = Arc::clone(&world);
    config.events = Some(Arc::new(move |event: &str, value: Value| events.note(json!(["event", event, value]))));
    config.signal_fetch = Some(Arc::new(fakes.clone()));
    let admin = Arc::new(HostAdmin::new(config));
    admin.set_voice(Arc::new(fakes.clone()));
    admin.set_secrets(Arc::new(fakes.clone()));
    admin.set_browser(Arc::new(fakes.clone()));
    admin.set_user_browsing(Arc::new(fakes.clone()));
    #[cfg(unix)]
    if case["readOnly"] == true {
        set_mode(folder.path(), 0o500);
    }
    let mut normalize = Normalizer::new(folder.path(), started);
    let mut problems = Vec::new();
    for (index, step) in case["steps"].as_array().into_iter().flatten().enumerate() {
        world.take_calls();
        let channel = step["channel"].as_str().unwrap_or_default();
        let answer = outcome(admin.call(channel, &step["params"]).await);
        let calls = Value::Array(world.take_calls());
        let actual = normalize.apply(&json!({ "outcome": answer, "calls": calls }));
        let mut expected = Map::new();
        for key in ["result", "error"] {
            if let Some(value) = step.get(key) {
                expected.insert(key.into(), value.clone());
            }
        }
        let expected = json!({ "outcome": expected, "calls": step["calls"] });
        if !same(&actual, &expected) {
            problems.push(format!(
                "{name} / step {index} {channel} {}\n  expected {expected}\n  actual   {actual}",
                step["params"]
            ));
        }
    }
    #[cfg(unix)]
    set_mode(folder.path(), 0o700);
    let actual = normalize.apply(&files(folder.path()));
    if !same(&actual, &case["files"]) {
        problems.push(format!("{name} / files\n  expected {}\n  actual   {actual}", case["files"]));
    }
    problems
}

#[cfg_attr(windows, ignore = "Windows file modes and access rules differ")]
#[tokio::test(flavor = "multi_thread")]
async fn the_recorded_electron_cases() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/host-admin-cases.json");
    let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(!cases.is_empty());
    let mut problems = Vec::new();
    for case in &cases {
        problems.extend(replay(case).await);
    }
    assert!(problems.is_empty(), "{} differences:\n{}", problems.len(), problems.join("\n"));
}

#[test]
fn the_recorded_member_audit_changes() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/member-audit-cases.json");
    let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(!cases.is_empty());
    for case in &cases {
        let before = case["before"].as_array().cloned().unwrap_or_default();
        let after = case["after"].as_array().cloned().unwrap_or_default();
        let changes: Vec<Value> = codebot_host_admin::access::member_audit_changes(&before, &after)
            .into_iter()
            .map(|(change, at)| json!({ "change": change, "at": at }))
            .collect();
        assert_eq!(Value::Array(changes), case["changes"], "{case}");
    }
}
