//! The browser profiles and proxies of `agentAdmin`: `createBrowserProfileService` (src/main/browser-profile-service.ts)
//! with its stores (`BrowserProfileStore`, `BrowserProxyStore`: the `db:browser.*` port of `codebot_db::browser` on the
//! app database), the proxy password cipher (`safeStorageCipher("error.app.secretStorageUnavailable")`) and the input
//! decoders of packages/contracts `ipc-browser-profiles.ts` and `ipc-browser-proxies.ts`.
//!
//! The browser side (`BrowserHost`: tab sessions, closing tabs, proxy failures) is [`BrowserSessions`]. The browser of
//! the app installs its own with [`super::Prefs::install_browser`]; without one the answer is [`NoSessions`].
use std::cmp::Ordering;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, RwLock};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use codebot_db::endpoints::MainDb;
use codebot_db::schema::DbError;
use codebot_runtime::js_text::{is_js_space, js_trim, utf16_len};
use codebot_services::Cipher;
use icu_collator::options::{CollatorOptions, Strength};
use icu_collator::{Collator, CollatorBorrowed};
use serde_json::{Map, Value, json};

use super::agents::{agent_id, list_agents, require_agent, update_agent, wait};
use super::fail::{Failure, Outcome};
use super::inputs::{identifier, record};
use super::{Prefs, texts};

/// `BROWSER_PROFILE_LIMIT`.
pub const BROWSER_PROFILE_LIMIT: usize = 100;
/// `BROWSER_PROFILE_NAME_MAX`.
pub const BROWSER_PROFILE_NAME_MAX: usize = 60;
/// `BROWSER_PROXY_LIMIT`.
pub const BROWSER_PROXY_LIMIT: usize = 50;
/// `BROWSER_PROXY_ADDRESS_MAX`.
pub const BROWSER_PROXY_ADDRESS_MAX: usize = 2048;
/// `BROWSER_PROFILE_HUES`.
const BROWSER_PROFILE_HUES: [i64; 8] = [215, 30, 150, 320, 55, 185, 245, 0];
/// `AVATAR_HUES`.
const AVATAR_HUES: [i64; 10] = [0, 30, 55, 100, 150, 185, 215, 245, 280, 320];

/// `BrowserTabSession` (src/backend/browser-state.ts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabSession {
    Agent { key: String },
    Profile { profile_id: String },
}

/// The `BrowserHost` methods of the service. The defaults are the answers of a host without session tabs and without
/// session data.
pub trait BrowserSessions: Send + Sync {
    /// `tabIdsInSession(tabSession)`.
    fn tab_ids_in_session(&self, _session: &TabSession) -> Vec<String> {
        Vec::new()
    }

    /// `listTabSessions()`: the open tabs that have a tab session.
    fn list_tab_sessions(&self) -> Vec<(String, TabSession)> {
        Vec::new()
    }

    /// `close(tabId)`.
    fn close(&self, _tab_id: &str) -> Outcome<()> {
        Ok(())
    }

    /// `clearTabSession(tabSession)`: no session data, nothing to clear.
    fn clear_tab_session(&self, _session: &TabSession) -> Outcome<()> {
        Ok(())
    }

    /// `proxyFailure(proxyId)`: `"unreachable"`, `"signIn"` or null.
    fn proxy_failure(&self, _proxy_id: &str) -> Value {
        Value::Null
    }

    /// `forgetProxyFailure(proxyId)`.
    fn forget_proxy_failure(&self, _proxy_id: &str) {}

    /// `releaseProfileProxy(profileId)`: no proxy is applied to a session.
    fn release_profile_proxy(&self, _profile_id: &str) -> Outcome<()> {
        Ok(())
    }

    /// `browserEgress.online(memberId)`: the member's computer is connected for its proxy.
    fn computer_online(&self, _member_id: &str) -> bool {
        false
    }
}

/// No browser: no tab sessions.
pub struct NoSessions;

impl BrowserSessions for NoSessions {}

/// The state of the service: its stores, cipher and browser, and its `changes` semaphore.
pub struct BrowserProfiles {
    db: Arc<MainDb>,
    cipher: Arc<dyn Cipher + Sync>,
    sessions: RwLock<Arc<dyn BrowserSessions>>,
    changes: Mutex<()>,
}

impl BrowserProfiles {
    pub fn new(db: Arc<MainDb>, cipher: Arc<dyn Cipher + Sync>) -> Self {
        Self { db, cipher, sessions: RwLock::new(Arc::new(NoSessions)), changes: Mutex::new(()) }
    }

    pub fn install(&self, sessions: Arc<dyn BrowserSessions>) {
        *self.sessions.write().unwrap_or_else(PoisonError::into_inner) = sessions;
    }

