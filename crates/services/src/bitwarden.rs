//! The Bitwarden `bw` CLI connector (`bitwarden-connector-service.ts`): the session (a session key, or the API key
//! flow on a server), `bw` argument lists, output parsing and the error states. The CLI runs through the
//! `BwRunner` trait: tests use a script, `ProcessRunner` runs the real CLI (never used by tests).
//! Not ported: the idle timer (8 h), the Windows `.cmd` wrapper, the CLI installer, finding `bw` in a login shell.
use crate::ServiceError;
use crate::connectors::{BitwardenRecord, ConnectorStore};
use codebot_catalog::password::{VaultAutofill, VaultWebsite, website_matches_origin, website_url};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

pub const SHARED_FOLDER: &str = "Shared with CodeBot";
pub const CLI_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_OUTPUT: usize = 8 * 1024 * 1024;
/// Variables copied from the app environment into every `bw` run.
pub const PARENT_ENV: [&str; 11] =
    ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "SystemRoot", "ComSpec", "PATHEXT", "TEMP", "TMP", "TMPDIR", "PATH"];

pub mod text {
    pub const FAILED: &str =
        "Could not read Bitwarden. Install the bw CLI, sign in, unlock it, and create one folder named Shared with CodeBot. Connect with a new session key.";
    pub const CLI_MISSING: &str =
        "CodeBot cannot find the Bitwarden CLI. Install bw, make sure that it works in a new terminal, then connect again.";
    pub const FOLDER_MISSING: &str =
        "Bitwarden must have exactly one folder named Shared with CodeBot. Create it or remove the extra one, then connect again.";
    pub const HOST_INPUT: &str = "Enter an HTTPS server address, the API key client_id and client_secret, and the master password.";
    pub const HOST_FAILED: &str = "Could not open Bitwarden on this server. Check the server address, the API key and the master password, and make sure that one folder is named Shared with CodeBot. Then connect again.";
    pub const HOST_SIGN_IN_FAILED: &str =
        "Could not sign in to Bitwarden on this server. Check the server address and the API key, then connect again.";
    pub const HOST_UNLOCK_FAILED: &str = "Could not unlock Bitwarden on this server. Check the master password, then connect again.";
    pub const CLI_INSTALL_FAILED: &str = "Could not install the Bitwarden CLI on this server. Check its network connection, then connect again.";
}

#[derive(Debug, Clone, PartialEq)]
pub enum RunError {
    /// stderr contained `KeyIdBackfillError`: the CLI can succeed when the same command is run again.
    KeyIdBackfill,
    Failed,
}

pub trait BwRunner {
    /// Runs `executable args` with exactly the base environment plus `extra` (secrets travel only in `extra`).
    fn run(&self, executable: &str, args: &[String], extra: &BTreeMap<String, String>) -> Result<String, RunError>;
}

/// The real runner. The child gets `BITWARDENCLI_INTERACTIVE=false`, the whitelisted parent variables,
/// `BITWARDENCLI_APPDATA_DIR` when set, and `extra`; no stdin; 30 s and 8 MiB limits.
pub struct ProcessRunner {
    pub parent_env: BTreeMap<String, String>,
}

impl ProcessRunner {
    pub fn from_environment() -> Self {
        Self { parent_env: std::env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?))).collect() }
    }
}

/// The environment of one `bw` run (`runBitwardenCli`).
pub fn cli_environment(parent: &BTreeMap<String, String>, extra: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([("BITWARDENCLI_INTERACTIVE".to_owned(), "false".to_owned())]);
    for name in PARENT_ENV.iter().copied().chain(["BITWARDENCLI_APPDATA_DIR"]) {
        if let Some(value) = parent.get(name).filter(|v| !v.is_empty()) {
            env.insert(name.to_owned(), value.clone());
        }
    }
    env.extend(extra.clone());
    env
}

