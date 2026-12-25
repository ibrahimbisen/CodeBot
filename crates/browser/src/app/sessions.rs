//! Tab sessions (W-10): the tabs of an agent with its own browser profile keep their own cookies, storage and proxy
//! (`#agentTabSession`, `#applyProfileProxy`, `clearTabSession`, `releaseProfileProxy` of src/backend/browser-host.ts).
//!
//! Electron keeps a session in a `persist:` partition of the same browser. Chrome keeps a profile in a folder, and a
//! CDP browser context lives in memory only, so here each session is its own Chrome ([`Host`]) with its own profile
//! folder under `<userData>/codebot-rust-browser-sessions` (`profiles::profile_dir`). A proxy is a launch option of
//! Chrome (`--proxy-server`), so a profile whose proxy changed gets a new Chrome for its session.
//!
//! [`Hosts`] sends each host call to the Chrome of the tab (by the host tab id of `tabId`), the main one otherwise.
use super::text::{AppError, AppResult};
use crate::host::Host;
use crate::profiles::{self, TabSession};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// What the browser reads from the app for its tab sessions: the `browserProfile`, `profileExists`, `profileProxy` and
/// `onProxyStatusChanged` options that application-services.ts gives `BrowserHost` (the core's `Prefs` answers them).
/// The calls may read the app database: the browser runs them on a blocking thread.
pub trait TabSessionOptions: Send + Sync {
    /// `browserProfile(agentId)`: `{kind: "shared"}`, `{kind: "agent"}` or `{kind: "profile", profileId}`.
    fn browser_profile(&self, agent_id: &str) -> Result<Value, String>;
    /// `profileExists(profileId)`.
    fn profile_exists(&self, profile_id: &str) -> Result<bool, String>;
    /// `profileProxy(profileId)`: `{kind: "address", proxyId, scheme, host, port, username, password}` (the password
    /// opened), `{kind: "computer", proxyId, memberId}`, or none.
    fn profile_proxy(&self, profile_id: &str) -> Result<Option<Value>, String>;
    /// `onProxyStatusChanged()`.
    fn proxy_status_changed(&self) {}
}

/// The folder of the sessions' Chrome profiles.
pub fn sessions_root(user_data: &Path) -> PathBuf {
    user_data.join("codebot-rust-browser-sessions")
}

/// `storedTabSession`.
pub fn stored_session(agent_session: Option<&str>, profile: Option<&str>) -> Option<TabSession> {
    match (profile, agent_session) {
        (Some(profile_id), _) => Some(TabSession::Profile { profile_id: profile_id.to_string() }),
        (None, Some(key)) => Some(TabSession::Agent { key: key.to_string() }),
        (None, None) => None,
    }
}

/// `storedTabSessionFields`: `(agentSession, profile)` of a saved tab.
pub fn stored_fields(session: Option<&TabSession>) -> (Option<String>, Option<String>) {
    match session {
        None => (None, None),
        Some(TabSession::Agent { key }) => (Some(key.clone()), None),
        Some(TabSession::Profile { profile_id }) => {
            (Some(profiles::agent_browser_session_key(&format!("browser-profile:{profile_id}"))), Some(profile_id.clone()))
        }
    }
}

/// The session of `browserProfile(agentId)` (`#agentTabSession` without the existence check): None for a shared one.
pub fn session_of_profile(profile: &Value, agent_id: &str) -> Option<TabSession> {
    match profile["kind"].as_str() {
        Some("agent") => Some(TabSession::Agent { key: profiles::agent_browser_session_key(agent_id) }),
        Some("profile") => Some(TabSession::Profile { profile_id: profile["profileId"].as_str().unwrap_or("").to_string() }),
        _ => None,
    }
}

/// The launch options of a profile's proxy: `proxyConnection` for an address, `proxyComputerMemberId` for a computer.
pub fn proxy_launch(params: &mut Value, proxy: Option<&Value>) {
    let Some(proxy) = proxy else { return };
    if proxy["kind"] == json!("computer") {
        params["proxyComputerMemberId"] = proxy["memberId"].clone();
    } else {
        params["proxyConnection"] = json!({
            "scheme": proxy["scheme"],
            "host": proxy["host"],
            "port": proxy["port"],
            "username": proxy["username"],
            "password": proxy["password"],
        });
    }
}