    fn browser(&self) -> Arc<dyn BrowserSessions> {
        Arc::clone(&self.sessions.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// One `db:browser.<op>` call on the app database.
    fn store(&self, op: &str, input: Value) -> Outcome<Value> {
        self.db.call("db:init", &json!({})).map_err(|error| Failure::text(error.message))?;
        self.db
            .with_db(|db| codebot_db::browser::call(db, op, &input))
            .unwrap_or_else(|| Err(DbError::Message("The database is not open.".to_owned())))
            .map_err(|error| match error {
                DbError::Sqlite(error) => Failure::sqlite(&error),
                DbError::Message(message) => Failure::text(message),
                other => Failure::text(other.to_string()),
            })
    }

    fn profiles(&self) -> Outcome<Vec<Value>> {
        Ok(array(self.store("profileList", json!({}))?))
    }

    fn profile(&self, profile_id: &str) -> Outcome<Option<Value>> {
        Ok(Some(self.store("profileGet", json!({ "id": profile_id }))?).filter(|profile| !profile.is_null()))
    }

    fn proxies(&self) -> Outcome<Vec<Value>> {
        Ok(array(self.store("proxyList", json!({}))?))
    }

    fn proxy(&self, proxy_id: &str) -> Outcome<Option<Value>> {
        Ok(Some(self.store("proxyGet", json!({ "id": proxy_id }))?).filter(|proxy| !proxy.is_null()))
    }

    /// `proxies.assignments()`: profile id to proxy id, in the store's order.
    fn assignments(&self) -> Outcome<Vec<(String, String)>> {
        let assignments = self.store("proxyAssignments", json!({}))?;
        Ok(assignments
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(profile_id, proxy_id)| Some((profile_id.clone(), proxy_id.as_str()?.to_owned())))
            .collect())
    }

    fn proxy_of_profile(&self, profile_id: &str) -> Outcome<Option<String>> {
        Ok(self.store("proxyOfProfile", json!({ "profileId": profile_id }))?.as_str().map(str::to_owned))
    }

    /// `proxies.password(id)`: the sealed bytes, base64 as the store gives them.
    fn password(&self, proxy_id: &str) -> Outcome<Value> {
        self.store("proxyPassword", json!({ "id": proxy_id }))
    }
}

fn array(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}

fn text_of<'a>(value: &'a Value, field: &str) -> &'a str {
    value.get(field).and_then(Value::as_str).unwrap_or_default()
}

/// `agentBrowserSessionKey(agentId)`: the first 32 hex digits of the SHA-256 of the id.
pub fn agent_browser_session_key(agent_id: &str) -> String {
    codebot_db::provider_history::sha256_hex(agent_id.as_bytes())[..32].to_owned()
}

/// `agentBrowserProfile(agent)`.
pub fn agent_browser_profile(agent: &Value) -> Value {
    match agent.get("browserProfileId") {
        Some(profile_id) => json!({ "kind": "profile", "profileId": profile_id }),
        None if agent.get("ownBrowserSession") == Some(&Value::Bool(true)) => json!({ "kind": "agent" }),
        None => json!({ "kind": "shared" }),
    }
}

/// `nextBrowserProfileHue(used)`: the least used hue, the earliest on a tie.
pub fn next_browser_profile_hue(used: &[i64]) -> i64 {
    let count = |hue: i64| used.iter().filter(|candidate| **candidate == hue).count();
    BROWSER_PROFILE_HUES
        .iter()
        .fold(BROWSER_PROFILE_HUES[0], |best, &hue| if count(hue) < count(best) { hue } else { best })
}

/// `a.localeCompare(b, undefined, { sensitivity: "accent" }) === 0`: ICU collation at the secondary strength (case is
/// equal, accents are not).
fn same_name(left: &str, right: &str) -> bool {
    static ACCENT: LazyLock<Option<CollatorBorrowed<'static>>> = LazyLock::new(|| {
        let mut options = CollatorOptions::default();
        options.strength = Some(Strength::Secondary);
        Collator::try_new(Default::default(), options).ok()
    });
    match ACCENT.as_ref() {
        Some(collator) => collator.compare(left, right) == Ordering::Equal,
        None => left.to_lowercase() == right.to_lowercase(),
    }
}

pub mod parse {
    //! The input decoders of `ipc-browser-profiles.ts` and `ipc-browser-proxies.ts`.
    use super::*;

    fn invalid<T>(message: &str) -> Outcome<T> {
        Err(Failure::invalid(message))
    }

    /// `isBrowserProfileId` / `isBrowserProxyId`: 32 lower-case hex digits.
    pub fn hex_id(value: Option<&Value>) -> Option<&str> {
        super::super::inputs::hex_id(value)
    }

    /// `isAvatarHue`.
    pub fn avatar_hue(value: Option<&Value>) -> Option<i64> {
        let hue = value?.as_f64()?;
        AVATAR_HUES.iter().copied().find(|candidate| *candidate as f64 == hue)
    }

    /// `browserProfileName`.
    pub fn browser_profile_name(value: Option<&Value>) -> Option<String> {
        let name = js_trim(value?.as_str()?);
        let length = utf16_len(name);
        (length > 0 && length <= BROWSER_PROFILE_NAME_MAX).then(|| name.to_owned())
    }

    fn require_name(value: Option<&Value>) -> Outcome<String> {
        browser_profile_name(value).map_or_else(|| invalid("Invalid browser profile name."), Ok)
    }

    /// `parseBrowserProfileName`.
    pub fn profile_name(value: &Value) -> Outcome<String> {
        require_name(Some(value))
    }

    /// `parseBrowserProfileId`.
    pub fn profile_id(value: &Value) -> Outcome<String> {
        hex_id(Some(value)).map_or_else(|| invalid("Invalid browser profile."), |id| Ok(id.to_owned()))
    }