impl BwRunner for ProcessRunner {
    fn run(&self, executable: &str, args: &[String], extra: &BTreeMap<String, String>) -> Result<String, RunError> {
        let mut command = Command::new(executable);
        command
            .args(args)
            .env_clear()
            .envs(cli_environment(&self.parent_env, extra))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // `windowsHide: true` (`bitwarden-connector-service.ts`): no console window for `bw` on Windows. The same as
        // `codebot_bridge::process::hide_console` (this crate does not depend on codebot-bridge).
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000); // CREATE_NO_WINDOW
        let mut child = codebot_catalog::password::start_installed(|| command.spawn()).map_err(|_| RunError::Failed)?;
        let mut stdout = child.stdout.take().expect("piped");
        let mut stderr = child.stderr.take().expect("piped");
        let out = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut stdout).take(MAX_OUTPUT as u64 + 1).read_to_end(&mut buf);
            buf
        });
        let err = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut stderr).take(MAX_OUTPUT as u64 + 1).read_to_end(&mut buf);
            buf
        });
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if started.elapsed() > CLI_TIMEOUT => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break None,
            }
        };
        let stdout = out.join().unwrap_or_default();
        let stderr = err.join().unwrap_or_default();
        match status {
            Some(s) if s.success() && stdout.len() <= MAX_OUTPUT => Ok(String::from_utf8_lossy(&stdout).into_owned()),
            _ if String::from_utf8_lossy(&stderr).contains("KeyIdBackfillError") => Err(RunError::KeyIdBackfill),
            _ => Err(RunError::Failed),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BwCli {
    pub executable: String,
    pub launch_path: Option<String>,
}

pub type Finder = Box<dyn Fn(bool) -> Result<BwCli, ServiceError>>;
pub type Installer = Box<dyn Fn() -> Result<String, ServiceError>>;

pub struct HostOptions {
    pub store: ConnectorStore<BitwardenRecord>,
    pub data_directory: PathBuf,
    pub install_cli: Option<Installer>,
}

struct Session {
    executable: String,
    env: BTreeMap<String, String>,
    folder_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub connected: bool,
    pub connecting: bool,
    pub server_url: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Login {
    pub id: String,
    pub title: String,
    pub username: Option<String>,
    pub has_one_time_password: bool,
}

// ---- parsing ----------------------------------------------------------------------------------------------

/// `serverAddress(value)`: an https URL without credentials, query or fragment; the path loses trailing slashes.
pub fn server_address(value: &str) -> Option<String> {
    let url = url::Url::parse(codebot_catalog::skills::js_trim(value)).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    let host = url.host_str()?;
    let origin = match url.port() {
        Some(port) => format!("https://{host}:{port}"),
        None => format!("https://{host}"),
    };
    Some(format!("{origin}{}", url.path().trim_end_matches('/')))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Uri {
    pub uri: Option<String>,
    /// `match` as a JavaScript number (the check compares it with 0 and 1).
    pub match_kind: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: String,
    pub name: String,
    /// `type` as a JavaScript number: 1.5 is not a login.
    pub kind: f64,
    pub folder_id: Option<String>,
    pub reprompt: Option<f64>,
    pub deleted_date: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub totp: Option<String>,
    pub uris: Vec<Uri>,
}

fn opt_string(value: Option<&Value>) -> Option<Option<String>> {
    match value {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s.clone())),
        _ => None,
    }
}

fn opt_number(value: Option<&Value>) -> Option<Option<f64>> {
    match value {
        None | Some(Value::Null) => Some(None),
        Some(Value::Number(n)) => Some(Some(n.as_f64()?)),
        _ => None,
    }
}

/// The `itemSchema` check of the TypeScript code. None when the shape is wrong.
pub fn decode_item(value: &Value) -> Option<Item> {
    let o = value.as_object()?;
    let kind = o.get("type")?.as_f64()?;
    let folder_id = match o.get("folderId")? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        _ => return None,
    };
    let reprompt = match o.get("reprompt") {
        None => None,
        Some(Value::Number(n)) => Some(n.as_f64()?),
        Some(_) => return None,
    };
    let mut item = Item {
        id: o.get("id")?.as_str()?.to_owned(),
        name: o.get("name")?.as_str()?.to_owned(),
        kind,
        folder_id,
        reprompt,
        deleted_date: opt_string(o.get("deletedDate"))?,
        username: None,
        password: None,
        totp: None,
        uris: Vec::new(),
    };
    match o.get("login") {
        None | Some(Value::Null) => {}
        Some(Value::Object(login)) => {
            item.username = opt_string(login.get("username"))?;
            item.password = opt_string(login.get("password"))?;
            item.totp = opt_string(login.get("totp"))?;
            match login.get("uris") {
                None | Some(Value::Null) => {}
                Some(Value::Array(list)) => {
                    for entry in list {
                        let e = entry.as_object()?;
                        let uri = match e.get("uri")? {
                            Value::Null => None,
                            Value::String(s) => Some(s.clone()),
                            _ => return None,
                        };
                        item.uris.push(Uri { uri, match_kind: opt_number(e.get("match"))? });
                    }
                }
                Some(_) => return None,
            }
        }
        Some(_) => return None,
    }
    Some(item)
}

