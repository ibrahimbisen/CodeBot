//! `remote-server-stored-shape.ts` and `remote-server-store.ts`: the list of joined servers in
//! `codebot-remote-servers-v1.json` (file version 3; versions 1 and 2 are read too).
//!
//! The file is written as `JSON.stringify(value) + "\n"` (`writeJsonFileAtomically`, mode 0600) with the key order of
//! the TypeScript objects. Entries this version cannot read are kept in their place and written back unchanged
//! (`unreadableServers`). A server is a JSON object ([`StoredServer`]) so that every key keeps its place when the
//! store changes it, as the object spreads of the TypeScript store do.
//!
//! [`StoreState`] is the state; the manager keeps it behind a lock and writes the file through [`StoreFile`] (one
//! write at a time, `#writes` in TypeScript).
//!
//! Next to the file is its good copy (`<file>.last-good`). [`load`] uses it when the file is damaged, and keeps the
//! damaged file as `<file>.corrupt-<ms>`.
use crate::error::{Failure, Outcome, reference_from};
use crate::js;
use crate::LOCAL_SERVER_ID;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// `TokenCipher` (`safeStorageCipher(...)` in Electron): seals the session token of a server.
pub trait TokenCipher: Send + Sync {
    fn encrypt(&self, value: &str) -> Outcome<Vec<u8>>;
    fn decrypt(&self, value: &[u8]) -> Outcome<String>;
}

/// `ServerNotificationLevel`.
pub const NOTIFICATION_LEVELS: [&str; 3] = ["all", "needs-me", "nothing"];
const HOST_PLATFORMS: [&str; 3] = ["darwin", "win32", "linux"];
const ROLES: [&str; 3] = ["owner", "admin", "member"];
const APPEARANCE_SHAPES: [&str; 10] =
    ["squircle", "cercle", "galet", "capsule", "carre", "losange", "triangle", "pentagone", "hexagone", "nuage"];

/// `StoredRemoteServer`: one readable entry of the file, with the key order of `readStoredRemoteServer`.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredServer(pub Map<String, Value>);

impl StoredServer {
    fn string(&self, key: &str) -> &str {
        self.0.get(key).and_then(Value::as_str).unwrap_or_default()
    }
    pub fn id(&self) -> &str {
        self.string("id")
    }
    pub fn name(&self) -> &str {
        self.string("name")
    }
    pub fn api_url(&self) -> &str {
        self.string("apiUrl")
    }
    pub fn fingerprint(&self) -> &str {
        self.string("fingerprint")
    }
    pub fn public_key(&self) -> Option<&str> {
        self.0.get("publicKey").and_then(Value::as_str)
    }
    pub fn username(&self) -> &str {
        self.string("username")
    }
    pub fn encrypted_token(&self) -> &str {
        self.string("encryptedToken")
    }
    pub fn remote_desktop_available(&self) -> bool {
        self.0.get("remoteDesktopAvailable").and_then(Value::as_bool).unwrap_or(false)
    }
    pub fn host_platform(&self) -> Option<&str> {
        self.0.get("hostPlatform").and_then(Value::as_str)
    }
    /// `logoVersion`: `None` when the key is absent, `Some(None)` for `null`.
    pub fn logo_version(&self) -> Option<Option<&str>> {
        self.0.get("logoVersion").map(Value::as_str)
    }
    /// `appearance`: `None` when absent.
    pub fn appearance(&self) -> Option<&Value> {
        self.0.get("appearance")
    }
    pub fn role(&self) -> &str {
        self.string("role")
    }
    /// `transport === "webrtc-v2"`.
    pub fn is_webrtc(&self) -> bool {
        self.0.get("transport").and_then(Value::as_str) == Some("webrtc-v2")
    }
    pub fn member_limit(&self) -> Option<&Value> {
        self.0.get("memberLimit")
    }
    pub fn to_value(&self) -> Value {
        Value::Object(self.0.clone())
    }

    /// `{ ...current, ...patch }`: existing keys keep their place, new keys go last.
    pub fn patched(&self, patch: &Map<String, Value>) -> Self {
        let mut next = self.0.clone();
        for (key, value) in patch {
            js::set_key(&mut next, key, value.clone());
        }
        Self(next)
    }

