//! `AcpRegistry` of `src/main/acp-registry.ts`: the installed records (`<userData>/acp-registry/installed.json`), the
//! search, and install, cancel and remove of registry agents as custom agents.
//!
//! An install runs in its own task to the end, as in Electron (the IPC call does not cancel it). `cancel` stops it
//! until the commit starts; the commit (record, custom agent save, rollback on failure) always ends.
use super::catalog::{distributions, entry_json};
use crate::channels::local_model_servers::contract::js_slice;
use codebot_provider_admin::texts::text;
use codebot_services::custom_agents::{EnvInput, SaveInput, is_new_custom_agent_id};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub type Boxed<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// `RegistryPrepared`.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// `catalog()`: the registry entries (`RegistryAgent` JSON).
pub type CatalogSource = Arc<dyn Fn() -> Boxed<Result<Vec<Value>, String>> + Send + Sync>;
/// `prepare(entry, distribution, folder)`; the token is cancelled when the install is.
pub type Prepare = Arc<dyn Fn(Value, String, PathBuf, CancellationToken) -> Boxed<Result<Prepared, String>> + Send + Sync>;
/// `withRuntimeRemoval(customAgentIds, operation)`.
pub type RuntimeRemoval = Arc<dyn Fn(Vec<String>, Boxed<Result<(), String>>) -> Boxed<Result<(), String>> + Send + Sync>;

/// `CustomAgentChanges`: what the registry uses of the custom agents.
pub trait Agents: Send + Sync {
    /// `list()`: the summaries (`id`, `name`, `command`, `args`, `envNames`, `usagePrompt`).
    fn list(&self) -> Boxed<Vec<Value>>;
    /// `saveIfUnchanged(input, expected)`: `CustomAgentResult`.
    fn save_if_unchanged(&self, input: SaveInput, expected: Option<Value>) -> Boxed<Result<Value, String>>;
    /// `remove(id)`: `CustomAgentResult`.
    fn remove(&self, id: String) -> Boxed<Result<Value, String>>;
}

pub struct Options {
    /// The user data folder: the registry keeps `acp-registry/` in it.
    pub directory: PathBuf,
    pub agents: Arc<dyn Agents>,
    pub catalog: CatalogSource,
    pub prepare: Prepare,
    pub runtime_removal: RuntimeRemoval,
    /// `registryTarget()`.
    pub target: String,
}

/// `withRuntimeRemoval` when the agent service has none: the operation alone.
pub fn removal_alone() -> RuntimeRemoval {
    Arc::new(|_, operation| operation)
}

struct Operation {
    abort: watch::Sender<bool>,
    committing: bool,
    done: watch::Receiver<bool>,
}

#[derive(Default)]
struct State {
    active: HashMap<String, Operation>,
    removing: HashSet<String>,
    /// `#status`: in the order of the first entry of each id (a `Map`).
    status: Vec<(String, Value)>,
}

pub struct AcpRegistry {
    root: PathBuf,
    options: Options,
    state: Mutex<State>,
    gate: tokio::sync::Mutex<()>,
    me: Weak<AcpRegistry>,
}

fn failure_text(key: &str) -> String {
    text(&format!("error.provider.{key}"))
}

fn is_generation(value: &Value) -> bool {
    value.as_str().is_some_and(|text| text.len() == 36 && text.bytes().all(|c| matches!(c, b'a'..=b'f' | b'0'..=b'9' | b'-')))
}

/// The `Installed` schema.
fn is_record(value: &Value) -> bool {
    value.as_object().is_some_and(|record| {
        let string = |key: &str| record.get(key).is_some_and(Value::is_string);
        string("registryId")
            && string("customAgentId")
            && string("version")
            && matches!(record.get("distribution").and_then(Value::as_str), Some("binary" | "npx" | "uvx"))
            && record.get("removed").is_none_or(Value::is_boolean)
            && record.get("generation").is_some_and(is_generation)
            && string("command")
    })
}

fn bound(record: &Value, agents: &[Value]) -> bool {
    agents.iter().any(|agent| agent["id"] == record["customAgentId"] && agent["command"] == record["command"])
}

/// `redactText(message)` after the env values of the distribution (4 or more characters) are masked.
fn masked(message: &str, entry: &Value, distribution: &str) -> String {
    let targets: Vec<&Value> = match distribution {
        "binary" => entry["distribution"]["binary"].as_object().map_or_else(Vec::new, |targets| targets.values().collect()),
        kind => vec![&entry["distribution"][kind]],
    };
    let mut message = message.to_owned();
    for target in targets {
        for secret in target["env"].as_object().into_iter().flat_map(|env| env.values()).filter_map(Value::as_str) {
            if secret.encode_utf16().count() >= 4 {
                message = message.replace(secret, "\u{2022}\u{2022}\u{2022}");
            }
        }
    }
    codebot_runtime::redaction::redact_text(&message)
}