/// `matches(item, folderId, origin)`: a live login in the shared folder, no reprompt, with a website for this origin.
pub fn item_matches(item: &Item, folder_id: &str, origin: &str) -> bool {
    if item.kind != 1.0 || item.folder_id.as_deref() != Some(folder_id) || item.reprompt.is_some_and(|r| r != 0.0) || item.deleted_date.as_ref().is_some_and(|d| !d.is_empty()) {
        return false;
    }
    item.uris.iter().any(|entry| {
        let Some(uri) = entry.uri.as_deref().filter(|u| !u.is_empty()) else { return false };
        if entry.match_kind.is_some_and(|m| m != 0.0 && m != 1.0) {
            return false;
        }
        if website_url(uri).is_none_or(|u| u.scheme() != "https") {
            return false;
        }
        let autofill = if entry.match_kind == Some(1.0) { VaultAutofill::Exact } else { VaultAutofill::Anywhere };
        website_matches_origin(&VaultWebsite { url: uri.to_owned(), autofill }, origin)
    })
}

pub(crate) static ITEM_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-f0-9-]{36}$").expect("regex"));

/// The argument lists the service sends to `bw`.
pub mod args {
    pub fn status() -> Vec<String> {
        vec!["status".into()]
    }
    pub fn sync() -> Vec<String> {
        vec!["sync".into()]
    }
    pub fn list_folders() -> Vec<String> {
        vec!["list".into(), "folders".into()]
    }
    pub fn list_items(folder_id: &str) -> Vec<String> {
        vec!["list".into(), "items".into(), "--folderid".into(), folder_id.into()]
    }
    pub fn get_item(id: &str) -> Vec<String> {
        vec!["get".into(), "item".into(), id.into()]
    }
    pub fn get_totp(id: &str) -> Vec<String> {
        vec!["get".into(), "totp".into(), id.into()]
    }
    pub fn logout() -> Vec<String> {
        vec!["logout".into()]
    }
    pub fn config_server(url: &str) -> Vec<String> {
        vec!["config".into(), "server".into(), url.into()]
    }
    pub fn login_api_key() -> Vec<String> {
        vec!["login".into(), "--apikey".into()]
    }
    /// The master password travels in `BW_PASSWORD`, never in the argument list.
    pub fn unlock() -> Vec<String> {
        vec!["unlock".into(), "--passwordenv".into(), "BW_PASSWORD".into(), "--raw".into()]
    }
}

/// `hostError(cause)`: only the named messages pass through; everything else is the generic host text.
pub fn host_error(message: Option<&str>) -> String {
    let named = [text::CLI_INSTALL_FAILED, text::HOST_SIGN_IN_FAILED, text::HOST_UNLOCK_FAILED, text::FOLDER_MISSING];
    named.iter().find(|t| Some(**t) == message).map_or(text::HOST_FAILED, |t| t).to_owned()
}

// ---- the service ------------------------------------------------------------------------------------------

/// Error of the service: a message for the user, or the backfill marker.
#[derive(Debug, Clone, PartialEq)]
pub enum BwError {
    Message(String),
    KeyIdBackfill,
}

