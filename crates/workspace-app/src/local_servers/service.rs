//! `LocalServers` (`src/main/local-servers/local-servers.ts`): the servers on this computer, each a child process of
//! this app (the headless local server of `crates/local-server`). It keeps their list ([`LocalServerRegistry`]),
//! starts each child with its own data folder, waits for its READY line, pins its identity, joins it as a remote
//! server, publishes it to the signed-in account, answers its member and marketplace requests, restarts it when it
//! stops (at most 3 times in 10 minutes, 5 s apart), renews its session every 7 days and stops it with the app.
//!
//! The other parts of the app are ports ([`LocalServersOptions`]), so the core gives the real ones and the tests fakes:
//! the remote server manager, the account, the secret cipher, the process start, the trash and the log.
//!
//! JavaScript runs one thing at a time; here the state is behind one lock that is never held across an `await`, and
//! "is this still the same child" (`this.#running.get(id) === running`) compares the [`RunningChild`] by pointer.
use super::lines::{self, ChildSettings};
use super::registry::{self, IdentityChange, LocalServerRegistry, StoredLocalServer};
use base64::Engine;
use codebot_local_server::protocol::{self as protocol, MEMBERS_REQUEST, OWNER_USERNAME, Ready};
use codebot_team_webrtc::relay::RelayAddress;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;
use tokio::time::Instant;

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// `LOCAL_SERVER_LIMIT`.
pub const LOCAL_SERVER_LIMIT: usize = 5;
const READY_TIMEOUT: Duration = Duration::from_secs(90);
pub const STOP_GRACE: Duration = Duration::from_millis(6_000);
const RESTART_DELAY: Duration = Duration::from_secs(5);
const RESTART_WINDOW: Duration = Duration::from_millis(10 * 60_000);
const RESTART_LIMIT: usize = 3;
const SESSION_RENEW_AFTER: Duration = Duration::from_millis(7 * 24 * 60 * 60_000);
const SESSION_CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
const DELETE_TIMEOUT: Duration = Duration::from_secs(60);
/// The times between two tries to register the servers when the account does not answer.
const PUBLISH_RETRIES: [Duration; 4] =
    [Duration::from_secs(30), Duration::from_secs(60), Duration::from_secs(5 * 60), Duration::from_secs(15 * 60)];
pub const PROVIDER_HOMES_FOLDER: &str = "provider-homes";

/// `error.remote.localServerNotStarted`.
pub const TEXT_NOT_STARTED: &str = "The server on this computer did not start. Try again. If it does not start, restart CodeBot on this computer.";
/// `error.remote.localServerNotFound`.
pub const TEXT_NOT_FOUND: &str = "This server is not on this computer.";
/// `error.remote.localServerAccountRemovalFailed`.
pub const TEXT_ACCOUNT_REMOVAL_FAILED: &str = "The server is deleted on its computer, but the account still lists it. Delete it again to remove it from the account.";
pub const TEXT_DELETE_TIMEOUT: &str = "The server is not deleted yet. CodeBot still tries to delete it. If you still see the server in a minute, delete it again.";
/// `error.remote.identityNotVerified`.
pub const TEXT_IDENTITY_NOT_VERIFIED: &str = "The server identity could not be verified.";
/// `error.team.requestFailed`.
pub const TEXT_REQUEST_FAILED: &str = "Request failed.";

/// The remote server manager as `LocalServers` uses it.
pub trait ServersPort: Send + Sync {
    fn set_this_computer_servers(&self, server_ids: Vec<String>);
    fn set_registered_this_computer_servers(&self, server_ids: Vec<String>);
    /// `attachLocalServer(input)`: the `ServerSummary` of the joined server.
    fn attach_local_server(&self, input: Value) -> Fut<'_, Result<Value, String>>;
    fn detach_local_server(&self, server_id: String, forget: bool) -> Fut<'_, Result<(), String>>;
}

/// `LocalServerAccount`.
pub trait AccountPort: Send + Sync {
    /// The signed-in user's id, `None` when signed out.
    fn account_id(&self) -> Fut<'_, Option<String>>;
    fn register(&self, input: Value) -> Fut<'_, Result<(), String>>;
    /// The machine token of a registered host.
    fn credential(&self, host_id: String) -> Fut<'_, Option<String>>;
    fn list_members(&self, host_id: String) -> Fut<'_, Result<Vec<Value>, String>>;
    /// `removeOwnedRemoteHost`, a host the account no longer has counting as removed.
    fn remove(&self, host_id: String) -> Fut<'_, Result<(), String>>;
    /// `new URL(centralAuth.resolveApiUrl("/")).origin`.
    fn api_origin(&self) -> Fut<'_, String>;
    fn request_authorized(&self, path: String, init: Value) -> Fut<'_, Result<Value, String>>;
    fn download_authorized(&self, path: String) -> Fut<'_, Result<Vec<u8>, String>>;
}

/// The secret cipher (`safeStorageCipher`).
pub trait CipherPort: Send + Sync {
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, String>;
    fn decrypt(&self, bytes: &[u8]) -> Result<String, String>;
}

/// What happens to a child: an output line (without its `\n`) or its end (`exit` of a Node child).
#[derive(Debug, Clone, PartialEq)]
pub enum ChildEvent {
    Line(String),
    Exit { code: Option<i32>, signal: Option<String> },
}