    /// `parseUpdateBrowserProfileInput`.
    pub fn update_profile(value: &Value) -> Outcome<Value> {
        let Some(input) = record(value) else { return invalid("Invalid browser profile.") };
        let profile_id = profile_id(input.get("profileId").unwrap_or(&Value::Null))?;
        let hue = input.get("hue");
        let hue = match hue {
            None => None,
            Some(hue) => Some(avatar_hue(Some(hue)).map_or_else(|| invalid("Invalid browser profile color."), Ok)?),
        };
        let Some(name) = input.get("name") else {
            return match hue {
                None => invalid("Invalid browser profile."),
                Some(hue) => Ok(json!({ "profileId": profile_id, "hue": hue })),
            };
        };
        let name = require_name(Some(name))?;
        Ok(match hue {
            None => json!({ "profileId": profile_id, "name": name }),
            Some(hue) => json!({ "profileId": profile_id, "name": name, "hue": hue }),
        })
    }

    /// `parseClearBrowserDataInput`.
    pub fn clear_data(value: &Value) -> Outcome<Value> {
        if let Some(input) = record(value).filter(|input| input.len() == 1) {
            if let Some(profile_id) = hex_id(input.get("profileId")) {
                return Ok(json!({ "profileId": profile_id }));
            }
            if let Some(agent_id) = identifier(input.get("agentId")) {
                return Ok(json!({ "agentId": agent_id }));
            }
        }
        invalid("Invalid browser data target.")
    }

    /// `parseBrowserProxyId`.
    fn proxy_id(value: Option<&Value>) -> Outcome<String> {
        hex_id(value).map_or_else(|| invalid("Invalid browser proxy."), |id| Ok(id.to_owned()))
    }

    fn address_text(value: Option<&Value>) -> Option<&str> {
        value?.as_str().filter(|text| utf16_len(text) <= BROWSER_PROXY_ADDRESS_MAX)
    }

    /// `parseSaveBrowserProxyInput`.
    pub fn save_proxy(value: &Value) -> Outcome<Value> {
        const TEXT: &str = "Invalid browser proxy.";
        let Some(input) = record(value) else { return invalid(TEXT) };
        let Some(address) = address_text(input.get("address")) else { return invalid(TEXT) };
        let Some(proxy_id_value) = input.get("proxyId") else { return Ok(json!({ "address": address })) };
        let keep = input.get("keepPassword");
        let Some(previous) = address_text(input.get("previousAddress")) else { return invalid(TEXT) };
        if keep.is_some_and(|keep| !keep.is_boolean()) {
            return invalid(TEXT);
        }
        Ok(json!({
            "proxyId": proxy_id(Some(proxy_id_value))?,
            "previousAddress": previous,
            "keepPassword": keep == Some(&Value::Bool(true)),
            "address": address,
        }))
    }

    /// `parseDeleteBrowserProxyInput`.
    pub fn delete_proxy(value: &Value) -> Outcome<Value> {
        const TEXT: &str = "Invalid browser proxy.";
        let Some(input) = record(value) else { return invalid(TEXT) };
        let Some(profile_ids) = input.get("profileIds").and_then(Value::as_array) else { return invalid(TEXT) };
        if profile_ids.len() > BROWSER_PROFILE_LIMIT || !profile_ids.iter().all(|id| hex_id(Some(id)).is_some()) {
            return invalid(TEXT);
        }
        Ok(json!({ "proxyId": proxy_id(input.get("proxyId"))?, "profileIds": profile_ids }))
    }

    /// `parseSetBrowserProfileProxyInput`.
    pub fn set_profile_proxy(value: &Value) -> Outcome<Value> {
        let Some(input) = record(value) else { return invalid("Invalid browser profile.") };
        let Some(profile_id) = hex_id(input.get("profileId")) else { return invalid("Invalid browser profile.") };
        let proxy_id = match input.get("proxyId") {
            Some(Value::Null) => Value::Null,
            other => json!(proxy_id(other)?),
        };
        Ok(json!({ "profileId": profile_id, "proxyId": proxy_id }))
    }

    /// `parseUpdateAgentBrowserProfileInput`.
    pub fn update_agent_profile(value: &Value) -> Outcome<Value> {
        super::super::inputs::update_agent_browser_profile(value)
    }
}

pub mod address {
    //! `parseBrowserProxyAddress` and `browserProxyAddressText` (`ipc-browser-proxies.ts`).
    use super::*;