impl AcpRegistry {
    pub fn new(options: Options) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            root: options.directory.join("acp-registry"),
            options,
            state: Mutex::default(),
            gate: tokio::sync::Mutex::new(()),
            me: me.clone(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn set_status(&self, registry_id: &str, state: &str, message: Option<String>) {
        let value = json!({ "registryId": registry_id, "state": state, "message": message });
        let mut locked = self.lock();
        match locked.status.iter_mut().find(|(id, _)| id == registry_id) {
            Some((_, current)) => *current = value,
            None => locked.status.push((registry_id.to_owned(), value)),
        }
    }

    fn delete_status(&self, registry_id: &str) {
        self.lock().status.retain(|(id, _)| id != registry_id);
    }

    /// `#records()`.
    pub async fn records(&self) -> Result<Vec<Value>, String> {
        let path = self.root.join("installed.json");
        let read = tokio::task::spawn_blocking(move || std::fs::read_to_string(path)).await.map_err(|error| error.to_string())?;
        let source = match read {
            Ok(source) => source,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.to_string()),
        };
        match serde_json::from_str::<Value>(&source) {
            Ok(Value::Array(records)) if records.iter().all(is_record) => Ok(records),
            _ => Err(failure_text("registryInvalid")),
        }
    }

    /// `#write(records)`: a new file in place of the old one.
    async fn write(&self, records: Vec<Value>) -> Result<(), String> {
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            create_private_dir(&root)?;
            let temporary = root.join(format!("installed-{}.tmp", uuid::Uuid::new_v4()));
            let written = write_private(&temporary, Value::Array(records).to_string().as_bytes())
                .and_then(|()| std::fs::rename(&temporary, root.join("installed.json")));
            let _ = std::fs::remove_file(&temporary);
            written
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
    }

    /// `listInstalled()`.
    pub async fn list_installed(&self) -> Result<Value, String> {
        let agents = self.options.agents.list().await;
        let records = self.records().await?;
        Ok(Value::Array(
            records
                .iter()
                .filter(|record| record.get("removed") != Some(&Value::Bool(true)) && bound(record, &agents))
                .map(|record| {
                    json!({
                        "registryId": record["registryId"],
                        "customAgentId": record["customAgentId"],
                        "version": record["version"],
                        "distribution": record["distribution"],
                    })
                })
                .collect(),
        ))
    }

    /// `search(query)`.
    pub async fn search(&self, query: &str) -> Result<Value, String> {
        let installed = self.list_installed().await?;
        let entries = (self.options.catalog)().await?;
        let agents = self.options.agents.list().await;
        let bindings: Vec<Value> = self.records().await?.into_iter().filter(|record| bound(record, &agents)).collect();
        let needle = codebot_provider_admin::versions::js_trim(query).to_lowercase();
        let installed = installed.as_array().cloned().unwrap_or_default();
        Ok(Value::Array(
            entries
                .iter()
                .filter(|entry| {
                    let text = format!(
                        "{} {} {}",
                        entry["name"].as_str().unwrap_or_default(),
                        entry["id"].as_str().unwrap_or_default(),
                        entry["description"].as_str().unwrap_or_default()
                    );
                    needle.is_empty() || text.to_lowercase().contains(&needle)
                })
                .map(|entry| {
                    let local = installed.iter().find(|record| record["registryId"] == entry["id"]);
                    let binding = bindings.iter().find(|record| record["registryId"] == entry["id"]);
                    let custom = local.or(binding).map(|record| &record["customAgentId"]);
                    entry_json(entry, &self.options.target, local.map(|record| &record["version"]), custom)
                })
                .collect(),
        ))
    }

    /// `status()`.
    pub fn status(&self) -> Value {
        Value::Array(self.lock().status.iter().map(|(_, value)| value.clone()).collect())
    }

    /// `cancel(registryId)`: stops an install that has not started its commit.
    pub fn cancel(&self, registry_id: &str) {
        if let Some(operation) = self.lock().active.get(registry_id).filter(|operation| !operation.committing) {
            let _ = operation.abort.send(true);
        }
    }

    /// `close()`: cancels the installs and waits for each to end.
    pub async fn close(&self) {
        let waits: Vec<watch::Receiver<bool>> = {
            let state = self.lock();
            for operation in state.active.values().filter(|operation| !operation.committing) {
                let _ = operation.abort.send(true);
            }
            state.active.values().map(|operation| operation.done.clone()).collect()
        };
        for mut done in waits {
            let _ = done.wait_for(|done| *done).await;
        }
    }