/// How a child starts.
#[derive(Debug, Clone, PartialEq)]
pub struct SpawnSpec {
    pub executable: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// The descriptor of the control lines: 0 (stdin) or, on Windows, 3.
    pub control_fd: u8,
}

/// A started child. Writes, the end of the input and the signals go out in the order they are given.
pub trait ChildProcess: Send + Sync {
    fn pid(&self) -> Option<u32>;
    fn write(&self, data: String);
    fn end_input(&self);
    /// `SIGTERM` or `SIGKILL`.
    fn kill(&self, signal: &'static str);
}

pub trait SpawnPort: Send + Sync {
    fn spawn(
        &self,
        spec: SpawnSpec,
        events: mpsc::UnboundedSender<ChildEvent>,
    ) -> Result<Arc<dyn ChildProcess>, String>;
}

/// The log of `LocalServers` (`log.info`, `log.warn(message, detail)`).
pub trait LogPort: Send + Sync {
    fn info(&self, message: &str);
    fn warn(&self, message: &str, detail: Option<Value>);
    /// `registerSecretValue(value)` of `@codebot/logging`: the app's process-wide redaction (the shell:
    /// `codebot_runtime::redaction::register_secret_value(value, false)`). Called with the server secret at each start
    /// and the machine token before it is published (`local-servers.ts:644`, `:587`).
    fn register_secret(&self, _value: &str) {}
}

/// The trash, the ids, the secret and the clock of the dates.
pub trait SystemPort: Send + Sync {
    fn trash(&self, path: PathBuf) -> Fut<'_, Result<(), String>>;
    /// `randomUUID()`.
    fn uuid(&self) -> String;
    /// `randomBytes(32).toString("base64url")`.
    fn secret(&self) -> String;
    /// `new Date().toISOString()`.
    fn now_iso(&self) -> String;
}

/// Where a child reaches the page of this app for its connections (`codebot_team_webrtc::relay::app_address`).
pub type PagesPort = Arc<dyn Fn() -> Fut<'static, Option<RelayAddress>> + Send + Sync>;

/// `LocalServersOptions`.
pub struct LocalServersOptions {
    pub registry_path: PathBuf,
    pub user_data_root: PathBuf,
    pub agent_root: PathBuf,
    pub runtime_root: PathBuf,
    /// The executable and its first arguments (`--user-data-dir=<folder>` follows).
    pub executable: String,
    pub args: Vec<String>,
    /// The variables of this process, in order (the child gets them as `childEnvironment` filters them).
    pub parent_env: Vec<(String, String)>,
    pub windows: bool,
    pub servers: Arc<dyn ServersPort>,
    pub account: Arc<dyn AccountPort>,
    pub cipher: Arc<dyn CipherPort>,
    pub spawn: Arc<dyn SpawnPort>,
    pub log: Arc<dyn LogPort>,
    pub system: Arc<dyn SystemPort>,
    pub pages: PagesPort,
}

/// `RunningChild`.
pub struct RunningChild {
    process: Arc<dyn ChildProcess>,
    stopping: AtomicBool,
    exited: watch::Receiver<bool>,
}

type StartResult = Result<Option<Value>, String>;

#[derive(Default)]
struct State {
    running: HashMap<String, Arc<RunningChild>>,
    exits: HashMap<String, Vec<Instant>>,
    restart_pending: HashSet<String>,
    starts: HashMap<String, watch::Receiver<Option<StartResult>>>,
    /// In the order the servers first reported (a JS `Map`).
    working: Vec<(String, Vec<Value>)>,
    ready: HashMap<String, Ready>,
    /// In the order they were published (a JS `Set`).
    published: Vec<String>,
    published_account_id: Option<String>,
    /// How many tries to register failed in a row, and whether the next one waits.
    publish_failures: usize,
    publish_waits: bool,
    member_reads: HashMap<String, bool>,
    stopped: bool,
    background: Vec<AbortHandle>,
}

/// One server on this computer as `list()` gives it.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalServerListing {
    pub server_id: String,
    pub name: String,
    pub published: bool,
}

pub struct LocalServers {
    options: LocalServersOptions,
    registry: LocalServerRegistry,
    state: Mutex<State>,
    /// `#accountSteps`: one account step at a time.
    account_steps: tokio::sync::Mutex<()>,
}