    /// A new entry, as the TypeScript object literals of `join` and `attachLocalServer` build it.
    #[allow(clippy::too_many_arguments)]
    pub fn joined(
        id: &str,
        name: &str,
        api_url: &str,
        fingerprint: &str,
        public_key: &str,
        username: &str,
        encrypted_token: &str,
        logo_version: Option<&str>,
        role: &str,
    ) -> Self {
        let value = json!({
            "id": id,
            "name": name,
            "apiUrl": api_url,
            "fingerprint": fingerprint,
            "publicKey": public_key,
            "username": username,
            "encryptedToken": encrypted_token,
            "remoteDesktopAvailable": false,
            "logoVersion": logo_version,
            "role": role,
        });
        Self(value.as_object().cloned().unwrap_or_default())
    }
}

/// An entry this version cannot read, kept before the readable server `before_id` (or at the end).
#[derive(Debug, Clone, PartialEq)]
pub struct Preserved {
    pub before_id: Option<String>,
    pub entry: Map<String, Value>,
}

/// `StoredServerNotifications`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Notifications {
    pub level: Option<String>,
    pub muted_until: Option<f64>,
    /// The key order of the entry: `true` when `mutedUntil` comes before `level`.
    pub muted_first: bool,
}

impl Notifications {
    fn is_empty(&self) -> bool {
        self.level.is_none() && self.muted_until.is_none()
    }

    fn to_value(&self) -> Value {
        let mut map = Map::new();
        let level = self.level.as_ref().map(|level| ("level", Value::String(level.clone())));
        let muted = self.muted_until.map(|until| ("mutedUntil", number(until)));
        let order = if self.muted_first { [muted, level] } else { [level, muted] };
        for (key, value) in order.into_iter().flatten() {
            map.insert(key.to_string(), value);
        }
        Value::Object(map)
    }
}