impl BwError {
    pub(crate) fn failed() -> Self {
        Self::Message(text::FAILED.to_owned())
    }
    pub(crate) fn message(&self) -> Option<&str> {
        match self {
            Self::Message(m) => Some(m),
            Self::KeyIdBackfill => None,
        }
    }
    pub fn text(&self) -> String {
        self.message().unwrap_or(text::FAILED).to_owned()
    }
}

impl From<ServiceError> for BwError {
    fn from(e: ServiceError) -> Self {
        Self::Message(e.message)
    }
}

pub struct BitwardenService {
    runner: Box<dyn BwRunner>,
    find: Finder,
    host: Option<HostOptions>,
    session: Option<Session>,
    error: Option<String>,
}

impl BitwardenService {
    pub fn new(runner: Box<dyn BwRunner>, find: Finder, host: Option<HostOptions>) -> Self {
        Self { runner, find, host, session: None, error: None }
    }

    /// `load()`: reads the stored connection file. Returns the load error text, if any.
    pub fn load(&mut self) -> Option<String> {
        self.host.as_mut().and_then(|h| h.store.load())
    }

    pub fn connected(&self) -> bool {
        self.session.as_ref().is_some_and(|s| !s.folder_id.is_empty()) || self.host.as_ref().is_some_and(|h| h.store.read_record().is_some())
    }

    pub fn status(&self) -> Status {
        Status {
            connected: self.connected(),
            connecting: false,
            server_url: self.host.as_ref().and_then(|h| h.store.read_record()).map(|r| r.server_url.clone()),
            error: self.error.clone(),
        }
    }

    fn call(&self, args: &[String], secrets: &BTreeMap<String, String>) -> Result<String, BwError> {
        let Some(session) = &self.session else { return Err(BwError::failed()) };
        let mut env = session.env.clone();
        env.extend(secrets.clone());
        self.runner.run(&session.executable, args, &env).map_err(|e| match e {
            RunError::KeyIdBackfill => BwError::KeyIdBackfill,
            RunError::Failed => BwError::failed(),
        })
    }

    fn call_plain(&self, args: &[String]) -> Result<String, BwError> {
        self.call(args, &BTreeMap::new())
    }

    fn open_folder(&mut self) -> Result<(), BwError> {
        self.call_plain(&args::sync())?;
        let output = self.call_plain(&args::list_folders())?;
        let parsed: Value = serde_json::from_str(&output).map_err(|_| BwError::failed())?;
        let list = parsed.as_array().ok_or_else(BwError::failed)?;
        let mut shared: Vec<Option<String>> = Vec::new();
        for folder in list {
            let o = folder.as_object().ok_or_else(BwError::failed)?;
            let name = o.get("name").and_then(Value::as_str).ok_or_else(BwError::failed)?;
            let id = match o.get("id").ok_or_else(BwError::failed)? {
                Value::Null => None,
                Value::String(s) => Some(s.clone()),
                _ => return Err(BwError::failed()),
            };
            if name == SHARED_FOLDER {
                shared.push(id);
            }
        }
        match shared.as_slice() {
            [Some(id)] if !id.is_empty() => {
                if let Some(session) = self.session.as_mut() {
                    session.folder_id = id.clone();
                }
                self.error = None;
                Ok(())
            }
            _ => Err(BwError::Message(text::FOLDER_MISSING.to_owned())),
        }
    }

    /// `connect(key)`: a session key made by `bw unlock` in the user's terminal.
    pub fn connect(&mut self, key: &str) -> Result<Status, BwError> {
        self.disconnect()?;
        let cli = (self.find)(true)?;
        let mut env = BTreeMap::new();
        if let Some(path) = &cli.launch_path {
            env.insert("PATH".to_owned(), path.clone());
        }
        env.insert("BW_SESSION".to_owned(), key.to_owned());
        self.session = Some(Session { executable: cli.executable, env, folder_id: String::new() });
        match self.open_folder() {
            Ok(()) => Ok(self.status()),
            Err(e) => {
                self.session = None;
                Err(e)
            }
        }
    }