    /// `install(input)`: `CustomAgentResult`.
    pub async fn install(&self, input: InstallInput) -> Result<Value, String> {
        let Some(this) = self.me.upgrade() else { return Err(failure_text("registryInstallFailed")) };
        let (abort, aborted) = watch::channel(false);
        let (finished, done) = watch::channel(false);
        {
            let mut state = self.lock();
            if state.active.contains_key(&input.registry_id) || state.removing.contains(&input.registry_id) {
                return Err(failure_text("registryBusy"));
            }
            state.active.insert(input.registry_id.clone(), Operation { abort, committing: false, done });
        }
        self.set_status(&input.registry_id, "installing", None);
        let task = tokio::spawn(async move {
            let registry_id = input.registry_id.clone();
            let outcome = this.install_version(input, aborted.clone()).await;
            match &outcome {
                Ok(_) => this.delete_status(&registry_id),
                Err(_) if *aborted.borrow() => this.delete_status(&registry_id),
                Err(message) => this.set_status(&registry_id, "failed", Some(codebot_runtime::redaction::redact_text(message))),
            }
            this.lock().active.remove(&registry_id);
            let _ = finished.send(true);
            outcome
        });
        task.await.unwrap_or_else(|_| Err(failure_text("registryInstallFailed")))
    }

    /// Runs `step` unless the install is cancelled first.
    async fn unless_cancelled<T>(aborted: &watch::Receiver<bool>, step: impl Future<Output = Result<T, String>>) -> Result<T, String> {
        let mut aborted = aborted.clone();
        tokio::select! {
            biased;
            _ = aborted.wait_for(|aborted| *aborted) => Err(failure_text("registryCancelled")),
            result = step => result,
        }
    }

    /// `#install(input)`.
    async fn install_version(&self, input: InstallInput, aborted: watch::Receiver<bool>) -> Result<Value, String> {
        let checked = Self::unless_cancelled(&aborted, self.checked(&input)).await?;
        let Checked { entry, distribution, old } = checked;
        let generation = uuid::Uuid::new_v4().to_string();
        let folder = self.root.join("versions").join(&generation);
        let made = folder.clone();
        tokio::task::spawn_blocking(move || create_private_dir(&made))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        let cancel = CancellationToken::new();
        let prepare = (self.options.prepare)(entry.clone(), distribution.clone(), folder.clone(), cancel.clone());
        tokio::pin!(prepare);
        let mut abort = aborted.clone();
        // No await inside the `select!` arms: its output (with the receiver's `Ref`) would be held across it.
        let finished = tokio::select! {
            biased;
            _ = abort.wait_for(|aborted| *aborted) => None,
            prepared = &mut prepare => Some(prepared),
        };
        let prepared = match finished {
            Some(prepared) => prepared.map_err(|message| masked(&message, &entry, &distribution)),
            None => {
                // The prepare ends its installer and returns; the install fails as cancelled.
                cancel.cancel();
                let _ = prepare.await;
                Err(failure_text("registryCancelled"))
            }
        };
        let outcome = match prepared {
            Ok(prepared) => self.commit(&input, &entry, &distribution, old, &generation, prepared, &aborted).await,
            Err(message) => Err(message),
        };
        if outcome.is_err() {
            self.drop_folder(&folder).await;
        }
        outcome
    }

    /// The checks of `#install` before the folder is made.
    async fn checked(&self, input: &InstallInput) -> Result<Checked, String> {
        let catalog = (self.options.catalog)().await?;
        let Some(entry) = catalog.into_iter().find(|agent| agent["id"] == input.registry_id.as_str()) else {
            return Err(failure_text("registryMissing"));
        };
        let available = distributions(&entry, &self.options.target);
        let distribution = match &input.distribution {
            Some(kind) => kind.clone(),
            None => available.first().map(|kind| (*kind).to_owned()).unwrap_or_default(),
        };
        if distribution.is_empty() || !available.contains(&distribution.as_str()) {
            return Err(failure_text("registryMissing"));
        }
        let old = self.options.agents.list().await.into_iter().find(|agent| agent["id"] == input.custom_agent_id.as_str());
        if old.is_none() && !is_new_custom_agent_id(&input.custom_agent_id) {
            return Err(failure_text("customAgentIdInvalid"));
        }
        let records = self.records().await?;
        if let Some(old) = &old
            && !records.iter().any(|record| {
                record["registryId"] == entry["id"] && record["customAgentId"] == old["id"] && record["command"] == old["command"]
            })
        {
            return Err(failure_text("registryBindingChanged"));
        }
        Ok(Checked { entry, distribution, old })
    }