fn number(value: f64) -> Value {
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// `StoredRemoteServers`.
#[derive(Debug, Clone, PartialEq)]
pub struct StoreState {
    pub active_server_id: String,
    pub servers: Vec<StoredServer>,
    pub hidden_host_ids: Vec<String>,
    pub muted_server_ids: Vec<String>,
    /// `serverNotifications`, in the key order of the JavaScript object.
    pub server_notifications: Vec<(String, Notifications)>,
    pub browser_egress_server_ids: Vec<String>,
    pub usage_handoff_off_ids: Vec<String>,
    pub unreadable_servers: Vec<Preserved>,
    pub unreadable_active_server_id: Option<String>,
}

impl Default for StoreState {
    /// `emptyStoredRemoteServers()`.
    fn default() -> Self {
        Self {
            active_server_id: LOCAL_SERVER_ID.to_string(),
            servers: Vec::new(),
            hidden_host_ids: Vec::new(),
            muted_server_ids: Vec::new(),
            server_notifications: Vec::new(),
            browser_egress_server_ids: Vec::new(),
            usage_handoff_off_ids: Vec::new(),
            unreadable_servers: Vec::new(),
            unreadable_active_server_id: None,
        }
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map_or_else(Vec::new, |items| {
        items.iter().filter_map(Value::as_str).map(str::to_string).collect()
    })
}

fn is_positive_integer(value: &Value) -> bool {
    value.as_f64().is_some_and(|n| codebot_team::js::is_safe_integer(n) && n >= 1.0)
}

/// `serverAppearanceOrNull`.
pub fn server_appearance_or_null(value: &Value) -> Option<Value> {
    let record = value.as_object()?;
    let shape = record.get("shape").and_then(Value::as_str).filter(|shape| APPEARANCE_SHAPES.contains(shape))?;
    let color = record.get("color").unwrap_or(&Value::Null);
    if !color.is_null() && !color.as_str().is_some_and(is_appearance_color) {
        return None;
    }
    Some(json!({ "shape": shape, "color": color }))
}

/// `isServerAppearanceColor`: `^#[0-9a-f]{6}$`.
pub fn is_appearance_color(value: &str) -> bool {
    value.len() == 7 && value.starts_with('#') && value[1..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `readStoredRemoteServer`.
pub fn read_stored_server(value: &Value) -> Option<StoredServer> {
    let record = value.as_object()?;
    let string = |key: &str| record.get(key).and_then(Value::as_str);
    let id = string("id")?;
    let name = string("name")?;
    let api_url = string("apiUrl")?;
    let fingerprint = string("fingerprint")?;
    let public_key = record.get("publicKey");
    if public_key.is_some_and(|key| !key.is_string()) {
        return None;
    }
    let username = string("username")?;
    let encrypted_token = string("encryptedToken")?;
    let remote_desktop = record.get("remoteDesktopAvailable");
    if remote_desktop.is_some_and(|value| !value.is_boolean()) {
        return None;
    }
    let logo_version = record.get("logoVersion");
    if logo_version.is_some_and(|value| !value.is_null() && !value.is_string()) {
        return None;
    }
    let transport = record.get("transport");
    if transport.is_some_and(|value| value.as_str() != Some("webrtc-v2")) {
        return None;
    }
    let role = string("role").filter(|role| ROLES.contains(role))?;
    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("name".into(), json!(name));
    out.insert("apiUrl".into(), json!(api_url));
    out.insert("fingerprint".into(), json!(fingerprint));
    if let Some(key) = public_key {
        out.insert("publicKey".into(), key.clone());
    }
    out.insert("username".into(), json!(username));
    out.insert("encryptedToken".into(), json!(encrypted_token));
    out.insert("remoteDesktopAvailable".into(), json!(remote_desktop.and_then(Value::as_bool).unwrap_or(false)));
    if let Some(platform) = string("hostPlatform").filter(|platform| HOST_PLATFORMS.contains(platform)) {
        out.insert("hostPlatform".into(), json!(platform));
    }
    if let Some(version) = logo_version {
        out.insert("logoVersion".into(), version.clone());
    }
    out.insert("role".into(), json!(role));
    if let Some(transport) = transport {
        out.insert("transport".into(), transport.clone());
    }
    for key in ["memberLimit"] {
        if let Some(value) = record.get(key).filter(|value| is_positive_integer(value)) {
            out.insert(key.into(), value.clone());
        }
    }
    for key in ["licenseRaisesMemberLimit", "hosted", "restartAvailable"] {
        if let Some(value) = record.get(key).filter(|value| value.is_boolean()) {
            out.insert(key.into(), value.clone());
        }
    }
    if let Some(value) = record.get("storageGb").filter(|value| is_positive_integer(value)) {
        out.insert("storageGb".into(), value.clone());
    }
    // `optionalServerAppearanceField`.
    match record.get("appearance") {
        Some(Value::Null) => {
            out.insert("appearance".into(), Value::Null);
        }
        Some(value) => {
            if let Some(appearance) = server_appearance_or_null(value) {
                out.insert("appearance".into(), appearance);
            }
        }
        None => {}
    }
    Some(StoredServer(out))
}

fn read_server_notifications(value: Option<&Value>) -> Vec<(String, Notifications)> {
    let Some(record) = value.and_then(Value::as_object) else { return Vec::new() };
    record
        .iter()
        .filter_map(|(server_id, entry)| {
            let entry = entry.as_object()?;
            let level = entry.get("level").and_then(Value::as_str).filter(|level| NOTIFICATION_LEVELS.contains(level));
            let muted_until = entry.get("mutedUntil").and_then(Value::as_f64);
            let notifications =
                Notifications { level: level.map(str::to_string), muted_until, muted_first: false };
            (!notifications.is_empty()).then(|| (server_id.clone(), notifications))
        })
        .collect()
}

/// `readStoredRemoteServers`.
pub fn read_stored_servers(value: &Value) -> Option<StoreState> {
    let record = value.as_object()?;
    let active = record.get("activeServerId").and_then(Value::as_str)?;
    let servers_value = record.get("servers").and_then(Value::as_array)?;
    let version = record.get("version").and_then(Value::as_f64);
    if !matches!(version, Some(v) if v == 1.0 || v == 2.0 || v == 3.0) {
        return None;
    }
    let mut servers: Vec<StoredServer> = Vec::new();
    let mut unreadable: Vec<Preserved> = Vec::new();
    let mut following: Option<String> = None;
    for server_value in servers_value.iter().rev() {
        if let Some(server) = read_stored_server(server_value) {
            following = Some(server.id().to_string());
            servers.insert(0, server);
        } else if let Some(entry) = server_value.as_object() {
            unreadable.insert(0, Preserved { before_id: following.clone(), entry: entry.clone() });
        }
    }
    let selectable = active == LOCAL_SERVER_ID || servers.iter().any(|server| server.id() == active);
    let preserved_active =
        unreadable.iter().any(|preserved| preserved.entry.get("id").and_then(Value::as_str) == Some(active));
    Some(StoreState {
        active_server_id: if selectable { active.to_string() } else { LOCAL_SERVER_ID.to_string() },
        servers,
        hidden_host_ids: strings(record.get("hiddenHostIds")),
        muted_server_ids: strings(record.get("mutedServerIds")),
        server_notifications: read_server_notifications(record.get("serverNotifications")),
        browser_egress_server_ids: strings(record.get("browserEgressServerIds")),
        usage_handoff_off_ids: strings(record.get("usageHandoffOffIds")),
        unreadable_servers: unreadable,
        unreadable_active_server_id: (!selectable && preserved_active).then(|| active.to_string()),
    })
}

/// `serializeStoredRemoteServers`.
pub fn serialize_stored_servers(state: &StoreState) -> Value {
    let id_of = |entry: &Map<String, Value>| entry.get("id").and_then(Value::as_str).map(str::to_string);
    let readable: Vec<&str> = state.servers.iter().map(StoredServer::id).collect();
    // `claims`: the first unreadable entry with the id of a readable server takes that server's place.
    let mut claims: Vec<(String, usize)> = Vec::new();
    for (index, preserved) in state.unreadable_servers.iter().enumerate() {
        if let Some(id) = id_of(&preserved.entry)
            && readable.contains(&id.as_str())
            && !claims.iter().any(|(claimed, _)| *claimed == id)
        {
            claims.push((id, index));
        }
    }
    let mut written: Vec<bool> = vec![false; state.unreadable_servers.len()];
    for (_, index) in &claims {
        written[*index] = true;
    }
    let mut servers: Vec<Value> = Vec::new();
    for server in &state.servers {
        for (index, preserved) in state.unreadable_servers.iter().enumerate() {
            if preserved.before_id.as_deref() != Some(server.id()) || written[index] {
                continue;
            }
            written[index] = true;
            servers.push(Value::Object(preserved.entry.clone()));
        }
        match claims.iter().find(|(id, _)| id == server.id()) {
            Some((_, index)) => servers.push(Value::Object(state.unreadable_servers[*index].entry.clone())),
            None => servers.push(server.to_value()),
        }
    }
    for (index, preserved) in state.unreadable_servers.iter().enumerate() {
        if !written[index] {
            servers.push(Value::Object(preserved.entry.clone()));
        }
    }
    let mut notifications = Map::new();
    for (server_id, entry) in &state.server_notifications {
        js::set_key(&mut notifications, server_id, entry.to_value());
    }
    let mut written = json!({
        "version": FILE_VERSION as u64,
        "activeServerId": state.unreadable_active_server_id.as_deref().unwrap_or(&state.active_server_id),
        "servers": servers,
        "hiddenHostIds": state.hidden_host_ids,
        "mutedServerIds": state.muted_server_ids,
        "serverNotifications": Value::Object(notifications),
        "browserEgressServerIds": state.browser_egress_server_ids,
    });
    if !state.usage_handoff_off_ids.is_empty() {
        written["usageHandoffOffIds"] = json!(state.usage_handoff_off_ids);
    }
    written
}

/// `withServerEntry`: the entry of `server_id` is removed and, when it is not empty, added again at the end (array
/// index keys keep their place, as in a JavaScript object).
fn with_server_entry(entries: &[(String, Notifications)], server_id: &str, entry: Notifications) -> Vec<(String, Notifications)> {
    let mut next: Vec<(String, Notifications)> = entries.iter().filter(|(id, _)| id != server_id).cloned().collect();
    if !entry.is_empty() {
        next.push((server_id.to_string(), entry));
    }
    next
}

/// The mute state of a server (`muteState`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MuteState {
    pub muted: bool,
    pub muted_until: Option<f64>,
}

/// The selection before a change (`ActiveSelection`).
#[derive(Debug, Clone, PartialEq)]
pub struct Selection {
    pub active_server_id: String,
    pub unreadable_active_server_id: Option<String>,
}

/// `PreservedHostIdentity`.
#[derive(Debug, Clone, PartialEq)]
pub struct PreservedIdentity {
    pub host_id: String,
    pub public_key: Option<String>,
    pub fingerprint: String,
}

impl StoreState {
    pub fn find(&self, server_id: &str) -> Option<&StoredServer> {
        self.servers.iter().find(|server| server.id() == server_id)
    }

    pub fn has(&self, server_id: &str) -> bool {
        self.find(server_id).is_some()
    }

    /// `require`: `error.remote.serverNotFound`.
    pub fn require(&self, server_id: &str) -> Outcome<StoredServer> {
        self.find(server_id).cloned().ok_or_else(|| Failure::text("error.remote.serverNotFound"))
    }

    pub fn selection(&self) -> Selection {
        Selection {
            active_server_id: self.active_server_id.clone(),
            unreadable_active_server_id: self.unreadable_active_server_id.clone(),
        }
    }

    pub fn preserved_identities(&self) -> Vec<PreservedIdentity> {
        self.unreadable_servers
            .iter()
            .filter_map(|preserved| {
                let id = preserved.entry.get("id").and_then(Value::as_str)?;
                Some(PreservedIdentity {
                    host_id: id.to_string(),
                    public_key: preserved.entry.get("publicKey").and_then(Value::as_str).map(str::to_string),
                    fingerprint: preserved.entry.get("fingerprint").and_then(Value::as_str).unwrap_or_default().to_string(),
                })
            })
            .collect()
    }

    pub fn is_hidden_host(&self, host_id: &str) -> bool {
        self.hidden_host_ids.iter().any(|id| id == host_id)
    }

    /// `setActiveServerId` (without the revision, which the store keeps).
    pub fn set_active(&mut self, server_id: &str) {
        self.unreadable_active_server_id = None;
        self.active_server_id = server_id.to_string();
    }

    /// `#forgetUnreadable`.
    pub fn forget_unreadable(&mut self, server_id: &str) {
        self.unreadable_servers.retain(|preserved| preserved.entry.get("id").and_then(Value::as_str) != Some(server_id));
        if self.unreadable_active_server_id.as_deref() == Some(server_id) {
            self.unreadable_active_server_id = None;
        }
    }

    pub fn has_unreadable(&self, server_id: &str) -> bool {
        self.unreadable_servers.iter().any(|preserved| preserved.entry.get("id").and_then(Value::as_str) == Some(server_id))
    }

    /// `muteState(serverId, now)`.
    pub fn mute_state(&self, server_id: &str, now: f64) -> MuteState {
        if self.muted_server_ids.iter().any(|id| id == server_id) {
            return MuteState { muted: true, muted_until: None };
        }
        match self.notifications(server_id).and_then(|entry| entry.muted_until) {
            Some(until) if until > now => MuteState { muted: true, muted_until: Some(until) },
            _ => MuteState { muted: false, muted_until: None },
        }
    }

    fn notifications(&self, server_id: &str) -> Option<&Notifications> {
        self.server_notifications.iter().find(|(id, _)| id == server_id).map(|(_, entry)| entry)
    }

    /// `notificationLevel(serverId)`.
    pub fn notification_level(&self, server_id: &str) -> String {
        self.notifications(server_id).and_then(|entry| entry.level.clone()).unwrap_or_else(|| "all".to_string())
    }

    /// `nextMuteExpiry(now)`.
    pub fn next_mute_expiry(&self, now: f64) -> Option<f64> {
        self.server_notifications
            .iter()
            .filter_map(|(_, entry)| entry.muted_until)
            .filter(|until| *until > now)
            .fold(None, |least: Option<f64>, until| Some(least.map_or(until, |least| least.min(until))))
    }

    /// The `mutedServerIds` and `serverNotifications` after `setMuted(serverId, muted, until)`.
    pub fn muted_change(&self, server_id: &str, muted: bool, until: Option<f64>) -> (Vec<String>, Vec<(String, Notifications)>) {
        let mut muted_ids: Vec<String> = self.muted_server_ids.iter().filter(|id| *id != server_id).cloned().collect();
        if muted && until.is_none() {
            muted_ids.push(server_id.to_string());
        }
        // `const { mutedUntil: _previous, ...entry } = ...`: the rest keeps only `level`.
        let level = self.notifications(server_id).and_then(|entry| entry.level.clone());
        let entry = match (muted, until) {
            (true, Some(until)) => Notifications { level, muted_until: Some(until), muted_first: false },
            _ => Notifications { level, muted_until: None, muted_first: false },
        };
        (muted_ids, with_server_entry(&self.server_notifications, server_id, entry))
    }

    /// The `serverNotifications` after `setNotificationLevel(serverId, level)` ("all" is not stored).
    pub fn level_change(&self, server_id: &str, level: &str) -> Vec<(String, Notifications)> {
        let muted_until = self.notifications(server_id).and_then(|entry| entry.muted_until);
        let entry = Notifications {
            level: (level != "all").then(|| level.to_string()),
            muted_until,
            muted_first: muted_until.is_some(),
        };
        with_server_entry(&self.server_notifications, server_id, entry)
    }

    pub fn usage_handoff_on(&self, server_id: &str) -> bool {
        !self.usage_handoff_off_ids.iter().any(|id| id == server_id)
    }

    pub fn shares_browser_egress(&self, server_id: &str) -> bool {
        self.browser_egress_server_ids.iter().any(|id| id == server_id)
    }
}

/// The file text of a state: `JSON.stringify(serializeStoredRemoteServers(state)) + "\n"`.
pub fn file_text(state: &StoreState) -> String {
    format!("{}\n", js::stringify(&serialize_stored_servers(state)))
}

/// What `load` found.
#[derive(Debug, PartialEq)]
pub enum Loaded {
    /// No file (`ENOENT`): the empty list.
    Missing,
    State(StoreState),
    /// The file was damaged, or it was gone and its good copy was there. `kept` is the damaged file under its new name
    /// (`<file>.corrupt-<ms>`), `last_good` the list of the good copy: it is in the file again.
    Damaged { kept: Option<PathBuf>, last_good: Option<StoreState> },
}

/// A list that stays as it is: no write replaces it (Electron did not start then).
#[derive(Debug, PartialEq)]
pub struct Unread {
    /// A newer version of the app wrote the list. `false`: the read failed.
    pub newer: bool,
    pub failure: Failure,
}

/// The newest version that this app writes.
const FILE_VERSION: f64 = 3.0;
/// The end of the name of the good copy (`<file>.last-good`): the last list that was read or written without a fault.
const LAST_GOOD: &str = "last-good";

fn beside(path: &Path, end: &str) -> PathBuf {
    let mut name = path.file_name().map(std::ffi::OsStr::to_os_string).unwrap_or_default();
    name.push(format!(".{end}"));
    path.with_file_name(name)
}

fn parse_file(bytes: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(bytes);
    js::parse(text.strip_prefix('\u{feff}').unwrap_or(&text))
}

fn read_last_good(path: &Path) -> Option<StoreState> {
    let bytes = std::fs::read(beside(path, LAST_GOOD)).ok()?;
    parse_file(&bytes).as_ref().and_then(read_stored_servers)
}

fn keep_last_good(path: &Path, content: &[u8]) {
    let copy = beside(path, LAST_GOOD);
    if std::fs::read(&copy).is_ok_and(|kept| kept == content) {
        return;
    }
    if let Err(error) = codebot_services::fsutil::write_bytes_atomically(&copy, content, false) {
        tracing::warn!(%error, "the copy of the server list could not be written");
    }
}

fn restore(path: &Path, last_good: Option<&StoreState>) {
    let Some(state) = last_good else { return };
    if let Err(error) = codebot_services::fsutil::write_atomically(path, &file_text(state), false) {
        tracing::warn!(%error, "the server list could not be written again");
    }
}

/// `RemoteStore.load`: read and decode the file. A damaged file gets another name, and the good copy takes its place.
pub fn load(path: &Path) -> Result<Loaded, Unread> {
    let failed = |error: std::io::Error| Unread { newer: false, failure: io_failure(&error) };
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let last_good = read_last_good(path).filter(|state| !state.servers.is_empty() || !state.unreadable_servers.is_empty());
            restore(path, last_good.as_ref());
            return Ok(if last_good.is_some() { Loaded::Damaged { kept: None, last_good } } else { Loaded::Missing });
        }
        Err(error) => return Err(failed(error)),
    };
    let value = parse_file(&bytes);
    if let Some(state) = value.as_ref().and_then(read_stored_servers) {
        keep_last_good(path, &bytes);
        return Ok(Loaded::State(state));
    }
    let version = value.as_ref().and_then(|value| value.get("version")).and_then(Value::as_f64);
    if version.is_some_and(|version| version > FILE_VERSION) {
        return Err(Unread { newer: true, failure: Failure::text("error.remote.serverListUnreadable") });
    }
    let kept = beside(path, &format!("corrupt-{}", js::now_ms() as u64));
    std::fs::rename(path, &kept).map_err(failed)?;
    let last_good = read_last_good(path);
    restore(path, last_good.as_ref());
    Ok(Loaded::Damaged { kept: Some(kept), last_good })
}

/// The error of a failed file operation: Node's `Error` with its `code` (`EACCES: permission denied`).
pub fn io_failure(error: &std::io::Error) -> Failure {
    match js::errno_code(error) {
        Some(code) => Failure::Referenced {
            message: format!("{code}: {}", errno_description(code)),
            reference: reference_from(&["errno", code]),
        },
        None => Failure::plain(error.to_string()),
    }
}

/// The error of a failed file call as Node words it: `ENOENT: no such file or directory, open '<path>'`, or
/// `EIO: i/o error, read` without a path.
pub fn io_failure_at(error: &std::io::Error, syscall: &str, path: Option<&str>) -> Failure {
    match js::errno_code(error) {
        Some(code) => Failure::Referenced {
            message: match path {
                Some(path) => format!("{code}: {}, {syscall} '{path}'", errno_description(code)),
                None => format!("{code}: {}, {syscall}", errno_description(code)),
            },
            reference: reference_from(&["errno", code]),
        },
        None => Failure::plain(error.to_string()),
    }
}

/// The libuv description of an error code (`uv_strerror`).
fn errno_description(code: &str) -> &'static str {
    match code {
        "EPERM" => "operation not permitted",
        "ENOENT" => "no such file or directory",
        "EIO" => "i/o error",
        "EBADF" => "bad file descriptor",
        "EACCES" => "permission denied",
        "EBUSY" => "resource busy or locked",
        "EEXIST" => "file already exists",
        "EXDEV" => "cross-device link not permitted",
        "ENOTDIR" => "not a directory",
        "EISDIR" => "illegal operation on a directory",
        "EINVAL" => "invalid argument",
        "EMFILE" => "too many open files",
        "ENOSPC" => "no space left on device",
        "EROFS" => "read-only file system",
        _ => "unknown error",
    }
}