    /// `connectWithApiKey(input)` after its background step finished: the final status.
    pub fn connect_with_api_key(&mut self, server_url: &str, client_id: &str, client_secret: &str, master_password: &str, now_ms: f64) -> Result<Status, BwError> {
        if self.host.is_none() {
            return Err(BwError::failed());
        }
        let address = server_address(server_url);
        let (client_id, client_secret) = (codebot_catalog::skills::js_trim(client_id), codebot_catalog::skills::js_trim(client_secret));
        let Some(address) = address.filter(|_| !client_id.is_empty() && !client_secret.is_empty() && !master_password.is_empty()) else {
            self.error = Some(text::HOST_INPUT.to_owned());
            return Ok(self.status());
        };
        self.disconnect()?;
        let record = BitwardenRecord {
            server_url: address,
            client_id: client_id.to_owned(),
            client_secret: client_secret.to_owned(),
            master_password: master_password.to_owned(),
            connected_at: now_ms,
        };
        let outcome = self.unlock(&record).and_then(|()| {
            let host = self.host.as_mut().expect("host checked");
            match host.store.write(record.clone(), || true) {
                Ok(true) => Ok(()),
                Ok(false) => Err(BwError::failed()),
                Err(e) => Err(e.into()),
            }
        });
        if let Err(error) = outcome {
            self.error = Some(host_error(error.message()));
            self.session = None;
            if let Some(host) = &self.host {
                let _ = std::fs::remove_dir_all(&host.data_directory);
            }
        }
        Ok(self.status())
    }