    /// The commit: the record, then the custom agent (rolled back when its save fails).
    #[allow(clippy::too_many_arguments)]
    async fn commit(
        &self,
        input: &InstallInput,
        entry: &Value,
        distribution: &str,
        old: Option<Value>,
        generation: &str,
        prepared: Prepared,
        aborted: &watch::Receiver<bool>,
    ) -> Result<Value, String> {
        let name = match (&old, &input.name) {
            (Some(old), _) => old["name"].as_str().unwrap_or_default().to_owned(),
            (None, Some(name)) => name.clone(),
            (None, None) => {
                let trimmed = codebot_provider_admin::versions::js_trim(entry["name"].as_str().unwrap_or_default());
                let base = if trimmed.is_empty() { entry["id"].as_str().unwrap_or_default() } else { trimmed };
                js_slice(base, 80)
            }
        };
        let save = SaveInput {
            id: input.custom_agent_id.clone(),
            name,
            command: prepared.command.clone(),
            args: prepared.args.clone(),
            env: prepared.env.iter().map(|(name, value)| EnvInput { name: name.clone(), value: Some(value.clone()) }).collect(),
            usage_prompt: old.as_ref().and_then(|old| old["usagePrompt"].as_str().map(str::to_owned)),
        };
        let record = json!({
            "registryId": entry["id"],
            "customAgentId": input.custom_agent_id,
            "version": entry["version"],
            "distribution": distribution,
            "generation": generation,
            "command": prepared.command,
        });
        let _gate = self.gate.lock().await;
        {
            let mut state = self.lock();
            if *aborted.borrow() {
                return Err(failure_text("registryCancelled"));
            }
            if let Some(operation) = state.active.get_mut(&input.registry_id) {
                operation.committing = true;
            }
        }
        let mut records = self.records().await?;
        records.push(record.clone());
        self.write(records).await?;
        match self.options.agents.save_if_unchanged(save, old.clone()).await {
            Ok(result) => Ok(result),
            Err(message) => match self.rollback(&record, old, &prepared).await {
                Ok(()) => Err(message),
                Err(failure) => Err(failure),
            },
        }
    }

    /// `#rollback(record, old, prepared)`.
    async fn rollback(&self, record: &Value, old: Option<Value>, prepared: &Prepared) -> Result<(), String> {
        let current = self.options.agents.list().await.into_iter().find(|agent| agent["id"] == record["customAgentId"]);
        if let Some(current) = current.filter(|current| current["command"] == prepared.command.as_str()) {
            match old {
                Some(old) => {
                    let strings = |value: &Value| -> Vec<String> {
                        value.as_array().map_or_else(Vec::new, |items| items.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect())
                    };
                    let input = SaveInput {
                        id: old["id"].as_str().unwrap_or_default().to_owned(),
                        name: old["name"].as_str().unwrap_or_default().to_owned(),
                        command: old["command"].as_str().unwrap_or_default().to_owned(),
                        args: strings(&old["args"]),
                        env: strings(&old["envNames"]).into_iter().map(|name| EnvInput { name, value: None }).collect(),
                        usage_prompt: old["usagePrompt"].as_str().map(str::to_owned),
                    };
                    self.options.agents.save_if_unchanged(input, Some(current)).await?;
                }
                None => {
                    self.options.agents.remove(record["customAgentId"].as_str().unwrap_or_default().to_owned()).await?;
                }
            }
        }
        let records = self.records().await?.into_iter().filter(|candidate| candidate["generation"] != record["generation"]).collect();
        self.write(records).await
    }