    /// A parsed proxy address.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ProxyAddress {
        pub scheme: &'static str,
        pub host: String,
        pub port: u32,
        pub username: Option<String>,
        pub password: Option<String>,
    }

    fn scheme(text: &str) -> Option<(&'static str, u32)> {
        match text {
            "socks5" => Some(("socks5", 1080)),
            "http" => Some(("http", 80)),
            "https" => Some(("https", 443)),
            _ => None,
        }
    }

    /// `PROXY_HOST`: dotted labels of `[A-Za-z0-9-]` (1 to 63, no dash at an edge) or a bracketed IPv6 literal.
    pub fn proxy_host(host: &str) -> bool {
        if let Some(inner) = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            return !inner.is_empty()
                && inner.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b':' || byte == b'.');
        }
        !host.is_empty()
            && host.split('.').all(|label| {
                let bytes = label.as_bytes();
                !bytes.is_empty()
                    && bytes.len() <= 63
                    && bytes.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
                    && bytes[0] != b'-'
                    && bytes[bytes.len() - 1] != b'-'
            })
    }

    /// `PROXY_PORT`: 1 to 5 digits.
    fn proxy_port(port: &str) -> bool {
        !port.is_empty() && port.len() <= 5 && port.bytes().all(|byte| byte.is_ascii_digit())
    }

    /// `decodeURIComponent`, `None` when it throws.
    fn decode_uri_component(text: &str) -> Option<String> {
        let bytes = text.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'%' {
                let hex = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok().filter(|_| hex.bytes().all(|b| b.is_ascii_hexdigit()))?);
                index += 3;
            } else {
                out.push(bytes[index]);
                index += 1;
            }
        }
        String::from_utf8(out).ok()
    }

    /// `signInPart`.
    fn sign_in_part(text: &str) -> Option<String> {
        (!text.is_empty()).then(|| decode_uri_component(text).unwrap_or_else(|| text.to_owned()))
    }

    /// `hostAndPort`.
    fn host_and_port(value: &str, port_required: bool) -> Option<(String, Option<String>)> {
        let text = value.strip_suffix('/').unwrap_or(value);
        let bracket = if text.starts_with('[') { text.find(']') } else { None };
        let colon = match bracket {
            None => text.rfind(':'),
            Some(at) => text[at..].find(':').map(|index| index + at),
        };
        if bracket.is_none() && text.find(':') != colon {
            return None;
        }
        match colon {
            None => (!port_required).then(|| (text.to_owned(), None)),
            Some(colon) => {
                let port = &text[colon + 1..];
                proxy_port(port).then(|| (text[..colon].to_owned(), Some(port.to_owned())))
            }
        }
    }

    /// `addressParts`: host, port, user name and password.
    fn address_parts(rest: &str, port_required: bool) -> Option<(String, Option<String>, String, String)> {
        let fields: Vec<&str> = if rest.starts_with('[') { Vec::new() } else { rest.split(':').collect() };
        if fields.len() >= 4 && proxy_host(fields[0]) && proxy_port(fields[1]) && !fields[2].contains('@') {
            return Some((
                fields[0].to_owned(),
                Some(fields[1].to_owned()),
                fields[2].to_owned(),
                fields[3..].join(":"),
            ));
        }
        let at = rest.rfind('@');
        let (host, port) = host_and_port(&rest[at.map_or(0, |at| at + 1)..], port_required)?;
        let sign_in = at.map_or("", |at| &rest[..at]);
        let (username, password) = sign_in.split_once(':').unwrap_or((sign_in, ""));
        Some((host, port, username.to_owned(), password.to_owned()))
    }

    /// `/^([A-Za-z][A-Za-z0-9+.-]*):\/\//u`: the scheme and the length of the prefix.
    fn scheme_prefix(value: &str) -> Option<(&str, usize)> {
        let end = value.find("://")?;
        let name = &value[..end];
        let mut chars = name.chars();
        let first = chars.next()?;
        (first.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)))
            .then_some((name, end + 3))
    }

    /// `parseBrowserProxyAddress(text)`.
    pub fn parse(text: &str) -> Option<ProxyAddress> {
        let value = js_trim(text);
        if value.is_empty() || utf16_len(value) > BROWSER_PROXY_ADDRESS_MAX || value.chars().any(is_js_space) {
            return None;
        }
        let prefix = scheme_prefix(value);
        let (scheme, default_port) =
            scheme(&prefix.map_or_else(|| "http".to_owned(), |(name, _)| name.to_lowercase()))?;
        let (host, port, username, password) =
            address_parts(&value[prefix.map_or(0, |(_, length)| length)..], prefix.is_none())?;
        let host = host.to_lowercase();
        if !proxy_host(&host) {
            return None;
        }
        let port = match port {
            None => default_port,
            Some(port) => port.parse().ok()?,
        };
        if !(1..=65_535).contains(&port) {
            return None;
        }
        let username = sign_in_part(&username);
        let password = sign_in_part(&password);
        if username.is_none() && password.is_some() {
            return None;
        }
        let too_long = |part: &Option<String>| part.as_ref().is_some_and(|part| part.len() > 255);
        if scheme == "socks5" && (too_long(&username) || too_long(&password)) {
            return None;
        }
        Some(ProxyAddress { scheme, host, port, username, password })
    }

    /// `encodeURIComponent`.
    fn encode_uri_component(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for byte in text.bytes() {
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                out.push(byte as char);
            } else {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
        out
    }

    /// `browserProxyAddressText(proxy)` of a stored proxy (`scheme`, `host`, `port`, `username`).
    pub fn text(proxy: &Value) -> String {
        let user = proxy
            .get("username")
            .and_then(Value::as_str)
            .map_or_else(String::new, |username| format!("{}@", encode_uri_component(username)));
        format!(
            "{}://{user}{}:{}",
            text_of(proxy, "scheme"),
            text_of(proxy, "host"),
            proxy.get("port").unwrap_or(&Value::Null)
        )
    }
}