const PROXY_ERRORS: [(&str, &str); 8] = [
    ("ERR_PROXY_CONNECTION_FAILED", "unreachable"),
    ("ERR_SOCKS_CONNECTION_FAILED", "unreachable"),
    ("ERR_TUNNEL_CONNECTION_FAILED", "unreachable"),
    ("ERR_PROXY_CERTIFICATE_INVALID", "unreachable"),
    ("ERR_MANDATORY_PROXY_CONFIGURATION_FAILED", "unreachable"),
    ("ERR_PROXY_AUTH_UNSUPPORTED", "signIn"),
    ("ERR_PROXY_AUTH_REQUESTED", "signIn"),
    ("ERR_PROXY_AUTH_REQUESTED_WITH_NO_CONNECTION", "signIn"),
];
const PAGE_END: &str = "location.protocol === 'chrome-error:' ? document.documentElement.textContent : String(performance.getEntriesByType('navigation')[0]?.responseStatus ?? '')";

fn network_error(text: &str) -> Option<&str> {
    let name = &text[text.find("ERR_")?..];
    Some(&name[..name.find(|c: char| !c.is_ascii_uppercase() && c != '_').unwrap_or(name.len())])
}

fn proxy_error(text: &str) -> Option<&'static str> {
    let name = network_error(text)?;
    PROXY_ERRORS.iter().find(|(known, _)| *known == name).map(|(_, failure)| *failure)
}

