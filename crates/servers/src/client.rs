//! `remote-server-client.ts`: the HTTP calls of the manager to a host. The compatibility of a host is negotiated once
//! per connection (concurrent calls share the negotiation), the identity of a host is proven by its key, and every
//! failure of a call is reported to the connection state.
//!
//! A `webrtc-v2` server is asked through the WebRTC transport ([`crate::webrtc`]); without the hidden page it fails
//! with `error.remote.webRtcUnavailable` (Electron's `#requireTransport` without a transport).
use crate::decode;
use crate::error::{Failure, HostSupport, Outcome, ProtocolCode};
use crate::http::{self, Decoder, JsonRequest};
use crate::manager::{Inner, RequestInit, SharedCompatibility, lock};
use crate::status::{self, Compatibility, LOCAL_PROTOCOL};
use crate::store::StoredServer;
use crate::texts::{format_text, text};
use crate::urls;
use base64::Engine;
use codebot_team::support::{ProtocolRange, UpdateDirection};
use futures_util::FutureExt;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// `SERVER_SAFE_MODE_CAPABILITY`.
pub const SERVER_SAFE_MODE_CAPABILITY: &str = "server-safe-mode-v1";
/// `TEAM_SEMANTIC_TAGS_CAPABILITY`.
pub const SEMANTIC_TAGS_CAPABILITY: &str = "installed-skills";
/// `TEAM_AGENT_CREATE_MODEL_CAPABILITY`.
pub const AGENT_CREATE_MODEL_CAPABILITY: &str = "agent-create-model";
/// The capability of `probeRemoteDesktop`.
pub const REMOTE_DESKTOP_CAPABILITY: &str = "remote-desktop";
/// The SPKI prefix of an Ed25519 public key (RFC 8410).
pub(crate) const ED25519_SPKI_PREFIX: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];

/// The issues that block every call until the connection is checked again.
const BLOCKING_ISSUES: [&str; 4] = ["client_update_required", "host_update_required", "protocol_error", "server_safe_mode"];

fn is_unusable_answer(failure: &Failure) -> bool {
    match failure {
        Failure::Protocol { code, .. } => *code == ProtocolCode::ProtocolError,
        Failure::Request { code, .. } => code.as_deref() == Some("protocol_error"),
        Failure::Syntax(_) => true,
        _ => false,
    }
}

fn is_failed_answer(failure: &Failure) -> bool {
    matches!(failure, Failure::Timeout)
        || matches!(failure, Failure::Request { status, code, .. } if *status >= 500 && code.as_deref() != Some("remote_disconnected"))
}