/// What the browser reads from the app for its tab sessions: the `browserProfile`, `profileExists`, `profileProxy` and
/// `onProxyStatusChanged` options that application-services.ts gives `BrowserHost`. A browser with tab sessions calls
/// these when it opens an agent's tab (`#agentTabSession`, `#setSessionProxy`).
impl Prefs {
    /// `browserProfile(agentId)`: `agentBrowserProfile(agent)`, `{ kind: "shared" }` for an agent the store does not have.
    pub fn agent_browser_profile_of(&self, agent_id: &str) -> Outcome<Value> {
        let agent = super::agents::find_agent(list_agents(&self.services)?, agent_id);
        Ok(agent.map_or_else(|| json!({ "kind": "shared" }), |agent| agent_browser_profile(&agent)))
    }

    /// `profileExists(profileId)`: `browserProfileStore.get(profileId) !== undefined`.
    pub fn browser_profile_exists(&self, profile_id: &str) -> Outcome<bool> {
        Ok(self.browser.profile(profile_id)?.is_some())
    }

    /// `profileProxy(profileId)`: `browserProxyConnection(proxies, cipher, profileId)`, the profile's proxy with its
    /// password opened (`{ kind: "address", proxyId, scheme, host, port, username, password }` or
    /// `{ kind: "computer", proxyId, memberId }`), `None` without one. The password never goes to a window.
    pub fn browser_profile_proxy(&self, profile_id: &str) -> Outcome<Option<Value>> {
        let Some(proxy_id) = self.browser.proxy_of_profile(profile_id)? else { return Ok(None) };
        let Some(proxy) = self.browser.proxy(&proxy_id)? else { return Ok(None) };
        if proxy.get("kind").and_then(Value::as_str) == Some("computer") {
            return Ok(Some(json!({ "kind": "computer", "proxyId": proxy["id"], "memberId": proxy["memberId"] })));
        }
        let password = match self.browser.password(&proxy_id)?.as_str() {
            None => Value::Null,
            Some(sealed) => {
                let bytes = STANDARD.decode(sealed).map_err(|error| Failure::text(error.to_string()))?;
                json!(self.browser.cipher.decrypt(&bytes).map_err(|error| Failure::text(error.message))?)
            }
        };
        Ok(Some(json!({
            "kind": "address",
            "proxyId": proxy["id"],
            "scheme": proxy["scheme"],
            "host": proxy["host"],
            "port": proxy["port"],
            "username": proxy["username"],
            "password": password,
        })))
    }

    /// `onProxyStatusChanged()`: `notifyBrowserProfilesChanged`, so the profile list shows the proxy's new state.
    pub fn browser_proxy_status_changed(&self) {
        wait(self.services.agents().notify_browser_profiles_changed());
    }
}

impl Prefs {
    fn require_profile(&self, profile_id: &str) -> Outcome<Value> {
        self.browser.profile(profile_id)?.ok_or_else(|| Failure::text(texts::BROWSER_PROFILE_NOT_FOUND))
    }

    /// `requireFreeName(name, profileId?)`.
    fn require_free_name(&self, name: &str, profile_id: Option<&str>) -> Outcome<()> {
        let taken = self
            .browser
            .profiles()?
            .iter()
            .any(|profile| Some(text_of(profile, "id")) != profile_id && same_name(text_of(profile, "name"), name));
        if taken { Err(Failure::text(texts::BROWSER_PROFILE_NAME_TAKEN)) } else { Ok(()) }
    }

    /// `summary(profile, agentList)`.
    fn profile_summary(&self, profile: &Value, agents: &[Value]) -> Value {
        let id = text_of(profile, "id");
        let agent_ids: Vec<&str> = agents
            .iter()
            .filter(|agent| agent.get("browserProfileId").and_then(Value::as_str) == Some(id))
            .filter_map(agent_id)
            .collect();
        let tabs = self.browser.browser().tab_ids_in_session(&TabSession::Profile { profile_id: id.to_owned() });
        json!({ "id": id, "name": profile["name"], "hue": profile["hue"], "agentIds": agent_ids, "tabCount": tabs.len() })
    }

    /// `serialized(change)`: one change at a time, then `onChanged` (`notifyBrowserProfilesChanged`) when it is done.
    fn browser_change<T>(&self, change: impl FnOnce() -> Outcome<T>) -> Outcome<T> {
        let done = {
            let _one_at_a_time = self.browser.changes.lock().unwrap_or_else(PoisonError::into_inner);
            change()?
        };
        wait(self.services.agents().notify_browser_profiles_changed());
        Ok(done)
    }

    /// `closeAndClear(tabSession)`.
    fn close_and_clear(&self, session: &TabSession) -> Outcome<()> {
        let browser = self.browser.browser();
        for tab_id in browser.tab_ids_in_session(session) {
            browser.close(&tab_id)?;
        }
        browser.clear_tab_session(session)
    }

    /// `closeProfileTabs(profileIds)`.
    fn close_profile_tabs(&self, profile_ids: &[String]) -> Outcome<()> {
        let browser = self.browser.browser();
        for profile_id in profile_ids {
            for tab_id in browser.tab_ids_in_session(&TabSession::Profile { profile_id: profile_id.clone() }) {
                browser.close(&tab_id)?;
            }
            browser.release_profile_proxy(profile_id)?;
        }
        Ok(())
    }