fn same(a: Option<&Arc<RunningChild>>, b: &Arc<RunningChild>) -> bool {
    a.is_some_and(|a| Arc::ptr_eq(a, b))
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `pathExists`: a missing path is `false`; another error fails.
fn path_exists(path: &Path) -> Result<bool, String> {
    match std::fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

fn error_detail(text: &str) -> Option<Value> {
    Some(Value::String(text.to_owned()))
}

impl LocalServers {
    pub fn new(options: LocalServersOptions) -> Arc<Self> {
        let registry = LocalServerRegistry::new(options.registry_path.clone());
        Arc::new(Self {
            options,
            registry,
            state: Mutex::new(State::default()),
            account_steps: tokio::sync::Mutex::new(()),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn current(&self, id: &str) -> Option<Arc<RunningChild>> {
        self.state().running.get(id).cloned()
    }

    fn is_current(&self, id: &str, running: &Arc<RunningChild>) -> bool {
        same(self.state().running.get(id), running)
    }

    /// `workingAgents()`.
    pub fn working_agents(&self) -> Vec<Value> {
        self.state().working.iter().flat_map(|(_, agents)| agents.clone()).collect()
    }

    /// `pids()`.
    pub fn pids(&self) -> HashSet<u32> {
        self.state().running.values().filter_map(|running| running.process.pid()).collect()
    }

    /// `list()`: `{ servers, limit }`.
    pub fn list(&self) -> (Vec<LocalServerListing>, usize) {
        let state = self.state();
        let servers = self
            .registry
            .servers()
            .into_iter()
            .filter_map(|entry| {
                let server_id = entry.server_id.clone()?;
                Some(LocalServerListing {
                    server_id,
                    name: state.ready.get(&entry.id).map(|ready| ready.server_name.clone()).unwrap_or(entry.name),
                    published: state.published.contains(&entry.id),
                })
            })
            .collect();
        (servers, LOCAL_SERVER_LIMIT)
    }

    fn paths(&self, entry: &StoredLocalServer) -> (PathBuf, PathBuf) {
        (self.options.user_data_root.join(&entry.id), self.options.agent_root.join(&entry.id))
    }

    /// `#announce()`.
    fn announce(&self) {
        let mut ids: Vec<String> = self.registry.servers().into_iter().filter_map(|entry| entry.server_id).collect();
        ids.extend(self.registry.removed_host_ids());
        self.options.servers.set_this_computer_servers(ids);
    }

    /// `#announcePublished()`.
    fn announce_published(&self) {
        let published = self.state().published.clone();
        let ids = self
            .registry
            .servers()
            .into_iter()
            .filter(|entry| published.contains(&entry.id))
            .filter_map(|entry| entry.server_id)
            .collect();
        self.options.servers.set_registered_this_computer_servers(ids);
    }

    fn unpublish_locked(state: &mut State, id: &str) -> bool {
        let before = state.published.len();
        state.published.retain(|known| known != id);
        before != state.published.len()
    }

    /// `#send(id, command)`: to the child's control input, unless it is stopping.
    fn send(&self, id: &str, command: &Value) {
        let Some(running) = self.current(id) else { return };
        if running.stopping.load(Ordering::SeqCst) {
            return;
        }
        running.process.write(protocol::format_command(command));
    }

    /// `#background(operation)`: in the scope that `stop()` closes; a failure is logged.
    fn background(self: &Arc<Self>, operation: impl Future<Output = Result<(), String>> + Send + 'static) {
        let this = Arc::clone(self);
        let task = tokio::spawn(async move {
            if let Err(error) = operation.await {
                this.options.log.warn("A server on this computer did not start.", error_detail(&error));
            }
        });
        let mut state = self.state();
        state.background.retain(|handle| !handle.is_finished());
        if state.stopped {
            task.abort();
        } else {
            state.background.push(task.abort_handle());
        }
    }

    /// `load()`.
    pub fn load(&self) {
        if let Err(error) = self.registry.load() {
            self.options.log.warn("The list of servers on this computer is not readable.", error_detail(&error));
        }
        self.announce();
    }

    /// `initialize()`: forgets old connections and starts every server.
    pub async fn initialize(self: &Arc<Self>) {
        for entry in self.registry.servers() {
            if let Some(server_id) = entry.server_id.clone() {
                let _ = self.options.servers.detach_local_server(server_id, false).await;
            }
        }
        for entry in self.registry.servers() {
            self.start_in_background(entry);
        }
    }

    /// `accountChanged()`.
    pub async fn account_changed(self: &Arc<Self>) {
        let _permit = self.account_steps.lock().await;
        if self.state().stopped {
            return;
        }
        let account_id = self.options.account.account_id().await;
        let unpublish = {
            let mut state = self.state();
            match &state.published_account_id {
                Some(published) if Some(published) != account_id.as_ref() => {
                    state.published_account_id = None;
                    Some(std::mem::take(&mut state.published))
                }
                _ => None,
            }
        };
        if let Some(ids) = unpublish {
            for id in &ids {
                if let Some(running) = self.current(id).filter(|running| !running.stopping.load(Ordering::SeqCst)) {
                    running.process.write(protocol::format_command(&json!({ "type": "unpublish" })));
                }
            }
            self.announce_published();
        }
        if account_id.is_none() {
            return;
        }
        self.remove_deleted_hosts().await;
        for entry in self.registry.servers() {
            let running = {
                let state = self.state();
                state.running.get(&entry.id).filter(|_| !state.published.contains(&entry.id)).cloned()
            };
            if let Some(running) = running {
                self.publish_unlocked(&entry, &running).await;
            }
        }
    }

    /// `startStopped(serverId)`: `None` when the server is not on this computer or already runs.
    pub async fn start_stopped(self: &Arc<Self>, server_id: &str) -> Result<Option<Value>, String> {
        let Some(entry) = self.registry.find_by_server_id(server_id) else { return Ok(None) };
        {
            let mut state = self.state();
            if !state.running.contains_key(&entry.id) {
                state.exits.remove(&entry.id);
            }
        }
        self.start_if_stopped(entry).await
    }

    /// `create(name, from)`: a new server; from a device, the account registration is awaited.
    pub async fn create(self: &Arc<Self>, name: &str, from_device: bool) -> Result<Value, String> {
        let server_name = codebot_team::js::js_trim(name).to_owned();
        codebot_team::store::validate_server_name(&server_name).map_err(|error| error.to_string())?;
        if self.registry.servers().len() >= LOCAL_SERVER_LIMIT {
            return Err(registry::text_limit(LOCAL_SERVER_LIMIT));
        }
        let secret = self.options.system.secret();
        let encrypted = self.options.cipher.encrypt(&secret)?;
        let entry = StoredLocalServer {
            id: self.options.system.uuid(),
            name: server_name,
            created_at: self.options.system.now_iso(),
            encrypted_secret: base64::engine::general_purpose::STANDARD.encode(encrypted),
            server_id: None,
            fingerprint: None,
            public_key: None,
        };
        self.registry.add(entry.clone(), LOCAL_SERVER_LIMIT).await?;
        let (user_data, _) = self.paths(&entry);
        let started = match registry::create_private_dir(&user_data.join(PROVIDER_HOMES_FOLDER)) {
            Ok(()) => self.start(&entry, from_device).await,
            Err(error) => Err(error.to_string()),
        };
        if started.is_err()
            && let Err(error) = self.forget(&entry, true).await
        {
            self.options.log.warn("A server that did not start could not be removed.", error_detail(&error));
        }
        started
    }

    fn entry(&self, server_id: &str) -> Result<StoredLocalServer, String> {
        self.registry.find_by_server_id(server_id).ok_or_else(|| TEXT_NOT_FOUND.to_owned())
    }

    /// `restart(serverId)`.
    pub async fn restart(self: &Arc<Self>, server_id: &str) -> Result<(), String> {
        let entry = self.entry(server_id)?;
        self.stop_child(&entry, None).await;
        self.state().exits.remove(&entry.id);
        self.start(&entry, false).await.map(|_| ())
    }

    /// `delete(serverId, from)`.
    pub async fn delete(self: &Arc<Self>, server_id: &str, from_device: bool) -> Result<(), String> {
        let entry = self.registry.find_by_server_id(server_id);
        let removed = self.registry.removed_host_ids();
        if !from_device || !removed.iter().any(|host| host == server_id) || entry.is_some() {
            let entry = self.entry(server_id)?;
            self.forget_in_time(entry, !from_device).await?;
        }
        if !from_device {
            return Ok(());
        }
        {
            let _permit = self.account_steps.lock().await;
            self.remove_deleted_hosts().await;
        }
        if self.registry.removed_host_ids().iter().any(|host| host == server_id) {
            return Err(TEXT_ACCOUNT_REMOVAL_FAILED.to_owned());
        }
        Ok(())
    }

    /// `stop()`: no more starts; the background work ends; every child stops.
    pub async fn stop(self: &Arc<Self>) {
        let background = {
            let mut state = self.state();
            state.stopped = true;
            std::mem::take(&mut state.background)
        };
        for handle in background {
            handle.abort();
        }
        let stops = self.registry.servers().into_iter().map(|entry| {
            let this = Arc::clone(self);
            async move { this.stop_child(&entry, None).await }
        });
        let tasks: Vec<_> = stops.map(tokio::spawn).collect();
        for task in tasks {
            let _ = task.await;
        }
    }

    /// `sendMembers(serverId)`: the account directory to a child (the members of its host changed).
    pub fn send_members(self: &Arc<Self>, server_id: &str) {
        if let Some(entry) = self.registry.find_by_server_id(server_id) {
            self.read_members(&entry.id);
        }
    }

    fn read_members(self: &Arc<Self>, id: &str) {
        let (ready, running) = {
            let mut state = self.state();
            if let Some(again) = state.member_reads.get_mut(id) {
                *again = true;
                return;
            }
            let ready = state.ready.get(id).cloned();
            let running = state.running.get(id).cloned();
            match (ready, running) {
                (Some(ready), Some(running)) if state.published.iter().any(|known| known == id) => {
                    state.member_reads.insert(id.to_owned(), false);
                    (ready, running)
                }
                _ => {
                    drop(state);
                    self.send(id, &json!({ "type": "members-unavailable" }));
                    return;
                }
            }
        };
        let this = Arc::clone(self);
        let id = id.to_owned();
        self.track(async move {
            let command = match this.options.account.list_members(ready.server_id.clone()).await {
                Ok(members) => json!({ "type": "members", "members": members }),
                Err(error) => {
                    this.options
                        .log
                        .warn("The members of a server on this computer did not load.", error_detail(&error));
                    json!({ "type": "members-unavailable" })
                }
            };
            if this.is_current(&id, &running) {
                this.send(&id, &command);
            }
            let again = this.state().member_reads.remove(&id) == Some(true);
            if again {
                this.read_members(&id);
            }
        });
    }

    /// A task in the scope, without the start failure log.
    fn track(self: &Arc<Self>, work: impl Future<Output = ()> + Send + 'static) {
        let task = tokio::spawn(work);
        let mut state = self.state();
        state.background.retain(|handle| !handle.is_finished());
        if state.stopped {
            task.abort();
        } else {
            state.background.push(task.abort_handle());
        }
    }

    fn read_marketplace(
        self: &Arc<Self>,
        id: &str,
        running: &Arc<RunningChild>,
        request: protocol::MarketplaceRequest,
    ) {
        let this = Arc::clone(self);
        let id = id.to_owned();
        let running = Arc::clone(running);
        let host_id = self.state().ready.get(&id).map(|ready| ready.server_id.clone());
        self.track(async move {
            let origin = this.options.account.api_origin().await;
            let read = lines::allowed_marketplace_read(&request, &origin, host_id.as_deref());
            let answer = match read {
                None => {
                    this.options.log.warn(
                        "A server on this computer asked for an account read that is not allowed.",
                        Some(json!({ "method": request.method, "path": request.path })),
                    );
                    json!({ "type": "marketplace", "id": request.id, "error": TEXT_REQUEST_FAILED })
                }
                Some(read) if request.download => match this.options.account.download_authorized(read.path).await {
                    Ok(bytes) => json!({
                        "type": "marketplace",
                        "id": request.id,
                        "bytes": base64::engine::general_purpose::STANDARD.encode(bytes),
                    }),
                    Err(error) => json!({ "type": "marketplace", "id": request.id, "error": error }),
                },
                Some(read) => match this.options.account.request_authorized(read.path, read.init).await {
                    Ok(value) => json!({ "type": "marketplace", "id": request.id, "value": value }),
                    Err(error) => json!({ "type": "marketplace", "id": request.id, "error": error }),
                },
            };
            if this.is_current(&id, &running) {
                this.send(&id, &answer);
            }
        });
    }

    /// `#publishUnlocked(entry, running)`: registers the server for the account and gives the child its machine token.
    async fn publish_unlocked(self: &Arc<Self>, entry: &StoredLocalServer, running: &Arc<RunningChild>) {
        let account_id = self.options.account.account_id().await;
        let (ready, stopped) = {
            let state = self.state();
            (state.ready.get(&entry.id).cloned(), state.stopped)
        };
        let (Some(account_id), Some(ready)) = (account_id, ready) else { return };
        if stopped {
            return;
        }
        let input = json!({
            "hostId": ready.server_id,
            "name": ready.server_name,
            "ownerMembershipId": ready.owner_member_id,
            "devicePublicKey": ready.public_key,
        });
        if let Err(error) = self.options.account.register(input).await {
            self.options
                .log
                .warn("A server on this computer was not registered for the account.", error_detail(&error));
            self.publish_again_later();
            return;
        }
        self.state().publish_failures = 0;
        let Some(machine_token) = self.options.account.credential(ready.server_id.clone()).await else { return };
        let pages = (self.options.pages)().await;
        if self.options.account.account_id().await.as_deref() != Some(account_id.as_str())
            || !self.is_current(&entry.id, running)
        {
            return;
        }
        self.options.log.register_secret(&machine_token);
        let mut command = json!({ "type": "publish", "machineToken": machine_token });
        if let Some(pages) = pages {
            self.options.log.register_secret(&pages.secret);
            command["pages"] = pages.to_value();
        }
        self.send(&entry.id, &command);
        {
            let mut state = self.state();
            if !state.published.contains(&entry.id) {
                state.published.push(entry.id.clone());
            }
            state.published_account_id = Some(account_id);
        }
        self.announce_published();
    }

    /// The account did not take a server (no network at the start, a service that is away): tries again later.
    fn publish_again_later(self: &Arc<Self>) {
        let delay = {
            let mut state = self.state();
            if state.publish_waits {
                return;
            }
            state.publish_waits = true;
            state.publish_failures += 1;
            PUBLISH_RETRIES[(state.publish_failures - 1).min(PUBLISH_RETRIES.len() - 1)]
        };
        let this = Arc::clone(self);
        self.background(async move {
            tokio::time::sleep(delay).await;
            this.state().publish_waits = false;
            this.account_changed().await;
            Ok(())
        });
    }

    /// `#removeDeletedHosts()`: the hosts deleted here are removed from the account, then from the list.
    async fn remove_deleted_hosts(&self) {
        for host_id in self.registry.removed_host_ids() {
            match self.options.account.remove(host_id.clone()).await {
                Ok(()) => match self.registry.forget_removed_host(&host_id).await {
                    Ok(()) => self.announce(),
                    Err(error) => self
                        .options
                        .log
                        .warn("The list of servers on this computer was not saved.", error_detail(&error)),
                },
                Err(error) => self
                    .options
                    .log
                    .warn("A deleted server on this computer was not removed from the account.", error_detail(&error)),
            }
        }
    }

    /// `ownProviderHomes(userData)`: the provider homes of a server, when its folder has `provider-homes`.
    fn own_provider_homes(user_data: &Path) -> Result<Vec<(String, String)>, String> {
        let root = user_data.join(PROVIDER_HOMES_FOLDER);
        let mut homes = Vec::new();
        if !path_exists(&root)? {
            return Ok(homes);
        }
        for (folder, variable) in lines::PROVIDER_HOME_VARIABLES {
            let home = root.join(folder);
            registry::create_private_dir(&home).map_err(|error| error.to_string())?;
            homes.push((variable.to_owned(), path_text(&home)));
        }
        Ok(homes)
    }

    /// `#start(entry, awaitRegistration)`: starts the child and waits until it is ready and joined.
    fn start<'a>(
        self: &'a Arc<Self>,
        entry: &'a StoredLocalServer,
        await_registration: bool,
    ) -> Fut<'a, Result<Value, String>> {
        Box::pin(async move {
            if self.state().stopped {
                return Err(TEXT_NOT_STARTED.to_owned());
            }
            let encrypted = base64::engine::general_purpose::STANDARD
                .decode(&entry.encrypted_secret)
                .map_err(|error| error.to_string())?;
            let secret = self.options.cipher.decrypt(&encrypted)?;
            self.options.log.register_secret(&secret);
            let (user_data, agent_root) = self.paths(entry);
            // `await mkdir(...)` and `ownProviderHomes(...)`: on the blocking threads, as Node does them off the turn.
            let folders = (user_data.clone(), agent_root.clone());
            let provider_homes = tokio::task::spawn_blocking(move || {
                let (user_data, agent_root) = folders;
                registry::create_private_dir(&user_data).map_err(|error| error.to_string())?;
                std::fs::create_dir_all(&agent_root).map_err(|error| error.to_string())?;
                Self::own_provider_homes(&user_data)
            })
            .await
            .map_err(|error| error.to_string())??;
            let env = lines::child_environment(
                self.options.parent_env.iter().cloned(),
                &ChildSettings {
                    name: &entry.name,
                    agent_root: &path_text(&agent_root),
                    runtime_root: &path_text(&self.options.runtime_root),
                    secret: &secret,
                    provider_homes: &provider_homes,
                },
            );
            let mut args = self.options.args.clone();
            args.push(format!("--user-data-dir={}", path_text(&user_data)));
            let spec = SpawnSpec {
                executable: self.options.executable.clone(),
                args,
                env,
                control_fd: if self.options.windows { protocol::CONTROL_FD as u8 } else { 0 },
            };
            let (events, mut received) = mpsc::unbounded_channel();
            let process = match self.options.spawn.spawn(spec, events) {
                Ok(process) => process,
                Err(error) => {
                    self.options.log.warn("A server process on this computer reported an error.", error_detail(&error));
                    return Err(TEXT_NOT_STARTED.to_owned());
                }
            };
            let (exited_sender, exited) = watch::channel(false);
            let running = Arc::new(RunningChild { process, stopping: AtomicBool::new(false), exited });
            self.state().running.insert(entry.id.clone(), Arc::clone(&running));
            let (ready_sender, mut ready_receiver) = watch::channel::<Option<Result<Ready, ()>>>(None);
            let this = Arc::clone(self);
            let child_entry = entry.clone();
            let child = Arc::clone(&running);
            tokio::spawn(async move {
                while let Some(event) = received.recv().await {
                    match event {
                        ChildEvent::Line(line) => {
                            let line = line.strip_suffix('\r').unwrap_or(&line);
                            this.child_line(&child_entry.id, &child, line, &ready_sender);
                        }
                        ChildEvent::Exit { code, signal } => {
                            ready_sender
                                .send_if_modified(|ready| ready.is_none().then(|| *ready = Some(Err(()))).is_some());
                            let _ = exited_sender.send(true);
                            this.exited(&child_entry, &child, code, signal);
                            break;
                        }
                    }
                }
            });
            let joined = async {
                let ready = tokio::time::timeout(READY_TIMEOUT, async {
                    loop {
                        if let Some(result) = ready_receiver.borrow_and_update().clone() {
                            return result;
                        }
                        if ready_receiver.changed().await.is_err() {
                            return Err(());
                        }
                    }
                })
                .await;
                let Ok(Ok(value)) = ready else { return Err(TEXT_NOT_STARTED.to_owned()) };
                let (fingerprint, public_key) = self.pin(entry, &value).await?;
                self.announce();
                let attach = json!({
                    "serverId": value.server_id,
                    "apiUrl": value.api_url,
                    "fingerprint": fingerprint,
                    "publicKey": public_key,
                    "username": OWNER_USERNAME,
                    "password": secret,
                });
                let summary = self.options.servers.attach_local_server(attach.clone()).await?;
                let pid = running.process.pid().map_or_else(|| "unknown".to_owned(), |pid| pid.to_string());
                self.options.log.info(&format!("A server on this computer started (pid {pid})."));
                self.state().ready.insert(entry.id.clone(), value);
                if await_registration {
                    let _permit = self.account_steps.lock().await;
                    self.publish_unlocked(entry, &running).await;
                } else {
                    let this = Arc::clone(self);
                    let (entry, running) = (entry.clone(), Arc::clone(&running));
                    self.background(async move {
                        let _permit = this.account_steps.lock().await;
                        this.publish_unlocked(&entry, &running).await;
                        Ok(())
                    });
                }
                let this = Arc::clone(self);
                let (renew_entry, renew_running) = (entry.clone(), Arc::clone(&running));
                self.background(async move {
                    this.renew_session(&renew_entry, &renew_running, attach).await;
                    Ok(())
                });
                Ok(summary)
            };
            match joined.await {
                Ok(summary) => Ok(summary),
                Err(error) => {
                    self.stop_child(entry, Some(&running)).await;
                    Err(error)
                }
            }
        })
    }

    fn child_line(
        self: &Arc<Self>,
        id: &str,
        running: &Arc<RunningChild>,
        line: &str,
        ready: &watch::Sender<Option<Result<Ready, ()>>>,
    ) {
        if line == MEMBERS_REQUEST {
            self.read_members(id);
            return;
        }
        if let Some(request) = protocol::parse_marketplace_request(line) {
            self.read_marketplace(id, running, request);
            return;
        }
        if let Some(agents) = lines::parse_working_line(line) {
            let mut state = self.state();
            if same(state.running.get(id), running) {
                match state.working.iter_mut().find(|(known, _)| known == id) {
                    Some(entry) => entry.1 = agents,
                    None => state.working.push((id.to_owned(), agents)),
                }
            }
            return;
        }
        if let Some(value) = lines::parse_ready_line(line) {
            ready.send_if_modified(|current| current.is_none().then(|| *current = Some(Ok(value))).is_some());
        }
    }

    /// `#pin(entry, ready)`: the first identity is kept; a later one must be the same.
    async fn pin(&self, entry: &StoredLocalServer, ready: &Ready) -> Result<(String, String), String> {
        let current = self.registry.find(&entry.id).unwrap_or_else(|| entry.clone());
        match (&current.server_id, &current.fingerprint, &current.public_key) {
            (Some(server_id), Some(fingerprint), Some(public_key)) => {
                if *server_id != ready.server_id || *fingerprint != ready.fingerprint || *public_key != ready.public_key
                {
                    return Err(TEXT_IDENTITY_NOT_VERIFIED.to_owned());
                }
                Ok((fingerprint.clone(), public_key.clone()))
            }
            _ => {
                let change = IdentityChange {
                    server_id: ready.server_id.clone(),
                    fingerprint: ready.fingerprint.clone(),
                    public_key: ready.public_key.clone(),
                };
                self.registry.update(&entry.id, change).await?;
                Ok((ready.fingerprint.clone(), ready.public_key.clone()))
            }
        }
    }

    /// `#exited(entry, running, code, signal)`.
    fn exited(
        self: &Arc<Self>,
        entry: &StoredLocalServer,
        running: &Arc<RunningChild>,
        code: Option<i32>,
        signal: Option<String>,
    ) {
        let (was_current, stopped) = {
            let mut state = self.state();
            let was_current = same(state.running.get(&entry.id), running);
            if was_current {
                state.running.remove(&entry.id);
                state.working.retain(|(known, _)| *known != entry.id);
                Self::unpublish_locked(&mut state, &entry.id);
            }
            (was_current, state.stopped)
        };
        if was_current {
            self.announce_published();
        }
        if running.stopping.load(Ordering::SeqCst) || stopped {
            return;
        }
        let code = code.map_or_else(|| "none".to_owned(), |code| code.to_string());
        let signal = signal.unwrap_or_else(|| "none".to_owned());
        self.options.log.warn(&format!("A server on this computer stopped (code {code}, signal {signal})."), None);
        if let Some(server_id) = self.registry.find(&entry.id).and_then(|entry| entry.server_id) {
            let this = Arc::clone(self);
            self.background(async move { this.options.servers.detach_local_server(server_id, false).await });
        }
        self.schedule_restart(entry);
    }

    fn start_in_background(self: &Arc<Self>, entry: StoredLocalServer) {
        let this = Arc::clone(self);
        self.background(async move {
            let started = this.start_if_stopped(entry.clone()).await;
            if started.is_err() {
                this.schedule_restart(&entry);
            }
            started.map(|_| ())
        });
    }

    /// `#scheduleRestart(entry)`: again after 5 s, at most 3 times in 10 minutes.
    fn schedule_restart(self: &Arc<Self>, entry: &StoredLocalServer) {
        {
            let mut state = self.state();
            if state.stopped || state.restart_pending.contains(&entry.id) {
                return;
            }
            let now = Instant::now();
            let exits = state.exits.entry(entry.id.clone()).or_default();
            exits.retain(|time| now.saturating_duration_since(*time) < RESTART_WINDOW);
            exits.push(now);
            if exits.len() > RESTART_LIMIT {
                return;
            }
            state.restart_pending.insert(entry.id.clone());
        }
        let this = Arc::clone(self);
        let id = entry.id.clone();
        self.background(async move {
            tokio::time::sleep(RESTART_DELAY).await;
            this.state().restart_pending.remove(&id);
            if let Some(current) = this.registry.find(&id) {
                this.start_in_background(current);
            }
            Ok(())
        });
    }

    /// `#startIfStopped(entry)`: one start at a time; `None` when the child already runs.
    fn start_if_stopped(self: &Arc<Self>, entry: StoredLocalServer) -> Fut<'static, StartResult> {
        let this = Arc::clone(self);
        Box::pin(async move {
            let (sender, mut pending) = {
                let mut state = this.state();
                if let Some(pending) = state.starts.get(&entry.id) {
                    (None, pending.clone())
                } else if state.running.contains_key(&entry.id) {
                    return Ok(None);
                } else {
                    let (sender, receiver) = watch::channel(None);
                    state.starts.insert(entry.id.clone(), receiver.clone());
                    (Some(sender), receiver)
                }
            };
            let Some(sender) = sender else {
                loop {
                    if let Some(result) = pending.borrow_and_update().clone() {
                        return result;
                    }
                    if pending.changed().await.is_err() {
                        return Err(TEXT_NOT_STARTED.to_owned());
                    }
                }
            };
            let result = this.start(&entry, false).await.map(Some);
            {
                let mut state = this.state();
                if state.starts.get(&entry.id).is_some_and(|known| known.same_channel(&pending)) {
                    state.starts.remove(&entry.id);
                }
            }
            let _ = sender.send(Some(result.clone()));
            result
        })
    }

    /// `#renewSession(entry, running, attach)`: joins again every 7 days while the child runs.
    async fn renew_session(&self, entry: &StoredLocalServer, running: &Arc<RunningChild>, attach: Value) {
        let mut logged_in_at = Instant::now();
        tokio::time::sleep(SESSION_CHECK_INTERVAL).await;
        while self.is_current(&entry.id, running) {
            if Instant::now().saturating_duration_since(logged_in_at) >= SESSION_RENEW_AFTER {
                match self.options.servers.attach_local_server(attach.clone()).await {
                    Ok(_) => logged_in_at = Instant::now(),
                    Err(error) => self
                        .options
                        .log
                        .warn("A server on this computer did not renew its session.", error_detail(&error)),
                }
            }
            tokio::time::sleep(SESSION_CHECK_INTERVAL).await;
        }
    }

    /// `terminate(child)`: the end of the control input and SIGTERM (not on Windows), SIGKILL after 6 s.
    async fn terminate(&self, running: &RunningChild) {
        let mut exited = running.exited.clone();
        if *exited.borrow_and_update() {
            return;
        }
        running.process.end_input();
        if !self.options.windows {
            running.process.kill("SIGTERM");
        }
        let wait = async {
            while !*exited.borrow_and_update() {
                if exited.changed().await.is_err() {
                    return;
                }
            }
        };
        tokio::pin!(wait);
        if tokio::time::timeout(STOP_GRACE, &mut wait).await.is_err() {
            running.process.kill("SIGKILL");
            wait.await;
        }
    }

    /// `#stopChild(entry, only)`.
    async fn stop_child(&self, entry: &StoredLocalServer, only: Option<&Arc<RunningChild>>) {
        let running = only.cloned().or_else(|| self.current(&entry.id));
        if let Some(running) = &running {
            if only.is_some_and(|only| only.stopping.load(Ordering::SeqCst)) {
                return;
            }
            running.stopping.store(true, Ordering::SeqCst);
            self.terminate(running).await;
            let was_current = {
                let mut state = self.state();
                let was_current = same(state.running.get(&entry.id), running);
                if was_current {
                    state.running.remove(&entry.id);
                    state.working.retain(|(known, _)| *known != entry.id);
                    Self::unpublish_locked(&mut state, &entry.id);
                }
                was_current
            };
            if was_current {
                self.announce_published();
            }
        }
        if only.is_some() && self.state().running.contains_key(&entry.id) {
            return;
        }
        if let Some(server_id) = self.registry.find(&entry.id).and_then(|entry| entry.server_id) {
            let _ = self.options.servers.detach_local_server(server_id, false).await;
        }
    }

    async fn forget_in_time(
        self: &Arc<Self>,
        entry: StoredLocalServer,
        remove_from_account: bool,
    ) -> Result<(), String> {
        let this = Arc::clone(self);
        let forgetting = tokio::spawn(async move { this.forget(&entry, remove_from_account).await });
        match tokio::time::timeout(DELETE_TIMEOUT, forgetting).await {
            Ok(finished) => finished.map_err(|error| error.to_string())?,
            Err(_) => Err(TEXT_DELETE_TIMEOUT.to_owned()),
        }
    }

    /// `#forget(entry, removeFromAccount)`: stops the child, trashes its folders and removes it from the list.
    fn forget<'a>(
        self: &'a Arc<Self>,
        entry: &'a StoredLocalServer,
        remove_from_account: bool,
    ) -> Fut<'a, Result<(), String>> {
        Box::pin(async move {
            self.stop_child(entry, None).await;
            let (user_data, agent_root) = self.paths(entry);
            for path in [user_data, agent_root] {
                if path_exists(&path)? {
                    self.options.system.trash(path).await?;
                }
            }
            let server_id = self.registry.find(&entry.id).and_then(|entry| entry.server_id);
            self.registry.remove(&entry.id, server_id.as_deref()).await?;
            {
                let mut state = self.state();
                state.exits.remove(&entry.id);
                state.ready.remove(&entry.id);
            }
            if let Some(server_id) = server_id {
                self.options.servers.detach_local_server(server_id, true).await?;
            }
            self.announce();
            if remove_from_account && self.options.account.account_id().await.is_some() {
                let this = Arc::clone(self);
                self.background(async move {
                    let _permit = this.account_steps.lock().await;
                    this.remove_deleted_hosts().await;
                    Ok(())
                });
            }
            Ok(())
        })
    }
}

/// `randomBytes(32).toString("base64url")`.
pub fn random_secret() -> String {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).expect("the system has random bytes");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}