fn route_for_log(path: &str) -> String {
    let path = path.split(['?', '#']).next().unwrap_or_default();
    path.split('/')
        .map(|part| {
            let named = part.len() <= 32 && !part.chars().any(|letter| letter.is_ascii_digit() || !letter.is_ascii());
            if named || part == "v1" || part == "v2" { part } else { ":id" }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// What `verifyIdentity` gives.
#[derive(Debug, Clone)]
pub struct VerifiedIdentity {
    pub public_key: String,
    pub server_name: String,
    pub logo_version: Option<String>,
    pub compatibility: Compatibility,
}

/// `supportsTeamSemanticTags(capabilities)`.
pub fn supports_semantic_tags(capabilities: &[String]) -> bool {
    capabilities.iter().any(|capability| capability == SEMANTIC_TAGS_CAPABILITY)
}

fn decode_support(value: Value) -> Result<Value, String> {
    codebot_team::support::decode_support_expanded(&value).map(|support| support.to_value()).map_err(|error| error.0)
}

fn read_support(value: &Value) -> Option<HostSupport> {
    let protocol = value.get("protocol")?;
    Some(HostSupport {
        app_version: value.get("appVersion")?.as_str()?.to_string(),
        minimum: protocol.get("minimum")?.as_i64()?,
        maximum: protocol.get("maximum")?.as_i64()?,
        capabilities: value
            .get("capabilities")?
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
    })
}

/// `fingerprint(publicKey)` (`@codebot/team-client`): the SHA-256 of the PEM text, base64url.
pub fn fingerprint(public_key: &str) -> String {
    codebot_team::store::fingerprint(public_key)
}

/// `Buffer.from(text, "base64url")`: Node reads both alphabets, ignores padding, and stops at the first other byte.
fn node_base64url(text: &str) -> Vec<u8> {
    let cleaned: String = text
        .chars()
        .filter(|character| !character.is_whitespace() && *character != '=')
        .map(|character| match character {
            '+' => '-',
            '/' => '_',
            other => other,
        })
        .take_while(|character| character.is_ascii_alphanumeric() || *character == '-' || *character == '_')
        .collect();
    let usable = if cleaned.len() % 4 == 1 { &cleaned[..cleaned.len() - 1] } else { &cleaned[..] };
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(usable).unwrap_or_default()
}

/// `verify(null, message, publicKeyPem, signature)` for an Ed25519 key in PEM (SPKI). Any other key does not verify.
pub fn verify_ed25519(message: &[u8], public_key_pem: &str, signature: &[u8]) -> bool {
    let body: String = public_key_pem
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("-----"))
        .collect();
    let Ok(der) = base64::engine::general_purpose::STANDARD.decode(body) else { return false };
    if der.len() != ED25519_SPKI_PREFIX.len() + 32 || !der.starts_with(&ED25519_SPKI_PREFIX) {
        return false;
    }
    let key = &der[ED25519_SPKI_PREFIX.len()..];
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key).verify(message, signature).is_ok()
}

fn random_challenge() -> Outcome<String> {
    let mut bytes = [0_u8; 24];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
        .map_err(|_| Failure::plain("The system random source failed."))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

impl Inner {
    fn app_version(&self) -> Option<&str> {
        self.config.app_version.as_deref().filter(|version| !version.is_empty())
    }

    /// `token(server)`: the session token of the server, opened with the app's cipher.
    pub(crate) fn token(&self, server: &StoredServer) -> Outcome<String> {
        let sealed = base64::engine::general_purpose::STANDARD.decode(server.encrypted_token()).unwrap_or_default();
        self.config.cipher.decrypt(&sealed)
    }

    /// `sealToken(sessionToken)`.
    pub(crate) fn seal_token(&self, session_token: &str) -> Outcome<String> {
        Ok(base64::engine::general_purpose::STANDARD.encode(self.config.cipher.encrypt(session_token)?))
    }

    /// `requestProtocol(compatibility)` spread over the request options.
    pub(crate) fn request_protocol(&self, compatibility: &Compatibility, mut options: JsonRequest) -> JsonRequest {
        let protocol = compatibility.negotiated_protocol;
        options.protocol = protocol;
        options.app_version = self.config.app_version.clone();
        options.capabilities =
            self.app_version().map(|_| codebot_team::capabilities::registry().for_protocol(protocol));
        options.preserve_semantic_tags = Some(supports_semantic_tags(&compatibility.capabilities));
        options
    }

    /// `reportError(serverId, error, fallbackState)` of the connections, with its suspend and change callbacks.
    pub(crate) fn report_error(self: &Arc<Self>, server_id: &str, failure: &Failure, fallback: Option<status::State>) {
        let applied = lock(&self.connections).report_error(server_id, failure, fallback);
        if applied.suspended {
            self.suspend_server(server_id);
        }
        if applied.changed {
            self.emit_changed();
        }
    }

    pub(crate) fn report_request_error(self: &Arc<Self>, server: &StoredServer, path: &str, failure: &Failure) {
        let working = server.is_webrtc()
            && lock(&self.connections)
                .compatibility_for(server.id())
                .is_some_and(|compatibility| compatibility.negotiated_protocol.is_some_and(|protocol| protocol != 0));
        let only_this_answer = working && is_unusable_answer(failure);
        if only_this_answer || is_failed_answer(failure) {
            tracing::warn!(
                server_id = server.id(),
                route = route_for_log(path),
                reference = failure.reference().unwrap_or_default(),
                "Another computer did not give a usable answer."
            );
        }
        if !only_this_answer {
            self.report_error(server.id(), failure, None);
        }
    }

    /// `#suspendServer(serverId)` (the connections' `onReconnectSuspended`).
    pub(crate) fn suspend_server(self: &Arc<Self>, server_id: &str) {
        self.suspend_reconnect(server_id);
        if lock(&self.store).find(server_id).is_some_and(StoredServer::is_webrtc) {
            let transport = self.webrtc.clone();
            let id = server_id.to_string();
            self.background(async move {
                let _ = transport.disconnect(&id).await;
            });
        }
        let authentication = lock(&self.connections)
            .issue_for(server_id)
            .is_some_and(|issue| issue.code == "authentication_required");
        if !authentication {
            self.retry_suspended_later(server_id);
        } else {
            self.forget_pictures(server_id);
        }
    }

    /// `RemoteServerClient.request(serverId, path, decoder, init)`.
    pub(crate) async fn client_request(
        self: &Arc<Self>,
        server_id: &str,
        path: &str,
        decoder: &Decoder,
        init: RequestInit,
    ) -> Outcome<Value> {
        let server = lock(&self.store).require(server_id)?;
        let result = self.request_server(&server, path, decoder, init).await;
        if let Err(failure) = &result {
            self.report_request_error(&server, path, failure);
        }
        result
    }

    pub(crate) async fn request_server(
        self: &Arc<Self>,
        server: &StoredServer,
        path: &str,
        decoder: &Decoder,
        init: RequestInit,
    ) -> Outcome<Value> {
        let compatibility = self.ensure_compatibility(server, false).await?;
        let method = init.method.clone().unwrap_or_else(|| if init.body.is_none() { "GET" } else { "POST" }.into());
        let agent_create_model = codebot_team::routes::is_agent_create_route(&method, path)
            && compatibility.capabilities.iter().any(|capability| capability == AGENT_CREATE_MODEL_CAPABILITY);
        if server.is_webrtc() {
            let value = self
                .host_request(server.id(), path, crate::webrtc::RequestOptions {
                    method: Some(method),
                    body: init.body,
                    preserve_semantic_tags: Some(supports_semantic_tags(&compatibility.capabilities)),
                    agent_create_model: Some(agent_create_model),
                    timeout_ms: init.timeout_ms,
                    ..Default::default()
                })
                .await?;
            let mut value = decoder(value)
                .map_err(|_| Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.unsafeData")))?;
            urls::add_remote_preview_urls(&mut value, server.id());
            return Ok(value);
        }
        let options = self.request_protocol(&compatibility, JsonRequest {
            method: init.method,
            body: init.body,
            timeout_ms: init.timeout_ms,
            token: Some(self.token(server)?),
            agent_create_model: Some(agent_create_model),
            ..Default::default()
        });
        let mut value = http::request_json(server.api_url(), path, decoder, &options).await?;
        urls::add_remote_preview_urls(&mut value, server.id());
        Ok(value)
    }

    /// `ensureCompatibility(server, refresh)`.
    pub(crate) async fn ensure_compatibility(self: &Arc<Self>, server: &StoredServer, refresh: bool) -> Outcome<Compatibility> {
        let server_id = server.id().to_string();
        let (current, issue) = {
            let connections = lock(&self.connections);
            (connections.compatibility_for(&server_id).cloned(), connections.issue_for(&server_id))
        };
        if !refresh
            && let Some(issue) = &issue
            && let Some(code) = BLOCKING_ISSUES.contains(&issue.code.as_str()).then(|| ProtocolCode::parse(&issue.code)).flatten()
        {
            return Err(Failure::Protocol {
                code,
                message: issue.message.clone(),
                support: current.as_ref().and_then(Compatibility::host_support),
            });
        }
        if self.app_version().is_none() {
            let compatibility = status::assumed(self.config.app_version.as_deref());
            lock(&self.connections).set_compatibility(&server_id, compatibility.clone());
            return Ok(compatibility);
        }
        if !refresh
            && let Some(current) = current.filter(|current| current.negotiated_protocol.is_some_and(|protocol| protocol != 0))
        {
            return Ok(current);
        }
        let pending = lock(&self.compatibility_requests).get(&server_id).map(|(_, request)| request.clone());
        if let Some(pending) = pending {
            return pending.await;
        }
        let issue_at_start = issue;
        let id = self.next_request.fetch_add(1, Ordering::SeqCst);
        let this = Arc::clone(self);
        let target = server.clone();
        let request: SharedCompatibility = async move {
            let compatibility = if target.is_webrtc() {
                this.negotiate_webrtc_compatibility(target.id()).await?
            } else {
                this.negotiate_compatibility(target.api_url()).await?
            };
            if compatibility.capabilities.iter().any(|capability| capability == SERVER_SAFE_MODE_CAPABILITY) {
                return Err(this.server_safe_mode_error(&target, &compatibility).await);
            }
            let mut connections = lock(&this.connections);
            connections.set_compatibility(target.id(), compatibility.clone());
            connections.clear_stale_issue(target.id(), issue_at_start.as_ref());
            Ok(compatibility)
        }
        .boxed()
        .shared();
        lock(&self.compatibility_requests).insert(server_id.clone(), (id, request.clone()));
        let result = request.await;
        let mut requests = lock(&self.compatibility_requests);
        if requests.get(&server_id).is_some_and(|(current, _)| *current == id) {
            requests.remove(&server_id);
        }
        result
    }

    /// `#serverSafeModeError(server, compatibility)`.
    async fn server_safe_mode_error(&self, server: &StoredServer, compatibility: &Compatibility) -> Failure {
        let reason = if server.is_webrtc() {
            self.host_request(server.id(), "/v1/server/safe-mode", crate::webrtc::RequestOptions::default())
                .await
                .ok()
                .and_then(|value| decode::server_safe_mode_reason(&value).ok())
        } else {
            match self.token(server) {
            Ok(token) => http::request_json(
                server.api_url(),
                "/v1/server/safe-mode",
                &decode::decoder(decode::server_safe_mode_reason),
                &self.request_protocol(compatibility, JsonRequest { token: Some(token), ..Default::default() }),
            )
            .await
            .ok(),
            Err(_) => None,
            }
        };
        let message = match reason {
            None => text("error.team.serverSafeMode"),
            Some(reason) => {
                let version = reason.get("appVersion").and_then(Value::as_str).unwrap_or_default().to_string();
                let key = if reason.get("reason").and_then(Value::as_str) == Some("newer_database") {
                    "error.team.serverSafeModeNewerDatabase"
                } else {
                    "error.team.serverSafeModeStartFailed"
                };
                format_text(key, &[("version", &version)])
            }
        };
        Failure::Protocol { code: ProtocolCode::ServerSafeMode, message, support: compatibility.host_support() }
    }

    /// `#hostRequestEffect(serverId, path, init)`: a Team API request over the WebRTC transport.
    pub(crate) async fn host_request(&self, server_id: &str, path: &str, options: crate::webrtc::RequestOptions) -> Outcome<Value> {
        if !self.webrtc.available() {
            return Err(Failure::text("error.remote.webRtcUnavailable"));
        }
        self.webrtc.request(server_id, path, options).await
    }

    /// `#negotiateWebRtcCompatibilityEffect(serverId)`: the host's support, read a second time when a v10 host did
    /// not send its lists.
    async fn negotiate_webrtc_compatibility(&self, server_id: &str) -> Outcome<Compatibility> {
        let (first, lists) = self.read_webrtc_compatibility(server_id).await?;
        let host = if !lists && first.maximum.min(LOCAL_PROTOCOL.1) >= 10 {
            self.read_webrtc_compatibility(server_id).await?.0
        } else {
            first
        };
        Ok(status::webrtc(self.config.app_version.as_deref(), &host))
    }

    /// `#readWebRtcCompatibilityEffect(serverId)`.
    async fn read_webrtc_compatibility(&self, server_id: &str) -> Outcome<(HostSupport, bool)> {
        let value = self.host_request(server_id, "/v1/compatibility", crate::webrtc::RequestOptions::default()).await?;
        let invalid = || Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.invalidCompatibility"));
        let support = decode_support(value.clone()).map_err(|_| invalid())?;
        let support = read_support(&support).ok_or_else(invalid)?;
        Ok((support, codebot_team::support::has_v10_lists(&value)))
    }

    /// `negotiateCompatibility(apiUrl)`.
    pub(crate) async fn negotiate_compatibility(&self, api_url: &str) -> Outcome<Compatibility> {
        let Some(app_version) = self.app_version() else { return Ok(status::assumed(self.config.app_version.as_deref())) };
        let registry = codebot_team::capabilities::registry();
        let host = self.read_compatibility(api_url, 7, registry.bootstrap()).await?;
        let local = ProtocolRange { minimum: LOCAL_PROTOCOL.0 as u32, maximum: LOCAL_PROTOCOL.1 as u32 };
        let remote = ProtocolRange { minimum: host.minimum.max(0) as u32, maximum: host.maximum.max(0) as u32 };
        let Some(negotiated) = codebot_team::support::highest_common_protocol(local, remote) else {
            let direction = codebot_team::support::protocol_update_direction(local, remote);
            let (code, message) = if direction == Some(UpdateDirection::ClientUpdateRequired) {
                (ProtocolCode::ClientUpdateRequired, text("error.remote.appUpdateRequired"))
            } else {
                (ProtocolCode::HostUpdateRequired, text("error.team.hostUpdateRequired"))
            };
            return Err(Failure::Protocol { code, message, support: Some(host) });
        };
        let negotiated = i64::from(negotiated);
        if negotiated <= 7 {
            return Ok(status::negotiated(Some(app_version), &host, Some(negotiated)));
        }
        let current = self.read_compatibility(api_url, negotiated, registry.for_protocol(Some(negotiated))).await?;
        let merged = HostSupport { capabilities: current.capabilities, ..host };
        Ok(status::negotiated(Some(app_version), &merged, Some(negotiated)))
    }

    /// `#readCompatibilityEffect(apiUrl, protocol, capabilities)`.
    async fn read_compatibility(&self, api_url: &str, protocol: i64, capabilities: Vec<String>) -> Outcome<HostSupport> {
        let options = JsonRequest { protocol: Some(protocol), capabilities: Some(capabilities), ..Default::default() };
        let decoder: Decoder = Arc::new(decode_support);
        match http::request_json(api_url, "/v1/compatibility", &decoder, &options).await {
            Ok(value) => read_support(&value).ok_or_else(|| {
                Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.invalidCompatibility"))
            }),
            Err(Failure::Request { status: 404, .. }) => {
                Err(Failure::protocol(ProtocolCode::HostUpdateRequired, text("error.team.hostUpdateRequired")))
            }
            Err(Failure::Syntax(_) | Failure::Protocol { code: ProtocolCode::ProtocolError, .. }) => {
                Err(Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.invalidCompatibility")))
            }
            Err(other) => Err(other),
        }
    }

    /// `verifyIdentity(apiUrl, serverId, expectedFingerprint)`.
    pub(crate) async fn verify_identity(
        &self,
        api_url: &str,
        server_id: &str,
        expected_fingerprint: &str,
    ) -> Outcome<VerifiedIdentity> {
        let compatibility = self.negotiate_compatibility(api_url).await?;
        let challenge = random_challenge()?;
        let path = format!("/v1/identity?challenge={}", urls::encode_uri_component(&challenge));
        let decoder = decode::decoder(|value| decode::identity_proof(value).map(|_| value.clone()));
        let value =
            http::request_json(api_url, &path, &decoder, &self.request_protocol(&compatibility, JsonRequest::default()))
                .await?;
        let proof = decode::identity_proof(&value).map_err(|_| Failure::text("error.remote.identityNotVerified"))?;
        let valid = proof.server_id == server_id
            && proof.challenge == challenge
            && proof.fingerprint == expected_fingerprint
            && fingerprint(&proof.public_key) == expected_fingerprint
            && verify_ed25519(challenge.as_bytes(), &proof.public_key, &node_base64url(&proof.signature));
        if !valid {
            return Err(Failure::text("error.remote.identityNotVerified"));
        }
        Ok(VerifiedIdentity {
            public_key: proof.public_key,
            server_name: proof.server_name,
            logo_version: proof.logo_version,
            compatibility,
        })
    }

    /// `probeRemoteDesktop(server)`: `{ remoteDesktopAvailable, hostPlatform? }` as a patch of the stored server.
    pub(crate) async fn probe_remote_desktop(self: &Arc<Self>, server: &StoredServer) -> Outcome<Map<String, Value>> {
        let attempt: Outcome<Option<Value>> = async {
            let compatibility = self.ensure_compatibility(server, false).await?;
            if !compatibility.capabilities.iter().any(|capability| capability == REMOTE_DESKTOP_CAPABILITY) {
                return Ok(None);
            }
            let decoder = decode::decoder(decode::remote_desktop_capabilities);
            if server.is_webrtc() {
                let value = self
                    .host_request(server.id(), "/v1/remote-screen/capabilities", crate::webrtc::RequestOptions {
                        preserve_semantic_tags: Some(supports_semantic_tags(&compatibility.capabilities)),
                        ..Default::default()
                    })
                    .await?;
                return decoder(value)
                    .map(Some)
                    .map_err(|_| Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.unsafeData")));
            }
            let options = self.request_protocol(&compatibility, JsonRequest {
                token: Some(self.token(server)?),
                ..Default::default()
            });
            http::request_json(server.api_url(), "/v1/remote-screen/capabilities", &decoder, &options).await.map(Some)
        }
        .await;
        let mut patch = Map::new();
        match attempt {
            Ok(None) => {
                patch.insert("remoteDesktopAvailable".into(), json!(false));
                Ok(patch)
            }
            Ok(Some(capabilities)) => {
                patch.insert("remoteDesktopAvailable".into(), capabilities.get("ready").cloned().unwrap_or(json!(false)));
                if let Some(platform) = capabilities.get("platform") {
                    patch.insert("hostPlatform".into(), platform.clone());
                }
                Ok(patch)
            }
            Err(Failure::Request { status: 404 | 426 | 503, .. }) => {
                patch.insert("remoteDesktopAvailable".into(), json!(false));
                Ok(patch)
            }
            Err(failure) => {
                let protocol = matches!(failure, Failure::Protocol { .. })
                    || matches!(&failure, Failure::Request { code: Some(code), .. } if code == "protocol_error");
                if protocol {
                    self.report_request_error(server, "/v1/remote-screen/capabilities", &failure);
                }
                Err(failure)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_reads_base64url_leniently() {
        assert_eq!(node_base64url("AQID"), vec![1, 2, 3]);
        assert_eq!(node_base64url("AQID=="), vec![1, 2, 3]);
        assert_eq!(node_base64url("-_8"), vec![0xfb, 0xff]);
        assert_eq!(node_base64url("+/8"), vec![0xfb, 0xff]);
    }

    #[test]
    fn an_ed25519_signature_is_checked_against_the_pem_key() {
        use ring::signature::KeyPair;
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let mut der = ED25519_SPKI_PREFIX.to_vec();
        der.extend_from_slice(pair.public_key().as_ref());
        let pem = format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
            base64::engine::general_purpose::STANDARD.encode(&der)
        );
        let signature = pair.sign(b"challenge");
        assert!(verify_ed25519(b"challenge", &pem, signature.as_ref()));
        assert!(!verify_ed25519(b"other", &pem, signature.as_ref()));
        assert!(!verify_ed25519(b"challenge", "not a key", signature.as_ref()));
    }

    struct Cipher;
    impl crate::store::TokenCipher for Cipher {
        fn encrypt(&self, value: &str) -> Outcome<Vec<u8>> {
            Ok(value.as_bytes().to_vec())
        }
        fn decrypt(&self, value: &[u8]) -> Outcome<String> {
            Ok(String::from_utf8_lossy(value).into_owned())
        }
    }

    fn connected_manager(folder: &std::path::Path) -> (crate::manager::RemoteServerManager, StoredServer) {
        let path = folder.join("servers.json");
        let config = crate::manager::ManagerConfig::new(path, Arc::new(Cipher), codebot_app_services::AppServices::default());
        let manager = crate::manager::RemoteServerManager::new(config);
        let server = StoredServer(json!({ "id": "host-1", "name": "Mac Mini", "transport": "webrtc-v2" }).as_object().unwrap().clone());
        lock(&manager.0.store).servers.push(server.clone());
        let host = HostSupport { app_version: "0.80.353".into(), minimum: 1, maximum: LOCAL_PROTOCOL.1, capabilities: vec![] };
        let mut connections = lock(&manager.0.connections);
        connections.mark_connected("host-1");
        connections.set_compatibility("host-1", status::webrtc(Some("0.80.353"), &host));
        drop(connections);
        (manager, server)
    }

    #[tokio::test]
    async fn one_unusable_answer_does_not_end_the_connection_to_a_computer() {
        let folder = tempfile::tempdir().unwrap();
        let (manager, server) = connected_manager(folder.path());
        let inner = &manager.0;
        for failure in [
            Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.unsafeData")),
            Failure::request(502, "The host returned an invalid response body.", Some("protocol_error".into())),
            Failure::Syntax("Unexpected token".into()),
        ] {
            inner.report_request_error(&server, "/v1/usage", &failure);
            let status = lock(&inner.connections).status_for("host-1");
            assert_eq!(status.state, "online", "{failure:?}");
            assert!(status.issue.is_none());
            assert!(!inner.is_reconnect_suspended("host-1"));
        }
    }

    #[tokio::test]
    async fn an_old_version_or_an_ended_sign_in_still_stops_the_computer() {
        for failure in [
            Failure::protocol(ProtocolCode::HostUpdateRequired, text("error.team.hostUpdateRequired")),
            Failure::request(401, "Unauthorized.", Some("unauthorized".into())),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let (manager, server) = connected_manager(folder.path());
            manager.0.report_request_error(&server, "/v1/agents", &failure);
            assert!(manager.0.is_reconnect_suspended("host-1"), "{failure:?}");
        }
    }

    #[tokio::test]
    async fn opening_a_computer_that_stopped_for_bad_data_tries_again() {
        let folder = tempfile::tempdir().unwrap();
        let (manager, _) = connected_manager(folder.path());
        let inner = &manager.0;
        inner.report_error("host-1", &Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.unsafeData")), None);
        assert!(inner.is_reconnect_suspended("host-1"));
        inner.resume_after_bad_data("host-1");
        assert!(!inner.is_reconnect_suspended("host-1"));
        assert_eq!(lock(&inner.connections).status_for("host-1").state, "connecting");
    }

    #[test]
    fn the_log_names_a_route_without_its_ids() {
        assert_eq!(route_for_log("/v1/agents/agent-b5c17191-b423-473c/usage?x=secret"), "/v1/agents/:id/usage");
        assert_eq!(route_for_log("/v1/admin/providers/accounts/list"), "/v1/admin/providers/accounts/list");
    }
}