    /// `list()`.
    pub(super) fn list_browser_profiles(&self) -> Outcome<Value> {
        let agents = list_agents(&self.services)?;
        let profiles: Vec<Value> =
            self.browser.profiles()?.iter().map(|profile| self.profile_summary(profile, &agents)).collect();
        let shared: Vec<&str> = agents
            .iter()
            .filter(|agent| agent_browser_profile(agent)["kind"] == "shared")
            .filter_map(agent_id)
            .collect();
        Ok(json!({ "profiles": profiles, "sharedAgentIds": shared }))
    }

    /// `create(name)`.
    pub(super) fn create_browser_profile(&self, name: &str) -> Outcome<Value> {
        self.browser_change(|| {
            let profiles = self.browser.profiles()?;
            if profiles.len() >= BROWSER_PROFILE_LIMIT {
                return Err(Failure::text(texts::browser_profile_limit(BROWSER_PROFILE_LIMIT)));
            }
            self.require_free_name(name, None)?;
            let used: Vec<i64> = profiles.iter().filter_map(|profile| profile["hue"].as_i64()).collect();
            let created =
                self.browser.store("profileCreate", json!({ "name": name, "hue": next_browser_profile_hue(&used) }))?;
            Ok(self.profile_summary(&created, &list_agents(&self.services)?))
        })
    }

    /// `update({ profileId, name?, hue? })`.
    pub(super) fn update_browser_profile(&self, input: &Value) -> Outcome<Value> {
        self.browser_change(|| {
            let profile_id = text_of(input, "profileId");
            let mut profile = self.require_profile(profile_id)?;
            if let Some(name) = input.get("name").and_then(Value::as_str) {
                self.require_free_name(name, Some(profile_id))?;
                self.browser.store("profileRename", json!({ "id": profile_id, "name": name }))?;
                profile["name"] = json!(name);
            }
            if let Some(hue) = input.get("hue") {
                self.browser.store("profileSetHue", json!({ "id": profile_id, "hue": hue }))?;
                profile["hue"] = hue.clone();
            }
            Ok(self.profile_summary(&profile, &list_agents(&self.services)?))
        })
    }

    /// `clear(input)`.
    pub(super) fn clear_browser_data(&self, input: &Value) -> Outcome<Value> {
        self.browser_change(|| {
            let session = match input.get("profileId").and_then(Value::as_str) {
                Some(profile_id) => {
                    self.require_profile(profile_id)?;
                    TabSession::Profile { profile_id: profile_id.to_owned() }
                }
                None => {
                    let agent_id = text_of(input, "agentId");
                    require_agent(&self.services, agent_id)?;
                    TabSession::Agent { key: agent_browser_session_key(agent_id) }
                }
            };
            self.close_and_clear(&session)?;
            Ok(Value::Null)
        })
    }

    /// `delete(profileId)`.
    pub(super) fn delete_browser_profile(&self, profile_id: &str) -> Outcome<Value> {
        self.browser_change(|| {
            self.require_profile(profile_id)?;
            for agent in list_agents(&self.services)? {
                if agent.get("browserProfileId").and_then(Value::as_str) == Some(profile_id) {
                    let id = agent_id(&agent).unwrap_or_default();
                    update_agent(&self.services, json!({ "agentId": id, "ownBrowserSession": false }))?;
                }
            }
            self.close_and_clear(&TabSession::Profile { profile_id: profile_id.to_owned() })?;
            self.browser.store("profileDelete", json!({ "id": profile_id }))?;
            Ok(Value::Null)
        })
    }

    /// `readAgent(agentId)`.
    pub(super) fn read_agent_browser_profile(&self, agent_id: &str) -> Outcome<Value> {
        Ok(agent_browser_profile(&require_agent(&self.services, agent_id)?))
    }

    /// `updateAgent({ agentId, profile })`.
    pub(super) fn update_agent_browser_profile(&self, input: &Value) -> Outcome<Value> {
        self.browser_change(|| {
            let agent_id = text_of(input, "agentId");
            let profile = &input["profile"];
            require_agent(&self.services, agent_id)?;
            let update = match profile["kind"].as_str() {
                Some("profile") => {
                    let profile_id = text_of(profile, "profileId");
                    self.require_profile(profile_id)?;
                    json!({ "agentId": agent_id, "browserProfileId": profile_id })
                }
                kind => json!({ "agentId": agent_id, "ownBrowserSession": kind == Some("agent") }),
            };
            Ok(agent_browser_profile(&update_agent(&self.services, update)?))
        })
    }

    /// `tabProfiles()`.
    pub(super) fn browser_tab_profiles(&self) -> Outcome<Value> {
        let profiles = self.browser.profiles()?;
        let tabs: Vec<Value> = self
            .browser
            .browser()
            .list_tab_sessions()
            .into_iter()
            .filter_map(|(tab_id, session)| match session {
                TabSession::Agent { .. } => Some(json!({ "tabId": tab_id, "name": null, "hue": null })),
                TabSession::Profile { profile_id } => profiles
                    .iter()
                    .find(|profile| text_of(profile, "id") == profile_id)
                    .map(|profile| json!({ "tabId": tab_id, "name": profile["name"], "hue": profile["hue"] })),
            })
            .collect();
        Ok(Value::Array(tabs))
    }

