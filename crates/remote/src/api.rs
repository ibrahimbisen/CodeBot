//! Sunshine REST calls (HTTPS, pinned certificate, basic auth), Moonlight Web calls (HTTP, auth header) and Moonlight
//! bootstrap/pairing. Port of `sunshineJsonEffect`, `sunshineRequestEffect`, `waitForHttpsEffect`, `waitForHttpEffect`,
//! `moonlightJsonEffect`, `#bootstrapMoonlightEffect`, `#pairMoonlightEffect`, `#waitForPairingRequestEffect`,
//! `#assertEmbeddedPermissionsEffect`, and the display merge of `#getSunshineDisplaysEffect`.
//! Error texts are the English strings of the `error.backend.*` keys.

use crate::http::{self, HttpError, Request};
use crate::process::ProcEvent;
use crate::sunshine::{self, ReadyFn};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc;

pub const MOONLIGHT_STREAMER_SLOTS: u32 = 4;
const PAIRING_WAIT: Duration = Duration::from_secs(10);
const PAIRING_POLL: Duration = Duration::from_millis(200);
/// `READINESS_ATTEMPT_TIMEOUT_MS` is the cap of one readiness attempt.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("Sunshine API failed with HTTP {0}.")]
    Sunshine(u16),
    #[error("Moonlight API failed with HTTP {0}.")]
    Moonlight(u16),
    #[error("Moonlight pairing failed with HTTP {0}.")]
    PairingHttp(u16),
    #[error("{0}")]
    Http(#[from] HttpError),
    #[error("Moonlight returned an empty response.")]
    EmptyResponse,
    #[error("unexpected response: {0}")]
    Decode(String),
    #[error("Moonlight has no paired local host.")]
    NoHost,
    #[error("Sunshine did not publish the Desktop application.")]
    NoDesktop,
    #[error("Sunshine returned ambiguous local pairing requests.")]
    AmbiguousPairing,
    #[error("Sunshine did not receive the expected local pairing request.")]
    NoPairingRequest,
    #[error("Moonlight rejected Sunshine pairing.")]
    RejectedPairing,
    #[error("Moonlight did not return a pairing PIN.")]
    NoPin,
    #[error("Moonlight pairing did not complete.")]
    PairingIncomplete,
    #[error("Moonlight Web is not an CodeBot embedded build.")]
    NotEmbedded,
    #[error("io: {0}")]
    Io(String),
}

impl ApiError {
    pub fn code(&self) -> &'static str {
        match self {
            ApiError::Sunshine(_) => "SUNSHINE_HTTP",
            ApiError::Moonlight(_) => "MOONLIGHT_HTTP",
            ApiError::Http(HttpError::Timeout) => "TIMEOUT",
            ApiError::Http(HttpError::TlsUnexpected) => "TLS_UNEXPECTED",
            ApiError::Decode(_) => "DECODE",
            _ => "REMOTE_API",
        }
    }
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(bytes).map_err(|e| ApiError::Decode(e.to_string()))
}