/// The Chrome of one session.
pub(crate) struct SessionHost {
    pub host: Arc<Host>,
    /// `JSON.stringify(proxy)` of the proxy it was started with.
    pub proxy_key: String,
    pub tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for SessionHost {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// The main Chrome and the sessions' ones, and which one has each host tab.
pub(crate) struct Hosts {
    main: Arc<Host>,
    sessions: Mutex<HashMap<String, Arc<SessionHost>>>,
    tabs: Mutex<HashMap<String, String>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Hosts {
    pub fn new(main: Arc<Host>) -> Arc<Hosts> {
        Arc::new(Hosts { main, sessions: Mutex::default(), tabs: Mutex::default() })
    }

    pub fn main(&self) -> &Arc<Host> {
        &self.main
    }

    /// The Chrome of a host tab: its session's, else the main one.
    pub fn of_tab(&self, host_tab_id: &str) -> Arc<Host> {
        let partition = lock(&self.tabs).get(host_tab_id).cloned();
        partition.and_then(|p| lock(&self.sessions).get(&p).map(|s| s.host.clone())).unwrap_or_else(|| self.main.clone())
    }

    /// A host method on the Chrome of `params.tabId` (the main one without a tab).
    pub async fn handle(&self, method: &str, params: Value) -> crate::Res<Value> {
        let tab = params["tabId"].as_str().map(String::from);
        let host = tab.as_deref().map_or_else(|| self.main.clone(), |t| self.of_tab(t));
        let out = host.handle(method, params).await;
        if method == "closeTab"
            && let Some(t) = tab
        {
            lock(&self.tabs).remove(&t);
        }
        out
    }

    pub fn session(&self, partition: &str) -> Option<Arc<SessionHost>> {
        lock(&self.sessions).get(partition).cloned()
    }

    pub fn insert(&self, partition: &str, session: SessionHost) -> Arc<SessionHost> {
        let session = Arc::new(session);
        lock(&self.sessions).insert(partition.to_string(), session.clone());
        session
    }

    /// The session's Chrome leaves the list (the caller shuts it down); its tabs are forgotten.
    pub fn remove(&self, partition: &str) -> Option<Arc<SessionHost>> {
        lock(&self.tabs).retain(|_, p| p != partition);
        lock(&self.sessions).remove(partition)
    }

    pub fn note_tab(&self, host_tab_id: &str, partition: &str) {
        lock(&self.tabs).insert(host_tab_id.to_string(), partition.to_string());
    }

    pub fn session_hosts(&self) -> Vec<Arc<SessionHost>> {
        lock(&self.sessions).values().cloned().collect()
    }
}

fn partition(session: &TabSession) -> String {
    profiles::browser_tab_partition(session)
}

impl super::BrowserApp {
    /// The session of a tab (`storedTabSession` of its saved fields).
    pub(super) fn tab_session(tab: &super::AppTab) -> Option<TabSession> {
        stored_session(tab.agent_session.as_deref(), tab.profile.as_deref())
    }

    pub(super) fn tab_partition(tab: &super::AppTab) -> Option<String> {
        Self::tab_session(tab).as_ref().map(partition)
    }

    /// The options, on a blocking thread (they may read the app database).
    async fn ask<T: Send + 'static>(&self, f: impl FnOnce(&dyn TabSessionOptions) -> Result<T, String> + Send + 'static) -> AppResult<Option<T>> {
        let Some(options) = self.session_options.clone() else { return Ok(None) };
        let answer = tokio::task::spawn_blocking(move || f(options.as_ref())).await.map_err(|e| AppError::new(e.to_string()))?;
        answer.map(Some).map_err(AppError::new)
    }

    /// `#agentTabSession`: the session of the agent's browser profile; none for the shared one (or without options).
    pub(crate) async fn agent_tab_session(&self, agent_id: &str) -> AppResult<Option<TabSession>> {
        let agent = agent_id.to_string();
        let answer = self
            .ask(move |o| {
                let profile = o.browser_profile(&agent)?;
                let exists = match profile["kind"].as_str() {
                    Some("profile") => o.profile_exists(profile["profileId"].as_str().unwrap_or(""))?,
                    _ => true,
                };
                Ok((profile, exists))
            })
            .await?;
        let Some((profile, exists)) = answer else { return Ok(None) };
        if !exists {
            return Err(AppError::text("error.backend.browserProfileMissing", &[]));
        }
        Ok(session_of_profile(&profile, agent_id))
    }

    /// `profileExists` (true without options).
    pub(crate) async fn profile_exists(&self, profile_id: &str) -> bool {
        let id = profile_id.to_string();
        !matches!(self.ask(move |o| o.profile_exists(&id)).await, Ok(Some(false)))
    }

    async fn profile_proxy(&self, session: &TabSession) -> AppResult<Option<Value>> {
        let TabSession::Profile { profile_id } = session else { return Ok(None) };
        let id = profile_id.clone();
        Ok(self.ask(move |o| o.profile_proxy(&id)).await?.flatten())
    }

    /// The Chrome of a session, started with the profile's proxy now (`#applyProfileProxy`): a profile whose proxy
    /// changed gets a new Chrome (its open tabs load their page again in it when used).
    pub(crate) async fn session_host(&self, session: &TabSession) -> AppResult<Arc<Host>> {
        let proxy = self.profile_proxy(session).await?;
        let key = serde_json::to_string(&proxy).unwrap_or_default();
        let partition = partition(session);
        let _one = self.proxy_lock.lock().await;
        if let Some(current) = self.hosts.session(&partition) {
            if current.proxy_key == key {
                return Ok(current.host.clone());
            }
            self.drop_session_host(&partition).await;
        }
        Ok(self.start_session_host(session, proxy).await?.host.clone())
    }

    async fn start_session_host(&self, session: &TabSession, proxy: Option<Value>) -> AppResult<Arc<SessionHost>> {
        let partition = partition(session);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Value>(1_024);
        let host = Host::new(tx);
        let mut frames = host.pane_frames();
        let (me, hosts, part) = (self.me.clone(), self.hosts.clone(), partition.clone());
        // The session's events go to the same handler as the main ones, with the session's partition.
        let events = self.rt.spawn(async move {
            while let Some(mut event) = rx.recv().await {
                let Some(app) = me.upgrade() else { break };
                let payload = &mut event["payload"];
                if payload["kind"] == json!("tab.created")
                    && let Some(id) = payload["tabId"].as_str()
                {
                    hosts.note_tab(id, &part);
                }
                payload["session"] = json!(part);
                app.host_event_boxed(payload).await;
            }
        });
        let me = self.me.clone();
        let pane_frames = self.rt.spawn(async move {
            loop {
                match frames.recv().await {
                    Ok(f) => match me.upgrade() {
                        Some(app) => {
                            app.pane.frame(&f);
                            app.remote_frame(&f);
                        }
                        None => break,
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        });
        let mut params = super::launch_params(&self.config);
        params["session"] = match session {
            TabSession::Agent { key } => json!({"kind": "agent", "key": key}),
            TabSession::Profile { profile_id } => json!({"kind": "profile", "profileId": profile_id}),
        };
        params["profilesRoot"] = json!(sessions_root(&self.config.user_data));
        proxy_launch(&mut params, proxy.as_ref());
        let key = serde_json::to_string(&proxy).unwrap_or_default();
        let started = SessionHost { host: host.clone(), proxy_key: key, tasks: vec![events, pane_frames] };
        if let Err(e) = host.handle("launch", params).await {
            host.shutdown().await;
            return Err(AppError::from(e));
        }
        Ok(self.hosts.insert(&partition, started))
    }

    /// The session's Chrome ends; its tabs lose their page and load it again when used (`browser_lost`).
    async fn drop_session_host(&self, partition: &str) {
        let Some(old) = self.hosts.remove(partition) else { return };
        let changed = {
            let mut s = super::lock(&self.state);
            let mut changed = false;
            for t in s.tabs.iter_mut().filter(|t| t.host_id.is_some() && Self::tab_session(t).is_some_and(|x| profiles::browser_tab_partition(&x) == partition)) {
                t.host_id = None;
                if let Some(w) = t.watcher.take() {
                    w.abort();
                }
                t.loading = false;
                t.pending_restore = true;
                changed = true;
            }
            changed
        };
        old.host.shutdown().await;
        if changed {
            self.apply_view();
            self.emit_changed();
        }
    }

    /// `tabIdsInSession`.
    pub fn tab_ids_in_session(&self, session: &TabSession) -> Vec<String> {
        let s = super::lock(&self.state);
        s.tabs.iter().filter(|t| Self::tab_session(t).as_ref() == Some(session)).map(|t| t.id.clone()).collect()
    }

    /// `listTabSessions`: the tabs that have a session.
    pub fn list_tab_sessions(&self) -> Vec<(String, TabSession)> {
        let s = super::lock(&self.state);
        s.tabs.iter().filter_map(|t| Self::tab_session(t).map(|x| (t.id.clone(), x))).collect()
    }

    /// `clearTabSession`: refused while a tab uses the session; else its Chrome ends and its profile folder (cookies,
    /// storage, cache) is emptied. The cleared profile keeps a marker so the Electron cookies of its partition are not
    /// imported again.
    pub async fn clear_tab_session(&self, session: &TabSession) -> AppResult<()> {
        if !self.tab_ids_in_session(session).is_empty() {
            return Err(AppError::text("error.backend.browserSessionInUse", &[]));
        }
        let Some(folder) = profiles::profile_dir(&sessions_root(&self.config.user_data), session) else { return Ok(()) };
        let partition = partition(session);
        let _one = self.proxy_lock.lock().await;
        if let Some(old) = self.hosts.remove(&partition) {
            old.host.shutdown().await;
        }
        if !folder.exists() {
            return Ok(());
        }
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            // Chrome may hold its files for a moment after it ended (Windows).
            let mut tries = 0;
            loop {
                match std::fs::remove_dir_all(&folder) {
                    Ok(()) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(e) if tries >= 20 => return Err(e),
                    Err(_) => {
                        tries += 1;
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                }
            }
            crate::cookie_import::mark_cleared(&folder).map_err(|e| std::io::Error::other(e.to_string()))
        })
        .await
        .map_err(|e| AppError::new(e.to_string()))?
        .map_err(|e| AppError::new(e.to_string()))
    }

    /// `clearAgentSession`.
    pub async fn clear_agent_session(&self, agent_id: &str) -> AppResult<()> {
        self.clear_tab_session(&TabSession::Agent { key: profiles::agent_browser_session_key(agent_id) }).await
    }

    /// `releaseProfileProxy`: a session with no tab drops a proxy the profile no longer has.
    pub async fn release_profile_proxy(&self, profile_id: &str) -> AppResult<()> {
        let session = TabSession::Profile { profile_id: profile_id.to_string() };
        let partition = partition(&session);
        if self.hosts.session(&partition).is_none() || !self.tab_ids_in_session(&session).is_empty() {
            return Ok(());
        }
        let key = serde_json::to_string(&self.profile_proxy(&session).await?).unwrap_or_default();
        let _one = self.proxy_lock.lock().await;
        let Some(current) = self.hosts.session(&partition) else { return Ok(()) };
        if current.proxy_key == key || !self.tab_ids_in_session(&session).is_empty() {
            return Ok(());
        }
        if let Some(old) = self.hosts.remove(&partition) {
            old.host.shutdown().await;
        }
        Ok(())
    }

    fn tab_proxy(&self, tab_id: &str) -> Option<(Value, Arc<Host>, String)> {
        let (session, host_id) = {
            let state = super::lock(&self.state);
            let tab = state.tab(tab_id)?;
            (Self::tab_session(tab)?, tab.host_id.clone()?)
        };
        let host = self.hosts.session(&partition(&session))?;
        let proxy: Value = serde_json::from_str(&host.proxy_key).ok()?;
        proxy.is_object().then(|| (proxy, host.host.clone(), host_id))
    }

    pub(super) async fn load_ended(&self, tab_id: &str, error: Option<&str>) -> Option<AppError> {
        let Some((proxy, host, host_id)) = self.tab_proxy(tab_id) else {
            let error = error?;
            return match network_error(error) {
                Some(_) if proxy_error(error).is_some() => Some(AppError::text("error.backend.browserSystemProxyFailed", &[])),
                Some(name) if name.starts_with("ERR_CERT") => Some(AppError::text("error.backend.browserCertificateUntrusted", &[])),
                _ => None,
            };
        };
        let page = match error {
            Some(error) => error.to_string(),
            None => {
                let end = host.handle("eval", json!({"tabId": host_id, "expression": PAGE_END})).await;
                end.ok().and_then(|answer| answer["value"].as_str().map(String::from)).unwrap_or_default()
            }
        };
        let reported = host.handle("relayFailure", json!({})).await.ok().and_then(|answer| answer["failure"].as_str().map(String::from));
        let computer = proxy["kind"] == json!("computer");
        if let Some(named) = proxy_error(&page) {
            let failure = reported.unwrap_or_else(|| named.to_string());
            self.note_proxy_load(&proxy, Some(failure.as_str()).filter(|failure| *failure != "address")).await;
            let name = proxy["host"].as_str().unwrap_or_default();
            return Some(match (computer, failure.as_str()) {
                (true, "address") => AppError::text("error.backend.browserProxyComputerLocalAddress", &[]),
                (true, _) => AppError::text("error.backend.browserProxyComputerUnreachable", &[]),
                (false, "signIn") => AppError::text("error.backend.browserProxySignInRefused", &[("name", name)]),
                (false, _) => AppError::text("error.backend.browserProxyUnreachable", &[("name", name)]),
            });
        }
        match network_error(&page) {
            Some("ERR_EMPTY_RESPONSE") => Some(AppError::text("error.backend.browserProfileProxyOrSiteClosed", &[])),
            Some(name) if name.starts_with("ERR_CERT") => Some(AppError::text("error.backend.browserCertificateUntrusted", &[])),
            None if error.is_none() => {
                let failure = match (reported.as_deref(), page.as_str()) {
                    (Some("signIn"), _) | (_, "407") => Some("signIn"),
                    (Some("unreachable"), "502") => Some("unreachable"),
                    _ => None,
                };
                self.note_proxy_load(&proxy, failure).await;
                None
            }
            _ => None,
        }
    }

    async fn note_proxy_load(&self, proxy: &Value, failure: Option<&str>) {
        let Some(proxy_id) = proxy["proxyId"].as_str() else { return };
        {
            let mut failures = super::lock(&self.proxy_failures);
            if failures.get(proxy_id).map(|(known, _)| known.as_str()) == failure {
                return;
            }
            match failure {
                Some(failure) => {
                    let member = proxy["memberId"].as_str().filter(|_| proxy["kind"] == json!("computer")).map(String::from);
                    failures.insert(proxy_id.to_string(), (failure.to_string(), member));
                }
                None => {
                    failures.remove(proxy_id);
                }
            }
        }
        let _ = self
            .ask(|options| {
                options.proxy_status_changed();
                Ok(())
            })
            .await;
    }

    /// `proxyFailure(proxyId)`: `"unreachable"`, `"signIn"`, or none.
    pub fn proxy_failure(&self, proxy_id: &str) -> Option<String> {
        super::lock(&self.proxy_failures).get(proxy_id).map(|(failure, _)| failure.clone())
    }

    /// `forgetProxyFailure(proxyId)`.
    pub fn forget_proxy_failure(&self, proxy_id: &str) {
        super::lock(&self.proxy_failures).remove(proxy_id);
    }

    /// `forgetComputerFailures(memberId)`.
    pub fn forget_computer_failures(&self, member_id: &str) {
        super::lock(&self.proxy_failures).retain(|_, (_, member)| member.as_deref() != Some(member_id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_fields_round_trip_as_browser_state_ts() {
        let key = profiles::agent_browser_session_key("agent-1");
        let agent = TabSession::Agent { key: key.clone() };
        assert_eq!(stored_fields(Some(&agent)), (Some(key.clone()), None));
        assert_eq!(stored_session(Some(&key), None), Some(agent));
        let id = "a".repeat(32);
        let profile = TabSession::Profile { profile_id: id.clone() };
        let (session, saved) = stored_fields(Some(&profile));
        assert_eq!(session, Some(profiles::agent_browser_session_key(&format!("browser-profile:{id}"))));
        assert_eq!(saved.as_deref(), Some(id.as_str()));
        assert_eq!(stored_session(session.as_deref(), saved.as_deref()), Some(profile));
        assert_eq!(stored_fields(None), (None, None));
        assert_eq!(stored_session(None, None), None);
    }

    #[test]
    fn a_proxy_error_is_known_by_its_name() {
        assert_eq!(proxy_error("Navigation failed: net::ERR_PROXY_CONNECTION_FAILED"), Some("unreachable"));
        assert_eq!(proxy_error("Navigation failed: net::ERR_PROXY_AUTH_REQUESTED_WITH_NO_CONNECTION"), Some("signIn"));
        assert_eq!(proxy_error("net::ERR_TUNNEL_CONNECTION_FAILED at https://a.test/"), Some("unreachable"));
        assert_eq!(proxy_error("Navigation failed: net::ERR_NAME_NOT_RESOLVED"), None);
        assert_eq!(proxy_error("Navigation timed out waiting for the page to load."), None);
        assert_eq!(network_error("Navigation failed: net::ERR_CERT_DATE_INVALID"), Some("ERR_CERT_DATE_INVALID"));
    }

    #[test]
    fn sessions_of_profiles_as_agent_tab_session() {
        assert_eq!(session_of_profile(&json!({"kind": "shared"}), "a"), None);
        assert_eq!(session_of_profile(&json!({"kind": "agent"}), "a"), Some(TabSession::Agent { key: profiles::agent_browser_session_key("a") }));
        assert_eq!(
            session_of_profile(&json!({"kind": "profile", "profileId": "b".repeat(32)}), "a"),
            Some(TabSession::Profile { profile_id: "b".repeat(32) })
        );
    }

    #[test]
    fn proxy_launch_options() {
        let mut p = json!({});
        proxy_launch(&mut p, None);
        assert_eq!(p, json!({}));
        proxy_launch(&mut p, Some(&json!({"kind": "computer", "proxyId": "x", "memberId": "m"})));
        assert_eq!(p["proxyComputerMemberId"], "m");
        let mut p = json!({});
        let address = json!({"kind": "address", "proxyId": "x", "scheme": "http", "host": "h", "port": 8080, "username": "u", "password": "p"});
        proxy_launch(&mut p, Some(&address));
        assert_eq!(p["proxyConnection"], json!({"scheme": "http", "host": "h", "port": 8080, "username": "u", "password": "p"}));
    }
}