    fn profiles_of(proxy_id: &str, assignments: &[(String, String)]) -> Vec<String> {
        assignments.iter().filter(|(_, id)| id == proxy_id).map(|(profile_id, _)| profile_id.clone()).collect()
    }

    /// `proxySummary(proxy, assignments)`.
    fn proxy_summary(&self, proxy: &Value, assignments: &[(String, String)]) -> Value {
        let id = text_of(proxy, "id");
        json!({
            "id": id,
            "scheme": proxy["scheme"],
            "host": proxy["host"],
            "port": proxy["port"],
            "username": proxy["username"],
            "hasPassword": proxy["hasPassword"],
            "profileIds": Self::profiles_of(id, assignments),
            "failure": self.browser.browser().proxy_failure(id),
        })
    }

    /// `computerSummary(proxy, undefined, assignments)` (the local app has no requesting member).
    fn computer_summary(&self, proxy: &Value, members: &[Value], assignments: &[(String, String)]) -> Value {
        let id = text_of(proxy, "id");
        let member_id = text_of(proxy, "memberId");
        let name = members.iter().find(|member| member.get("id").and_then(Value::as_str) == Some(member_id)).map_or(
            Value::Null,
            |member| match member.get("name") {
                Some(name) if !name.is_null() => name.clone(),
                _ => member.get("username").cloned().unwrap_or(Value::Null),
            },
        );
        let browser = self.browser.browser();
        json!({
            "id": id,
            "memberId": member_id,
            "name": name,
            "online": browser.computer_online(member_id),
            "mine": false,
            "profileIds": Self::profiles_of(id, assignments),
            "failure": browser.proxy_failure(id),
        })
    }

    /// `listProxies()`.
    pub(super) fn list_browser_proxies(&self) -> Outcome<Value> {
        let assignments = self.browser.assignments()?;
        let all = self.browser.proxies()?;
        let members = if all.iter().any(|proxy| proxy["kind"] == "computer") {
            wait(self.services.host().team_members())
        } else {
            Vec::new()
        };
        let proxies: Vec<Value> = all
            .iter()
            .filter(|proxy| proxy["kind"] == "address")
            .map(|proxy| self.proxy_summary(proxy, &assignments))
            .collect();
        let computers: Vec<Value> = all
            .iter()
            .filter(|proxy| proxy["kind"] == "computer")
            .map(|proxy| self.computer_summary(proxy, &members, &assignments))
            .collect();
        Ok(json!({ "proxies": proxies, "computers": computers }))
    }

    fn require_proxy(&self, proxy_id: &str) -> Outcome<Value> {
        self.browser.proxy(proxy_id)?.ok_or_else(|| Failure::text(texts::BROWSER_PROXY_NOT_FOUND))
    }

    fn require_address(&self, proxy_id: &str) -> Outcome<Value> {
        let proxy = self.require_proxy(proxy_id)?;
        if proxy["kind"] == "address" { Ok(proxy) } else { Err(Failure::text(texts::BROWSER_PROXY_NOT_FOUND)) }
    }

    /// `saveProxy({ proxyId?, previousAddress?, keepPassword?, address })`.
    pub(super) fn save_browser_proxy(&self, input: &Value) -> Outcome<Value> {
        self.browser_change(|| {
            let proxy_id = input.get("proxyId").and_then(Value::as_str);
            let parsed = address::parse(text_of(input, "address"))
                .ok_or_else(|| Failure::text(texts::BROWSER_PROXY_ADDRESS_INVALID))?;
            let existing = proxy_id.map(|id| self.require_address(id)).transpose()?;
            if let Some(existing) = &existing {
                if address::text(existing) != text_of(input, "previousAddress") {
                    return Err(Failure::text(texts::BROWSER_PROXY_CHANGED));
                }
            }
            let all: Vec<Value> =
                self.browser.proxies()?.into_iter().filter(|proxy| proxy["kind"] == "address").collect();
            if existing.is_none() && all.len() >= BROWSER_PROXY_LIMIT {
                return Err(Failure::text(texts::browser_proxy_limit(BROWSER_PROXY_LIMIT)));
            }
            let taken = all.iter().any(|proxy| {
                Some(text_of(proxy, "id")) != proxy_id
                    && text_of(proxy, "scheme") == parsed.scheme
                    && text_of(proxy, "host") == parsed.host
                    && proxy["port"].as_u64() == Some(u64::from(parsed.port))
                    && proxy.get("username").and_then(Value::as_str) == parsed.username.as_deref()
            });
            if taken {
                return Err(Failure::text(texts::BROWSER_PROXY_TAKEN));
            }
            if parsed.password.is_some() && !self.browser.cipher.can_persist() {
                return Err(Failure::text(texts::SECRET_STORAGE_UNAVAILABLE));
            }
            let kept = match &existing {
                Some(existing) if input["keepPassword"] == true && parsed.username.is_some() => {
                    self.browser.password(text_of(existing, "id"))?
                }
                _ => Value::Null,
            };
            let password = match &parsed.password {
                None => kept,
                Some(password) => json!(
                    STANDARD
                        .encode(self.browser.cipher.encrypt(password).map_err(|error| Failure::text(error.message))?)
                ),
            };
            let mut row = Map::new();
            row.insert("scheme".into(), json!(parsed.scheme));
            row.insert("host".into(), json!(parsed.host));
            row.insert("port".into(), json!(parsed.port));
            row.insert("username".into(), json!(parsed.username));
            row.insert("password".into(), password);
            let (id, changed) = match &existing {
                None => (
                    self.browser.store("proxyCreate", Value::Object(row))?.as_str().unwrap_or_default().to_owned(),
                    false,
                ),
                Some(existing) => {
                    let id = text_of(existing, "id").to_owned();
                    row.insert("id".into(), json!(id));
                    self.browser.store("proxyUpdate", Value::Object(row))?;
                    (id, true)
                }
            };
            if changed {
                self.browser.browser().forget_proxy_failure(&id);
                let profile_ids = Self::profiles_of(&id, &self.browser.assignments()?);
                self.close_profile_tabs(&profile_ids)?;
            }
            let saved = self.require_address(&id)?;
            Ok(self.proxy_summary(&saved, &self.browser.assignments()?))
        })
    }