// ---- schemas (TS Effect Schema in sunshine-moonlight-runtime.ts) ----

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Allowed {
    Allowed,
    Blocked,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DisplaysState {
    Allowed,
    Unavailable,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SetupStatus {
    pub host_name: String,
    pub username: String,
    pub screen_recording: Allowed,
    pub accessibility: Allowed,
    pub gui_session: Allowed,
    pub displays: DisplaysState,
    pub restart_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TestStatus {
    pub active: bool,
    pub mouse: bool,
    pub keyboard: bool,
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeDisplay {
    pub id: String,
    pub name: String,
    pub x: Option<i64>,
    pub y: Option<i64>,
}

#[derive(Deserialize)]
struct DisplaysDoc {
    displays: Vec<NativeDisplay>,
}
#[derive(Debug, Deserialize)]
struct Pairing {
    id: String,
    name: String,
    address: String,
}
#[derive(Deserialize)]
struct PairingsDoc {
    pairings: Vec<Pairing>,
}
#[derive(Deserialize)]
struct MoonlightHost {
    host_id: i64,
    paired: Paired,
}
#[derive(Deserialize, PartialEq, Eq)]
enum Paired {
    Paired,
    NotPaired,
}
#[derive(Deserialize)]
struct HostsDoc {
    hosts: Vec<MoonlightHost>,
}
#[derive(Deserialize)]
struct CreatedHostDoc {
    host: MoonlightHost,
}
#[derive(Deserialize)]
struct AppsDoc {
    apps: Vec<App>,
}
#[derive(Deserialize)]
struct App {
    app_id: i64,
    title: String,
}
#[derive(Deserialize)]
struct RoleDoc {
    role: Role,
}
#[derive(Deserialize)]
struct Role {
    permissions: Permissions,
}
#[derive(Deserialize)]
struct Permissions {
    allow_transport_webrtc: bool,
    allow_transport_websockets: bool,
}

fn validate_setup(s: SetupStatus) -> Result<SetupStatus, ApiError> {
    if s.host_name.chars().count() > 255 || s.username.chars().count() > 255 {
        return Err(ApiError::Decode("name too long".into()));
    }
    Ok(s)
}
fn validate_test(t: TestStatus) -> Result<TestStatus, ApiError> {
    if !(t.code.is_empty() || (t.code.len() == 4 && t.code.bytes().all(|b| b.is_ascii_digit()))) {
        return Err(ApiError::Decode("bad test code".into()));
    }
    Ok(t)
}

// ---- Sunshine ----

#[derive(Debug, Clone)]
pub struct SunshineApi {
    pub https_port: u32,
    pub username: String,
    pub password: String,
    pub cert_path: PathBuf,
}

impl SunshineApi {
    async fn req(&self, method: &str, path: &str, body: Option<String>) -> Result<http::Response, ApiError> {
        let der = http::load_pinned(&self.cert_path).await?;
        let mut headers = vec![];
        if method == "GET" {
            headers.push(("Accept".to_string(), "application/json".to_string()));
        } else {
            headers.push(("Content-Type".to_string(), "application/json".to_string()));
        }
        Ok(http::request(
            self.https_port,
            Request {
                method: method.into(),
                path: path.into(),
                headers,
                body: body.map(String::into_bytes),
                basic_auth: Some((self.username.clone(), self.password.clone())),
                pinned_der: Some(der),
                timeout: None,
            },
        )
        .await?)
    }

    /// `sunshineJsonEffect`: GET, any status >= 300 is an error, body is JSON.
    pub async fn get_bytes(&self, path: &str) -> Result<Vec<u8>, ApiError> {
        let mut r = self.req("GET", path, None).await?;
        if r.status >= 300 {
            return Err(ApiError::Sunshine(r.status));
        }
        Ok(r.bytes().await?)
    }

    /// `sunshineRequestEffect`: POST, wait for the whole answer, status >= 300 is an error.
    pub async fn post(&self, path: &str, body: &Value) -> Result<(), ApiError> {
        let mut r = self.req("POST", path, Some(body.to_string())).await?;
        r.drain().await?;
        if r.status >= 300 {
            return Err(ApiError::Sunshine(r.status));
        }
        Ok(())
    }

    pub async fn setup(&self) -> Result<SetupStatus, ApiError> {
        validate_setup(decode(&self.get_bytes("/api/codebot/setup").await?)?)
    }

    /// `test`: for start/stop POST the action first, then read the status.
    pub async fn test(&self, action: &str, selected_display_id: Option<&str>) -> Result<TestStatus, ApiError> {
        if action != "status" {
            self.post("/api/codebot/test", &json!({ "action": action, "displayId": selected_display_id.unwrap_or("") })).await?;
        }
        validate_test(decode(&self.get_bytes("/api/codebot/test").await?)?)
    }

    pub async fn switch_display(&self, display_id: &str) -> Result<(), ApiError> {
        self.post("/api/codebot/display", &json!({ "displayId": display_id })).await
    }

    pub async fn native_displays(&self) -> Result<Vec<NativeDisplay>, ApiError> {
        let doc: DisplaysDoc = decode(&self.get_bytes("/api/codebot/displays").await?)?;
        if doc.displays.iter().any(|d| d.id.is_empty() || d.name.is_empty()) {
            return Err(ApiError::Decode("empty display id or name".into()));
        }
        Ok(doc.displays)
    }

    async fn pending_pairings(&self) -> Result<Vec<Pairing>, ApiError> {
        let doc: PairingsDoc = decode(&self.get_bytes("/api/pin").await?)?;
        if doc.pairings.iter().any(|p| !(p.id.len() == 32 && p.id.bytes().all(|b| b.is_ascii_hexdigit()))) {
            return Err(ApiError::Decode("bad pairing id".into()));
        }
        Ok(doc.pairings)
    }

    /// `#waitForPairingRequestEffect`: the one pending request named `pairing_name` from this machine, polled for 10 s.
    pub async fn wait_for_pairing_request(&self, pairing_name: &str) -> Result<String, ApiError> {
        let deadline = tokio::time::Instant::now() + PAIRING_WAIT;
        while tokio::time::Instant::now() < deadline {
            let pending = self.pending_pairings().await?;
            let mut matches = pending.into_iter().filter(|p| p.name == pairing_name && ["127.0.0.1", "::1", "::ffff:127.0.0.1"].contains(&p.address.as_str()));
            let first = matches.next();
            if matches.next().is_some() {
                return Err(ApiError::AmbiguousPairing);
            }
            if let Some(m) = first {
                return Ok(m.id);
            }
            tokio::time::sleep(PAIRING_POLL).await;
        }
        Err(ApiError::NoPairingRequest)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalDisplay {
    pub id: String,
    pub label: String,
    pub width: i64,
    pub height: i64,
    pub primary: bool,
    /// Screen origin of this display, when the app knows it (TS `getDisplayScreenOrigin`).
    #[serde(default)]
    pub origin: Option<(i64, i64)>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RemoteDisplay {
    pub id: String,
    pub label: String,
    pub width: i64,
    pub height: i64,
    pub primary: bool,
}

/// Match Sunshine displays to the app's display metadata: by id, then by screen origin, then by position. If nothing
/// matched, return the local list.
pub fn merge_displays(native: &[NativeDisplay], local: &[LocalDisplay]) -> Vec<RemoteDisplay> {
    let to_remote = |l: &LocalDisplay, id: &str| RemoteDisplay { id: id.to_string(), label: l.label.clone(), width: l.width, height: l.height, primary: l.primary };
    let merged: Vec<RemoteDisplay> = native
        .iter()
        .enumerate()
        .filter_map(|(index, d)| {
            let meta = local
                .iter()
                .find(|c| c.id == d.id)
                .or_else(|| local.iter().find(|c| c.origin.is_some_and(|(x, y)| Some(x) == d.x && Some(y) == d.y)))
                .or_else(|| local.get(index))?;
            Some(to_remote(meta, &d.id))
        })
        .collect();
    if merged.is_empty() { local.iter().map(|l| to_remote(l, &l.id)).collect() } else { merged }
}

// ---- readiness ----

/// `waitForHttpsEffect` attempt: any HTTPS answer from Sunshine with the pinned certificate counts as up.
pub async fn sunshine_https_up(port: u32, cert_path: &Path) -> Result<(), HttpError> {
    let der = http::load_pinned(cert_path).await?;
    let req = Request { method: "GET".into(), path: "/".into(), pinned_der: Some(der), timeout: Some(ATTEMPT_TIMEOUT), ..Default::default() };
    http::request(port, req).await.map(|_| ())
}

/// `waitForHttpEffect` attempt: Moonlight Web answers `/api/authenticate` with a success status.
pub async fn moonlight_http_up(port: u32, header: &str) -> bool {
    let req = Request {
        method: "GET".into(),
        path: "/api/authenticate".into(),
        headers: vec![(header.to_string(), sunshine::moonlight_slot_user(1))],
        timeout: Some(ATTEMPT_TIMEOUT),
        ..Default::default()
    };
    http::request(port, req).await.is_ok_and(|r| (200..300).contains(&r.status))
}

/// Real readiness for the launcher: Sunshine over pinned HTTPS.
pub fn sunshine_ready(state_dir: PathBuf) -> ReadyFn {
    std::sync::Arc::new(move |port| {
        let cert = state_dir.join("sunshine-cert.pem");
        Box::pin(async move { sunshine_https_up(port, &cert).await.is_ok() })
    })
}

/// Real readiness for Moonlight Web over HTTP.
pub fn moonlight_ready(header: String) -> ReadyFn {
    std::sync::Arc::new(move |port| {
        let header = header.clone();
        Box::pin(async move { moonlight_http_up(port, &header).await })
    })
}

// ---- Moonlight Web ----

#[derive(Debug, Clone)]
pub struct MoonlightApi {
    pub port: u32,
    pub header: String,
}

pub struct Bootstrapped {
    pub host_id: i64,
    pub host_ids: Vec<i64>,
    pub desktop_app_id: i64,
}

impl MoonlightApi {
    async fn open(&self, method: &str, path: &str, body: Option<String>, user: &str) -> Result<http::Response, ApiError> {
        let headers = vec![(self.header.clone(), user.to_string()), ("Content-Type".to_string(), "application/json".to_string())];
        Ok(http::request(self.port, Request { method: method.into(), path: path.into(), headers, body: body.map(String::into_bytes), ..Default::default() }).await?)
    }

    async fn first_line(response: &mut http::Response) -> Result<Vec<u8>, ApiError> {
        let mut buf: Vec<u8> = vec![];
        while let Some(chunk) = response.next_chunk().await? {
            buf.extend_from_slice(&chunk);
            if let Some(i) = buf.iter().position(|b| *b == b'\n') {
                buf.truncate(i);
                break;
            }
            if buf.len() > http::MAX_BODY {
                return Err(ApiError::Decode("response too large".into()));
            }
        }
        if String::from_utf8_lossy(&buf).trim().is_empty() {
            return Err(ApiError::EmptyResponse);
        }
        Ok(buf)
    }

    /// `moonlightJsonEffect`: status >= 300 is an error; only the first line of the body is read.
    async fn json<T: serde::de::DeserializeOwned>(&self, method: &str, path: &str, body: Option<String>, user: &str) -> Result<T, ApiError> {
        let mut r = self.open(method, path, body, user).await?;
        if r.status >= 300 {
            return Err(ApiError::Moonlight(r.status));
        }
        decode(&Self::first_line(&mut r).await?)
    }

    pub async fn assert_embedded(&self, user: &str) -> Result<(), ApiError> {
        let doc: RoleDoc = self.json("GET", "/api/role", None, user).await?;
        if !doc.role.permissions.allow_transport_webrtc || doc.role.permissions.allow_transport_websockets {
            return Err(ApiError::NotEmbedded);
        }
        Ok(())
    }

    /// `#pairMoonlightEffect`: POST /api/pair streams JSON lines. A `Pin` line makes us find Sunshine's pending request
    /// and submit the PIN; `Paired` ends it; anything else fails.
    pub async fn pair(&self, sunshine: &SunshineApi, pairing_name: &str, host_id: i64, user: &str, diag: &Diag) -> Result<(), ApiError> {
        let mut r = self.open("POST", "/api/pair", Some(json!({ "host_id": host_id }).to_string()), user).await?;
        if r.status != 200 {
            return Err(ApiError::PairingHttp(r.status));
        }
        let mut buffer: Vec<u8> = vec![];
        let mut pin_submitted = false;
        while let Some(chunk) = r.next_chunk().await? {
            buffer.extend_from_slice(&chunk);
            while let Some(i) = buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buffer.drain(..=i).collect();
                let text = String::from_utf8_lossy(&line).trim().to_string();
                if text.is_empty() {
                    continue;
                }
                let value: Value = serde_json::from_str(&text).map_err(|e| ApiError::Decode(e.to_string()))?;
                match &value {
                    Value::Object(o) if o.contains_key("Pin") => {
                        let pin = o["Pin"].as_str().filter(|p| !p.is_empty()).ok_or_else(|| ApiError::Decode("bad Pin".into()))?;
                        diag.say("CodeBot: received local pairing PIN.\n").await;
                        let id = sunshine.wait_for_pairing_request(pairing_name).await?;
                        sunshine.post("/api/pin", &json!({ "pairing_id": id, "pin": pin, "name": "CodeBot Remote Desktop" })).await?;
                        diag.say("CodeBot: submitted local pairing PIN.\n").await;
                        pin_submitted = true;
                    }
                    Value::Object(o) if o.get("Paired").and_then(|p| p.get("host_id")).is_some_and(Value::is_i64) => return Ok(()),
                    Value::String(s) if s == "PairError" || s == "InternalServerError" => return Err(ApiError::RejectedPairing),
                    other => return Err(ApiError::Decode(format!("unexpected pairing message {other}"))),
                }
            }
        }
        Err(if pin_submitted { ApiError::PairingIncomplete } else { ApiError::NoPin })
    }

    /// `#bootstrapMoonlightEffect`: for each streamer slot make sure one paired local host exists (drop old hosts when
    /// the Sunshine HTTP port changed), check the embedded role, then pick the Desktop app.
    pub async fn bootstrap(&self, sunshine: &SunshineApi, pairing_name: &str, state_dir: &Path, sunshine_http_port: u32, diag: &Diag) -> Result<Bootstrapped, ApiError> {
        let endpoint_path = state_dir.join("moonlight-endpoint.json");
        let previous: Option<u32> = tokio::fs::read_to_string(&endpoint_path)
            .await
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.get("port").and_then(Value::as_u64))
            .and_then(|p| u32::try_from(p).ok());
        let changed = previous != Some(sunshine_http_port);
        let mut host_ids = vec![];
        for slot in 1..=MOONLIGHT_STREAMER_SLOTS {
            let user = sunshine::moonlight_slot_user(slot);
            let doc: HostsDoc = self.json("GET", "/api/hosts", None, &user).await?;
            diag.say(&format!("CodeBot: found {} local Moonlight hosts for streamer slot {slot}.\n", doc.hosts.len())).await;
            if changed {
                for old in &doc.hosts {
                    let mut r = self.open("DELETE", &format!("/api/host?host_id={}", old.host_id), None, &user).await?;
                    if r.status >= 300 {
                        return Err(ApiError::Moonlight(r.status));
                    }
                    let _ = r.drain().await;
                }
            }
            let mut hosts = doc.hosts.into_iter();
            let host = if changed { None } else { hosts.next() };
            let host = match host {
                Some(h) => h,
                None => {
                    let body = json!({ "address": "127.0.0.1", "http_port": sunshine_http_port }).to_string();
                    let created: CreatedHostDoc = self.json("POST", "/api/host", Some(body), &user).await?;
                    created.host
                }
            };
            if host.paired != Paired::Paired {
                diag.say(&format!("CodeBot: pairing local host {} for streamer slot {slot}.\n", host.host_id)).await;
                self.pair(sunshine, pairing_name, host.host_id, &user, diag).await?;
            }
            self.assert_embedded(&user).await?;
            host_ids.push(host.host_id);
        }
        let host_id = *host_ids.first().ok_or(ApiError::NoHost)?;
        let apps: AppsDoc = self.json("GET", &format!("/api/apps?host_id={host_id}"), None, &sunshine::moonlight_slot_user(1)).await?;
        let desktop = apps.apps.iter().find(|a| a.title.to_lowercase() == "desktop").or_else(|| apps.apps.first()).ok_or(ApiError::NoDesktop)?;
        let desktop_app_id = desktop.app_id;
        write_private(&endpoint_path, &json!({ "port": sunshine_http_port }).to_string()).await.map_err(|e| ApiError::Io(e.to_string()))?;
        Ok(Bootstrapped { host_id, host_ids, desktop_app_id })
    }
}

async fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    tokio::fs::write(path, text).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).await?;
    }
    Ok(())
}

/// Diagnostic lines go out as `moonlight` output events (same channel as process output).
#[derive(Clone)]
pub struct Diag(pub Option<mpsc::Sender<ProcEvent>>);

impl Diag {
    pub async fn say(&self, text: &str) {
        if let Some(tx) = &self.0 {
            let _ = tx.send(ProcEvent::Output { name: "moonlight".into(), line: text.trim_end().to_string() }).await;
        }
    }
}