/// The file of the store: one write at a time, in the order the writes were asked (`#writes`).
pub struct StoreFile {
    path: PathBuf,
    writes: tokio::sync::Mutex<()>,
    /// Set when the file could not be read at start: this app keeps the file as it is and every write fails with that
    /// error, so a newer list is never overwritten.
    blocked: std::sync::Mutex<Option<Failure>>,
    written: AtomicU64,
    /// The number of the write that the good copy has.
    copied: Arc<std::sync::Mutex<u64>>,
}

impl StoreFile {
    pub fn new(path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            path,
            writes: tokio::sync::Mutex::new(()),
            blocked: std::sync::Mutex::new(None),
            written: AtomicU64::new(0),
            copied: Arc::new(std::sync::Mutex::new(0)),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn block(&self, failure: Failure) {
        *self.blocked.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(failure);
    }

    /// Takes the write permit (`#writes.withPermit`).
    pub async fn permit(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.writes.lock().await
    }

    /// Writes the text atomically (`writeJsonFileAtomically`). Call it with the permit held.
    pub async fn write(&self, text: String) -> Outcome<()> {
        if let Some(failure) = self.blocked.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() {
            return Err(failure);
        }
        let path = self.path.clone();
        let copy = text.clone();
        tokio::task::spawn_blocking(move || codebot_services::fsutil::write_atomically(&path, &text, false))
            .await
            .map_err(|error| Failure::plain(error.to_string()))?
            .map_err(|error| io_failure(&error))?;
        self.copy_later(copy);
        Ok(())
    }

    /// The good copy follows the file. No caller waits for it, and an older text never replaces a newer one.
    fn copy_later(&self, text: String) {
        let number = self.written.fetch_add(1, Ordering::SeqCst) + 1;
        let (path, copied) = (self.path.clone(), Arc::clone(&self.copied));
        tokio::task::spawn_blocking(move || {
            let mut copied = copied.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if *copied < number {
                *copied = number;
                keep_last_good(&path, text.as_bytes());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(id: &str) -> Value {
        json!({"id": id, "name": "N", "apiUrl": "https://a", "fingerprint": "f", "username": "u",
               "encryptedToken": "t", "role": "member"})
    }

    #[test]
    fn reads_and_writes_the_same_file() {
        let file = json!({"version": 3, "activeServerId": "b", "servers": [server("a"), {"id": "x", "bad": true}, server("b")],
            "hiddenHostIds": ["h"], "mutedServerIds": [], "serverNotifications": {"a": {"mutedUntil": 5, "level": "nothing"}},
            "browserEgressServerIds": []});
        let state = read_stored_servers(&file).unwrap();
        assert_eq!(state.servers.len(), 2);
        assert_eq!(state.unreadable_servers[0].before_id.as_deref(), Some("b"));
        let text = file_text(&state);
        assert!(text.contains(r#""servers":[{"id":"a","name":"N","apiUrl":"https://a","fingerprint":"f","username":"u","encryptedToken":"t","remoteDesktopAvailable":false,"role":"member"},{"id":"x","bad":true},"#));
        assert!(text.contains(r#""serverNotifications":{"a":{"level":"nothing","mutedUntil":5}}"#));
    }

    #[test]
    fn an_unknown_version_is_not_read() {
        assert!(read_stored_servers(&json!({"version": 4, "activeServerId": "local", "servers": []})).is_none());
        assert!(read_stored_servers(&json!({"version": 1, "activeServerId": "local", "servers": []})).is_some());
    }

    fn list(ids: &[&str]) -> Value {
        json!({"version": 3, "activeServerId": "local", "servers": ids.iter().map(|id| server(id)).collect::<Vec<_>>(),
            "hiddenHostIds": [], "mutedServerIds": [], "serverNotifications": {}, "browserEgressServerIds": []})
    }

    fn ids(state: &StoreState) -> Vec<&str> {
        state.servers.iter().map(StoredServer::id).collect()
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn a_damaged_list_is_kept_and_the_good_copy_takes_its_place() {
        for damage in ["", "\0\0\0\0", "{\"version\":3,\"servers\":[{\"id\"", "[]", "{\"version\":3,\"activeServerId\":\"local\"}"] {
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().join("servers.json");
            std::fs::write(&path, list(&["a", "b"]).to_string()).unwrap();
            assert!(matches!(load(&path), Ok(Loaded::State(state)) if ids(&state) == ["a", "b"]));
            std::fs::write(&path, damage).unwrap();
            let Ok(Loaded::Damaged { kept: Some(kept), last_good: Some(state) }) = load(&path) else { panic!("{damage:?}") };
            assert_eq!(ids(&state), ["a", "b"]);
            assert_eq!(std::fs::read_to_string(&kept).unwrap(), damage);
            assert!(kept.file_name().unwrap().to_str().unwrap().starts_with("servers.json.corrupt-"));
            assert!(matches!(load(&path), Ok(Loaded::State(state)) if ids(&state) == ["a", "b"]), "the next start is normal");
        }
    }

    #[test]
    fn a_damaged_list_without_a_good_copy_is_kept() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("servers.json");
        assert_eq!(load(&path), Ok(Loaded::Missing));
        std::fs::write(&path, "{\"version\":3,").unwrap();
        let Ok(Loaded::Damaged { kept: Some(kept), last_good: None }) = load(&path) else { panic!("the list was read") };
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "{\"version\":3,");
        assert!(!path.exists());
        assert_eq!(load(&path), Ok(Loaded::Missing));
    }

    #[test]
    fn a_list_that_is_gone_comes_back_from_its_good_copy() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("servers.json");
        std::fs::write(&path, list(&["a"]).to_string()).unwrap();
        load(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(load(&path), Ok(Loaded::Damaged { kept: None, last_good: Some(state) }) if ids(&state) == ["a"]));
        std::fs::write(&path, list(&[]).to_string()).unwrap();
        load(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(load(&path), Ok(Loaded::Missing), "a good copy without servers tells nothing");
    }

    #[test]
    fn a_list_of_a_newer_version_stays_as_it_is() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("servers.json");
        std::fs::write(&path, list(&["a"]).to_string()).unwrap();
        load(&path).unwrap();
        let newer = json!({"version": 4, "servers": {"a": {}}}).to_string();
        std::fs::write(&path, &newer).unwrap();
        assert!(matches!(load(&path), Err(Unread { newer: true, .. })));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
        assert_eq!(names(folder.path()), ["servers.json", "servers.json.last-good"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_good_copy_follows_each_write() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("servers.json");
        let file = StoreFile::new(path.clone());
        for ids in [vec!["a"], vec!["a", "b"], vec!["b"]] {
            let _permit = file.permit().await;
            file.write(format!("{}\n", list(&ids))).await.unwrap();
        }
        let copied = || std::fs::read(beside(&path, LAST_GOOD)).is_ok_and(|copy| copy == std::fs::read(&path).unwrap());
        for _ in 0..200 {
            if copied() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(copied());
        assert_eq!(ids(&read_last_good(&path).unwrap()), ["b"]);
    }

    #[test]
    fn notification_entries_move_to_the_end() {
        let mut state = StoreState::default();
        state.servers.push(read_stored_server(&server("a")).unwrap());
        state.servers.push(read_stored_server(&server("b")).unwrap());
        state.server_notifications = state.level_change("a", "nothing");
        state.server_notifications = state.level_change("b", "needs-me");
        let (_, next) = state.muted_change("a", true, Some(10.0));
        state.server_notifications = next;
        let text = file_text(&state);
        assert!(text.contains(r#""serverNotifications":{"b":{"level":"needs-me"},"a":{"level":"nothing","mutedUntil":10}}"#), "{text}");
        state.server_notifications = state.level_change("a", "all");
        assert!(file_text(&state).contains(r#""a":{"mutedUntil":10}"#));
        state.server_notifications = state.level_change("a", "needs-me");
        assert!(file_text(&state).contains(r#""a":{"mutedUntil":10,"level":"needs-me"}"#));
    }
}