    /// `deleteProxy({ proxyId, profileIds })`.
    pub(super) fn delete_browser_proxy(&self, input: &Value) -> Outcome<Value> {
        self.browser_change(|| {
            let proxy_id = text_of(input, "proxyId");
            self.require_proxy(proxy_id)?;
            let users = Self::profiles_of(proxy_id, &self.browser.assignments()?);
            let seen: Vec<&str> =
                input["profileIds"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            if users.len() != seen.len() || users.iter().any(|profile_id| !seen.contains(&profile_id.as_str())) {
                return Err(Failure::text(texts::BROWSER_PROXY_CHANGED));
            }
            self.browser.store("proxyDelete", json!({ "id": proxy_id }))?;
            self.browser.browser().forget_proxy_failure(proxy_id);
            self.close_profile_tabs(&users)?;
            Ok(Value::Null)
        })
    }

    /// `setProfileProxy({ profileId, proxyId })`.
    pub(super) fn set_browser_profile_proxy(&self, input: &Value) -> Outcome<Value> {
        self.browser_change(|| {
            let profile_id = text_of(input, "profileId");
            let proxy_id = input["proxyId"].as_str();
            self.require_profile(profile_id)?;
            if let Some(proxy_id) = proxy_id {
                self.require_proxy(proxy_id)?;
            }
            if self.browser.proxy_of_profile(profile_id)?.as_deref() != proxy_id {
                self.browser.store("proxyAssign", json!({ "profileId": profile_id, "proxyId": proxy_id }))?;
                self.close_profile_tabs(&[profile_id.to_owned()])?;
            }
            Ok(Value::Null)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_addresses_parse_as_in_the_contracts() {
        let parsed = |text: &str| address::parse(text).map(|a| (a.scheme, a.host, a.port, a.username, a.password));
        assert_eq!(parsed("HTTP://Example.com/"), Some(("http", "example.com".into(), 80, None, None)));
        assert_eq!(parsed("Example.com:3128"), Some(("http", "example.com".into(), 3128, None, None)));
        assert_eq!(
            parsed("socks5://u%20s:p@h:1"),
            Some(("socks5", "h".into(), 1, Some("u s".into()), Some("p".into())))
        );
        assert_eq!(
            parsed("h:8080:user:pa:ss"),
            Some(("http", "h".into(), 8080, Some("user".into()), Some("pa:ss".into())))
        );
        assert_eq!(parsed("https://[::1]:9/"), Some(("https", "[::1]".into(), 9, None, None)));
        assert_eq!(parsed("ftp://h"), None);
        assert_eq!(parsed("h"), None, "without a scheme the port is required");
        assert_eq!(parsed("http://:p@h"), None, "a password needs a user name");
        assert_eq!(parsed("http://h:0"), None);
        assert_eq!(parsed("a b"), None);
        assert_eq!(parsed("http://u%zz@h"), Some(("http", "h".into(), 80, Some("u%zz".into()), None)));
        let text = address::text(&json!({ "scheme": "http", "host": "h", "port": 80, "username": "a b@c" }));
        assert_eq!(text, "http://a%20b%40c@h:80");
    }

    #[test]
    fn the_hues_and_names_follow_the_contracts() {
        assert_eq!(next_browser_profile_hue(&[]), 215);
        assert_eq!(next_browser_profile_hue(&[215]), 30);
        assert_eq!(next_browser_profile_hue(&[215, 30, 150, 320, 55, 185, 245, 0]), 215);
        assert!(same_name("Work", "work"));
        assert!(!same_name("Résumé", "Resume"));
        assert_eq!(agent_browser_session_key("a1").len(), 32);
        assert_eq!(parse::profile_name(&json!("  Work  ")).unwrap(), "Work");
        assert_eq!(parse::profile_name(&json!("")).unwrap_err().message, "Invalid browser profile name.");
        let id = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            parse::update_profile(&json!({ "profileId": id, "hue": 30.0 })).unwrap(),
            json!({ "profileId": id, "hue": 30 })
        );
        assert_eq!(
            parse::update_profile(&json!({ "profileId": id, "hue": 31 })).unwrap_err().message,
            "Invalid browser profile color."
        );
        assert_eq!(
            parse::clear_data(&json!({ "agentId": "a1", "x": 1 })).unwrap_err().message,
            "Invalid browser data target."
        );
    }
}