    /// The version folder of an install that did not end active, unless a custom agent runs a file in it.
    async fn drop_folder(&self, folder: &Path) {
        let agents = self.options.agents.list().await;
        let prefix = folder.to_string_lossy().into_owned();
        let used = agents.iter().any(|agent| {
            let command = agent["command"].as_str().unwrap_or_default();
            command.starts_with(&format!("{prefix}/")) || command.starts_with(&format!("{prefix}\\"))
        });
        if !used {
            let folder = folder.to_path_buf();
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(folder)).await;
        }
    }

    /// `uninstall(registryId)`: marks the records removed and deletes their version folders; the custom agents stay.
    pub async fn uninstall(&self, registry_id: &str) -> Result<(), String> {
        let busy = || failure_text("registryRemoveBusy");
        if self.lock().active.contains_key(registry_id) {
            return Err(busy());
        }
        let Some(this) = self.me.upgrade() else { return Err(busy()) };
        let registry_id = registry_id.to_owned();
        // To the end, as Electron's `Effect.uninterruptible`.
        let task = tokio::spawn(async move {
            let _gate = this.gate.lock().await;
            {
                let mut state = this.lock();
                if state.active.contains_key(&registry_id) {
                    return Err(busy());
                }
                state.removing.insert(registry_id.clone());
            }
            let outcome = this.remove_records(&registry_id).await;
            this.lock().removing.remove(&registry_id);
            outcome
        });
        task.await.unwrap_or_else(|error| Err(error.to_string()))
    }

    async fn remove_records(self: &Arc<Self>, registry_id: &str) -> Result<(), String> {
        let records = self.records().await?;
        let removed: Vec<Value> = records.iter().filter(|record| record["registryId"] == registry_id).cloned().collect();
        let ids = removed.iter().map(|record| record["customAgentId"].as_str().unwrap_or_default().to_owned()).collect();
        let this = Arc::clone(self);
        let registry_id = registry_id.to_owned();
        let operation: Boxed<Result<(), String>> = Box::pin(async move {
            for record in &removed {
                let folder = this.root.join("versions").join(record["generation"].as_str().unwrap_or_default());
                tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&folder) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
                    _ => Ok(()),
                })
                .await
                .map_err(|error| error.to_string())??;
            }
            let next = records
                .into_iter()
                .map(|mut record| {
                    if record["registryId"] == registry_id.as_str() {
                        record["removed"] = Value::Bool(true);
                    }
                    record
                })
                .collect();
            this.write(next).await
        });
        (self.options.runtime_removal)(ids, operation).await
    }
}

struct Checked {
    entry: Value,
    distribution: String,
    old: Option<Value>,
}

/// `AcpRegistryInstallInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct InstallInput {
    pub registry_id: String,
    pub custom_agent_id: String,
    pub name: Option<String>,
    pub distribution: Option<String>,
}

impl InstallInput {
    pub fn to_json(&self) -> Value {
        let mut value = json!({ "registryId": self.registry_id, "customAgentId": self.custom_agent_id });
        if let Some(name) = &self.name {
            value["name"] = json!(name);
        }
        if let Some(distribution) = &self.distribution {
            value["distribution"] = json!(distribution);
        }
        value
    }
}

/// `mkdir(path, { recursive: true, mode: 0o700 })`.
pub fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// `writeFile(path, bytes, { mode: 0o600 })`.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(path)?, bytes)
}

// ---- the parsers of `acp-registry-boundary.ts` -----------------------------------------------------------------

/// `parseRegistryId(value)`: `/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/u`.
pub fn parse_registry_id(value: &Value) -> Result<String, String> {
    let valid = value.as_str().is_some_and(|text| {
        let mut chars = text.chars();
        chars.next().is_some_and(|first| first.is_ascii_alphanumeric())
            && text.chars().count() <= 128
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    });
    if !valid {
        return Err("Invalid registry agent ID.".to_owned());
    }
    Ok(value.as_str().unwrap_or_default().to_owned())
}

/// `parseRegistryQuery(value)`.
pub fn parse_registry_query(value: &Value) -> Result<String, String> {
    match value.as_str() {
        Some(text) if text.encode_utf16().count() <= 256 => Ok(text.to_owned()),
        _ => Err("Invalid registry search.".to_owned()),
    }
}

/// `parseRegistryInstall(value)`.
pub fn parse_registry_install(value: &Value) -> Result<InstallInput, String> {
    let invalid = || "Invalid registry installation request.".to_owned();
    let record = value.as_object().ok_or_else(invalid)?;
    let custom_agent_id = record
        .get("customAgentId")
        .and_then(Value::as_str)
        .filter(|id| codebot_services::custom_agents::is_custom_agent_id(id))
        .ok_or_else(invalid)?;
    let name = match record.get("name") {
        None => None,
        Some(Value::String(name))
            if !codebot_provider_admin::versions::js_trim(name).is_empty() && name.encode_utf16().count() <= 80 =>
        {
            Some(name.clone())
        }
        Some(_) => return Err(invalid()),
    };
    let distribution = match record.get("distribution") {
        None => None,
        Some(Value::String(kind)) if matches!(kind.as_str(), "binary" | "npx" | "uvx") => Some(kind.clone()),
        Some(_) => return Err(invalid()),
    };
    Ok(InstallInput {
        registry_id: parse_registry_id(record.get("registryId").unwrap_or(&Value::Null))?,
        custom_agent_id: custom_agent_id.to_owned(),
        name,
        distribution,
    })
}