    pub fn disconnect(&mut self) -> Result<Status, BwError> {
        self.session = None;
        self.error = None;
        if let Some(host) = self.host.as_mut() {
            host.store.clear()?;
            match std::fs::remove_dir_all(&host.data_directory) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(BwError::Message(e.to_string())),
            }
        }
        Ok(self.status())
    }

    fn unlock(&mut self, record: &BitwardenRecord) -> Result<(), BwError> {
        let Some(host) = &self.host else { return Err(BwError::failed()) };
        let executable = match (self.find)(false) {
            Ok(cli) => cli.executable,
            Err(_) => match &host.install_cli {
                Some(install) => install()?,
                None => return Err(BwError::failed()),
            },
        };
        let base = BTreeMap::from([("BITWARDENCLI_APPDATA_DIR".to_owned(), host.data_directory.to_string_lossy().into_owned())]);
        self.session = Some(Session { executable, env: base.clone(), folder_id: String::new() });
        let result = (|| -> Result<(), BwError> {
            let output = self.call_plain(&args::status())?;
            let parsed: Value = serde_json::from_str(&output).map_err(|_| BwError::failed())?;
            let status = parsed.get("status").and_then(Value::as_str).ok_or_else(BwError::failed)?;
            let server = match parsed.get("serverUrl") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.as_str()),
                Some(_) => return Err(BwError::failed()),
            };
            if status == "unauthenticated" || server != Some(record.server_url.as_str()) {
                if status != "unauthenticated" {
                    self.call_plain(&args::logout())?;
                }
                self.call_plain(&args::config_server(&record.server_url))?;
                let secrets = BTreeMap::from([("BW_CLIENTID".to_owned(), record.client_id.clone()), ("BW_CLIENTSECRET".to_owned(), record.client_secret.clone())]);
                self.call(&args::login_api_key(), &secrets).map_err(|_| BwError::Message(text::HOST_SIGN_IN_FAILED.to_owned()))?;
            }
            let secrets = BTreeMap::from([("BW_PASSWORD".to_owned(), record.master_password.clone())]);
            let unlock_failed = || BwError::Message(text::HOST_UNLOCK_FAILED.to_owned());
            let key = match self.call(&args::unlock(), &secrets) {
                Err(BwError::KeyIdBackfill) => self.call(&args::unlock(), &secrets),
                other => other,
            }
            .map_err(|_| unlock_failed())?;
            let key = codebot_catalog::skills::js_trim(&key).to_owned();
            if key.is_empty() {
                return Err(unlock_failed());
            }
            let mut env = base.clone();
            env.insert("BW_SESSION".to_owned(), key);
            if let Some(session) = self.session.as_mut() {
                session.env = env;
            }
            self.open_folder()
        })();
        if result.is_err() {
            self.session = None;
        }
        result
    }

    /// `ready()`: the open session, or an unlock with the stored connection. None when there is nothing to use.
    fn ready(&mut self) -> Result<bool, BwError> {
        if self.session.as_ref().is_some_and(|s| !s.folder_id.is_empty()) {
            return Ok(true);
        }
        let Some(record) = self.host.as_ref().and_then(|h| h.store.read_record()).cloned() else { return Ok(false) };
        match self.unlock(&record) {
            Ok(()) => Ok(true),
            Err(error) => {
                self.error = Some(host_error(error.message()));
                Err(error)
            }
        }
    }

    fn reported<T>(&mut self, result: Result<T, BwError>) -> Result<T, BwError> {
        match &result {
            Err(error) => {
                if self.session.is_some() {
                    let host = self.host.as_ref().is_some_and(|h| h.store.read_record().is_some());
                    self.error = Some(if host { host_error(error.message()) } else { text::FAILED.to_owned() });
                    if host {
                        self.session = None;
                    }
                }
            }
            Ok(_) => {
                if self.error.is_some() && self.session.is_some() {
                    self.error = None;
                }
            }
        }
        result
    }

    fn folder_id(&self) -> String {
        self.session.as_ref().map(|s| s.folder_id.clone()).unwrap_or_default()
    }

    /// `loginsFor(origin)`: None when there is no connection.
    pub fn logins_for(&mut self, origin: &str) -> Result<Option<Vec<Login>>, BwError> {
        if !self.ready()? {
            return Ok(None);
        }
        let folder = self.folder_id();
        let read = (|| -> Result<Vec<Item>, BwError> {
            self.call_plain(&args::sync())?;
            let output = self.call_plain(&args::list_items(&folder))?;
            let parsed: Value = serde_json::from_str(&output).map_err(|_| BwError::failed())?;
            parsed.as_array().ok_or_else(BwError::failed)?.iter().map(|v| decode_item(v).ok_or_else(BwError::failed)).collect()
        })();
        let items = self.reported(read)?;
        Ok(Some(
            items
                .into_iter()
                .filter(|item| item_matches(item, &folder, origin))
                .map(|item| Login { id: item.id, title: item.name, username: item.username, has_one_time_password: item.totp.is_some_and(|t| !t.is_empty()) })
                .collect(),
        ))
    }

    /// `secretFor(id, origin, kind)`: "password" or "totp". The value is for the caller only; never log it.
    pub fn secret_for(&mut self, id: &str, origin: &str, kind: &str) -> Result<Option<String>, BwError> {
        if !ITEM_ID.is_match(id) || !self.ready()? {
            return Ok(None);
        }
        let folder = self.folder_id();
        let read = (|| -> Result<Option<String>, BwError> {
            self.call_plain(&args::sync())?;
            let output = self.call_plain(&args::get_item(id))?;
            let parsed: Value = serde_json::from_str(&output).map_err(|_| BwError::failed())?;
            let item = decode_item(&parsed).ok_or_else(BwError::failed)?;
            if item.id != id || !item_matches(&item, &folder, origin) {
                return Ok(None);
            }
            if kind == "password" {
                return Ok(item.password);
            }
            if item.totp.as_ref().is_some_and(|t| !t.is_empty()) {
                return Ok(Some(codebot_catalog::skills::js_trim(&self.call_plain(&args::get_totp(id))?).to_owned()));
            }
            Ok(None)
        })();
        Ok(self.reported(read)?.filter(|v| !v.is_empty()))
    }
}

/// A one-line summary for fixtures: the logins as JSON.
pub fn logins_json(logins: &[Login]) -> Value {
    Value::Array(
        logins
            .iter()
            .map(|l| json!({ "id": l.id, "title": l.title, "username": l.username, "hasOneTimePassword": l.has_one_time_password }))
            .collect(),
    )
}
