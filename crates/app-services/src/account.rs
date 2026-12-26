//! The account (`CentralAuthManager` of `src/main/central-auth-manager.ts`) as the other channel groups use it.
//!
//! Owner: AUTH (`auth`, `cloudSync`, `livePages`, `livePageShares`, `instanceTransfer`; `crates/account`). The
//! `auth:*` channels are the owner's own. The methods here are those that other groups call: the marketplaces of
//! CATALOG (`skill-marketplace-service.ts`, `agent-marketplace-service.ts`, `agent-template-service.ts`), the host
//! (SRV2), the remote servers (SRV1) and the connectors (CONN). The host and team calls of `application-services.ts`
//! (`issueRemoteHostTicket`, `createTeamAuthTicket`, `listRemoteHosts`, ...) are added by SRV1 and SRV2 when they port
//! them, with the signed-out default.
//!
//! Signed out (the defaults, [`SignedOutAccount`]): the state is `{ "status": "signed_out" }`, there is no session and
//! no host credential, and every call that needs the account fails with [`ServiceError::sign_in_first`] (the
//! `AuthApiError(401, "unauthorized")` of `getSignedInUser`, reference `http/401/unauthorized`).
use crate::ServiceError;
use async_trait::async_trait;
use serde_json::{Value, json};

/// The account service address when none is configured (`ACCOUNT_SERVICE_PLACEHOLDER_URL` of
/// `src/main/account-service-access.ts`); the owner's service uses the configured one.
pub const PLACEHOLDER_API_URL: &str = "http://account-service.invalid";

/// `new URL(path, base)`: an absolute `path` stays, a path is resolved on `base` (WHATWG rules, as in TS).
pub fn resolve_url(base: &str, path: &str) -> Result<String, ServiceError> {
    url::Url::parse(base)
        .and_then(|base| base.join(path))
        .map(String::from)
        .map_err(|_| ServiceError::new("Invalid URL"))
}

/// The machine credential of a host site (`hostSiteCredential(hostId): { hostId, machineToken } | null`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSiteCredential {
    pub host_id: String,
    pub machine_token: String,
}

/// The `init` of `requestAuthorized(path, init, decoder, timeoutMs?)`: the fetch request without the account's
/// `Authorization` header (the account adds it). `body` is the request text (`JSON.stringify(...)` in TS); `form` is a
/// `FormData` body (the marketplace and template uploads), sent as [`encode_form_data`] makes it, with its
/// `content-type`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AuthRequest {
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    pub form: Option<Vec<FormField>>,
}

impl AuthRequest {
    pub fn get() -> Self {
        Self { method: "GET".to_owned(), ..Self::default() }
    }

    /// A request with a JSON body (`content-type: application/json`).
    pub fn json(method: &str, body: &Value) -> Self {
        Self {
            method: method.to_owned(),
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: Some(body.to_string()),
            form: None,
        }
    }

    /// A request with a `FormData` body (`{ method, body: form }`).
    pub fn form(method: &str, fields: Vec<FormField>) -> Self {
        Self { method: method.to_owned(), form: Some(fields), ..Self::default() }
    }
}

/// One entry of a `FormData` (`form.set(name, value)` or `form.set(name, blob, fileName)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormField {
    pub name: String,
    pub value: FormValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormValue {
    Text(String),
    /// `new Blob([bytes], { type })` with a file name (`File`); an empty type is `application/octet-stream`.
    File { bytes: Vec<u8>, mime_type: String, file_name: String },
}

impl FormField {
    pub fn text(name: &str, value: impl Into<String>) -> Self {
        Self { name: name.to_owned(), value: FormValue::Text(value.into()) }
    }

    pub fn file(name: &str, bytes: Vec<u8>, mime_type: &str, file_name: &str) -> Self {
        Self {
            name: name.to_owned(),
            value: FormValue::File { bytes, mime_type: mime_type.to_owned(), file_name: file_name.to_owned() },
        }
    }
}

/// The `multipart/form-data` body of a `FormData` as Node's fetch (undici `extractBody`) sends it: the
/// `content-type` and the bytes. `boundary_digits` is the random part of the boundary (11 digits).
pub fn encode_form_data(fields: &[FormField], boundary_digits: u64) -> (String, Vec<u8>) {
    let boundary = format!("----formdata-undici-0{:011}", boundary_digits % 100_000_000_000);
    let escape = |text: &str| text.replace('\n', "%0A").replace('\r', "%0D").replace('"', "%22");
    let lines = |text: &str| text.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n");
    let mut body = Vec::new();
    for field in fields {
        let name = escape(&lines(&field.name));
        match &field.value {
            FormValue::Text(value) => {
                let part = format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{}\r\n",
                    lines(value)
                );
                body.extend_from_slice(part.as_bytes());
            }
            FormValue::File { bytes, mime_type, file_name } => {
                let file = if file_name.is_empty() { String::new() } else { format!("; filename=\"{}\"", escape(file_name)) };
                let kind = if mime_type.is_empty() { "application/octet-stream" } else { mime_type };
                let head =
                    format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"{file}\r\nContent-Type: {kind}\r\n\r\n");
                body.extend_from_slice(head.as_bytes());
                body.extend_from_slice(bytes);
                body.extend_from_slice(b"\r\n");
            }
        }
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

fn signed_out<T>() -> Result<T, ServiceError> {
    Err(ServiceError::sign_in_first())
}

#[async_trait]
#[allow(unused_variables)]
pub trait CentralAuth: Send + Sync {
    /// `getState(): CentralAuthState` (`packages/contracts/src/ipc-app-auth.ts`). Signed out: `{ status: "signed_out" }`.
    async fn get_state(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "status": "signed_out" }))
    }

    /// `hasSession(): boolean`. Signed out: false.
    async fn has_session(&self) -> bool {
        false
    }

    /// `getSignedInUser(): CentralAuthUser`. Signed out: fails with `error.auth.signInFirst`.
    async fn get_signed_in_user(&self) -> Result<Value, ServiceError> {
        signed_out()
    }

    /// `hostSiteCredential(hostId): { hostId, machineToken } | null`. Signed out: none.
    async fn host_site_credential(&self, host_id: &str) -> Option<HostSiteCredential> {
        None
    }

    /// `useHostCredential(hostId, machineToken | null)`: keeps (or, with `None`, forgets) the machine token of a host
    /// site that [`CentralAuth::host_site_credential`] then gives (the local server child after its publish command).
    /// Not ready: nothing is kept.
    async fn use_host_credential(&self, host_id: &str, machine_token: Option<String>) {}

    /// Forgets the machine token of a host for good, also in the stored sign-in, so that the next registration of the
    /// host gets a new one and the account service refuses the old one.
    async fn forget_host_credential(&self, host_id: &str) {
        self.use_host_credential(host_id, None).await;
    }

    /// `resolveApiUrl(path): string` (`new URL(path, apiUrl)`, see [`resolve_url`]). Not configured: on
    /// [`PLACEHOLDER_API_URL`] (it works signed out too).
    async fn resolve_api_url(&self, path: &str) -> Result<String, ServiceError> {
        resolve_url(PLACEHOLDER_API_URL, path)
    }

    /// `requestAuthorized(path, init, decoder, timeoutMs?)`: a request with the account's session; the answer is the
    /// JSON body (the caller decodes it, as the TS `decoder` does). Signed out: fails with `error.auth.signInFirst`.
    async fn request_authorized(
        &self,
        path: &str,
        init: AuthRequest,
        timeout_ms: Option<u64>,
    ) -> Result<Value, ServiceError> {
        signed_out()
    }

    /// `downloadAuthorized(path, timeoutMs?): Uint8Array`. Signed out: fails with `error.auth.signInFirst`.
    async fn download_authorized(&self, path: &str, timeout_ms: Option<u64>) -> Result<Vec<u8>, ServiceError> {
        signed_out()
    }

    /// `listRemoteSignalHomes(hostId): RemoteSignalHomeEntry[]` (`{ id, url }`). Signed out: no machine token for the
    /// host, so it fails with `error.auth.hostCredentialUnavailable`.
    async fn list_remote_signal_homes(&self, host_id: &str) -> Result<Vec<Value>, ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    // The host calls of the account (`HostService` options of `application-services.ts`; added by SRV2). Signed out,
    // each fails at its first step as in TS: an authorized request has no session (`sign_in_required`), a host request
    // has no machine token (`error.auth.hostCredentialUnavailable`). Values are the TS shapes as JSON.

    /// `registerRemoteHost({ hostId, name, ownerMembershipId, devicePublicKey?, automatic? }): RegisteredRemoteHost`.
    async fn register_remote_host(&self, input: Value) -> Result<Value, ServiceError> {
        Err(sign_in_required())
    }

    /// `handOverRemoteHostKey(hostId, handover: HostKeyHandover): "accepted" | "refused"`. Signed out: no machine
    /// token, so the authorized `GET /v2/remote/hosts/` fails.
    async fn hand_over_remote_host_key(&self, host_id: &str, handover: Value) -> Result<String, ServiceError> {
        Err(sign_in_required())
    }

    /// `issueRemoteHostTicket(hostId, home?: { failedSignalUrl?, preferredSignalHome? })`: `{ ticket, signalUrl,
    /// expiresAt }`.
    async fn issue_remote_host_ticket(&self, host_id: &str, home: Option<Value>) -> Result<Value, ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    /// `verifyRemoteSessionTicket(ticket)`: the claims of a remote session ticket that the account service signed
    /// (`VerifiedRemoteSessionTicket`). The host's WebRTC gateway checks each client with it. Not ready: refused.
    async fn verify_remote_session_ticket(&self, ticket: &str) -> Result<Value, ServiceError> {
        Err(ServiceError::not_ready())
    }

    /// `registerWebhookRoute(hostId, routeId)`: the route of a webhook on the signal service, with the host's machine
    /// token (no token: `error.auth.hostCredentialUnavailable`). A route that another host holds fails with the
    /// `AuthApiError` code `webhook_route_conflict` (reference `http/<status>/webhook_route_conflict`).
    async fn register_webhook_route(&self, host_id: &str, route_id: &str) -> Result<(), ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    /// `revokeWebhookRoute(hostId, routeId)`, with the host's machine token.
    async fn revoke_webhook_route(&self, host_id: &str, route_id: &str) -> Result<(), ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    async fn send_push_notification(&self, host_id: &str, request: Value) -> Result<String, ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    /// `sendLiveActivityPush(hostId, push)`: `"sent"`, or `"gone"` when the phone's activity ended.
    async fn send_live_activity_push(&self, host_id: &str, push: Value) -> Result<String, ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    // The routes of the relay socket (`signal-ingress.ts`, `messaging-service.ts`; caller MSG3), each with the host's
    // machine token (no token: `error.auth.hostCredentialUnavailable`).

    /// `issueWebhookRoute(hostId): string` (the ticket of `POST /v2/remote/hosts/<id>/webhook-route`).
    async fn issue_webhook_route(&self, host_id: &str) -> Result<String, ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    /// `issueGitHubRoute(hostId, githubToken, repositories): GitHubRouteTicket` (`{ ticket, repositories }`).
    async fn issue_github_route(
        &self,
        host_id: &str,
        github_token: &str,
        repositories: &[String],
    ) -> Result<Value, ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    /// `issueSlackRoute(hostId): { ticket, ids: string[] | null }`.
    async fn issue_slack_route(&self, host_id: &str) -> Result<Value, ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    /// `unlinkSlackWorkspace(hostId, teamId)`.
    async fn unlink_slack_workspace(&self, host_id: &str, team_id: &str) -> Result<(), ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    /// `issueDiscordRoute(hostId): string` (the ticket).
    async fn issue_discord_route(&self, host_id: &str) -> Result<String, ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    /// `unlinkDiscordGuild(hostId, guildId)`.
    async fn unlink_discord_guild(&self, host_id: &str, guild_id: &str) -> Result<(), ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    /// `issueTelegramRoute(hostId): { ticket, ids: string[] | null }`.
    async fn issue_telegram_route(&self, host_id: &str) -> Result<Value, ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    /// `createTelegramLink(hostId): { botUsername, code }`.
    async fn create_telegram_link(&self, host_id: &str) -> Result<Value, ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    /// `unlinkTelegramChat(hostId, chatId)`.
    async fn unlink_telegram_chat(&self, host_id: &str, chat_id: &str) -> Result<(), ServiceError> {
        Err(ServiceError::new(TEXT_HOST_CREDENTIAL_UNAVAILABLE))
    }

    /// `listRemoteMembers(hostId): RemoteMemberRecord[]` (`avatarUrl` already resolved on the API address).
    async fn list_remote_members(&self, host_id: &str) -> Result<Vec<Value>, ServiceError> {
        Err(sign_in_required())
    }

    /// `listRemoteHosts()`: `GET /v2/remote/hosts/` (`RemoteHostSummary[]`, as JSON). Signed out: no token.
    async fn list_remote_hosts(&self) -> Result<Vec<Value>, ServiceError> {
        Err(sign_in_required())
    }

    /// `removeOwnedRemoteHost(hostId)` (`DELETE /v2/remote/hosts/<id>/`; the `remove` of `LocalServerAccount`). A host
    /// that is not on the account (`isHostNotOnAccount`) fails with the reference `http/403/...` or `http/404/...`.
    async fn remove_owned_remote_host(&self, host_id: &str) -> Result<(), ServiceError> {
        Err(sign_in_required())
    }

    /// `updateRemoteMember(hostId, membershipId, role, reactivate)`.
    async fn update_remote_member(
        &self,
        host_id: &str,
        membership_id: &str,
        role: &str,
        reactivate: bool,
    ) -> Result<(), ServiceError> {
        Err(sign_in_required())
    }

    /// `removeRemoteMember(hostId, membershipId)`.
    async fn remove_remote_member(&self, host_id: &str, membership_id: &str) -> Result<(), ServiceError> {
        Err(sign_in_required())
    }

    /// `createRemoteInvite(hostId, { role, email?, permanent? }): { inviteId, token, expiresAt, permanent, useCount }`.
    async fn create_remote_invite(&self, host_id: &str, input: Value) -> Result<Value, ServiceError> {
        Err(sign_in_required())
    }

    /// `listRemoteInvites(hostId): RemoteInviteRecord[]`.
    async fn list_remote_invites(&self, host_id: &str) -> Result<Vec<Value>, ServiceError> {
        Err(sign_in_required())
    }

    /// `revokeRemoteInvite(inviteId)`.
    async fn revoke_remote_invite(&self, invite_id: &str) -> Result<(), ServiceError> {
        Err(sign_in_required())
    }

    /// `sendTeamInviteEmail({ email, serverName, inviteUrl, role })`.
    async fn send_team_invite_email(&self, input: Value) -> Result<(), ServiceError> {
        Err(sign_in_required())
    }

    /// `updateRemoteHostLogo(hostId, image: { mimeType, bytes } | null, version?): string | null` (the logo key).
    async fn update_remote_host_logo(
        &self,
        host_id: &str,
        image: Option<(String, Vec<u8>)>,
        version: Option<String>,
    ) -> Result<Option<String>, ServiceError> {
        Err(sign_in_required())
    }

    async fn download_remote_host_logo(&self, host_id: &str, version: &str) -> Result<(Vec<u8>, String), ServiceError> {
        Err(sign_in_required())
    }

    /// `updateRemoteHostAppearance(hostId, appearance: ServerAppearance | null)`.
    async fn update_remote_host_appearance(&self, host_id: &str, appearance: Value) -> Result<(), ServiceError> {
        Err(sign_in_required())
    }

    /// `endRemoteSession(sessionId)`.
    async fn end_remote_session(&self, session_id: &str) -> Result<(), ServiceError> {
        Err(sign_in_required())
    }

    // The client calls of the WebRTC transport (`TeamWebRtcClientTransport` options of `application-services.ts`).

    /// `startRemoteSession(hostId)`: `{ sessionId, hostId, expiresAt }` (`expiresAt` in ms since the epoch).
    async fn start_remote_session(&self, host_id: &str) -> Result<Value, ServiceError> {
        Err(sign_in_required())
    }

    /// `issueRemoteSessionTicket(sessionId, clientPublicKey)`: `{ ticket, expiresAt, signalUrl }`.
    async fn issue_remote_session_ticket(&self, session_id: &str, client_public_key: &str) -> Result<Value, ServiceError> {
        Err(sign_in_required())
    }

    /// `previewRemoteInvite(token)`: `RemoteInvitePreview` (no session needed).
    async fn preview_remote_invite(&self, token: &str) -> Result<Value, ServiceError> {
        Err(sign_in_required())
    }

    /// `acceptRemoteInvite(token)`: `{ hostId, membershipId, role }`.
    async fn accept_remote_invite(&self, token: &str) -> Result<Value, ServiceError> {
        Err(sign_in_required())
    }

    /// `setRemoteHostHidden(hostId, hidden)`.
    async fn set_remote_host_hidden(&self, host_id: &str, hidden: bool) -> Result<(), ServiceError> {
        Err(sign_in_required())
    }

    // The team calls of the remote servers (`CentralAccountSession` of `remote-server-manager.ts` and the owner
    // transfer handlers of `team-handlers.ts`; added by SRV1). Signed out, each is an authorized request without a
    // session (`sign_in_required`).

    /// `createTeamAuthTicket(serverId): string`.
    async fn create_team_auth_ticket(&self, server_id: &str) -> Result<String, ServiceError> {
        Err(sign_in_required())
    }

    /// `redeemTeamAuthTicket(ticket, serverId): CentralAuthUser | null` (the Team API's `/v1/join/account` and
    /// `/v1/auth/account`; caller SRV2). No session is needed: an empty ticket or a 401 of the service is `None`, the
    /// user's `avatarUrl` is resolved on the API address. Not ready until the account is installed (SRV2's host then
    /// answers the error text).
    async fn redeem_team_auth_ticket(&self, ticket: &str, server_id: &str) -> Result<Option<Value>, ServiceError> {
        Err(ServiceError::not_ready())
    }

    /// `pendingOwnerTransfer(hostId): OwnerTransfer | null`.
    async fn pending_owner_transfer(&self, host_id: &str) -> Result<Value, ServiceError> {
        Err(sign_in_required())
    }

    /// `startOwnerTransfer(hostId, email): OwnerTransfer`.
    async fn start_owner_transfer(&self, host_id: &str, email: &str) -> Result<Value, ServiceError> {
        Err(sign_in_required())
    }

    /// `cancelOwnerTransfer(hostId)`.
    async fn cancel_owner_transfer(&self, host_id: &str) -> Result<(), ServiceError> {
        Err(sign_in_required())
    }
}

/// `error.auth.hostCredentialUnavailable`.
pub const TEXT_HOST_CREDENTIAL_UNAVAILABLE: &str =
    "The remote host credential is unavailable. Register the host again.";
/// `error.auth.signInRequired`.
pub const TEXT_SIGN_IN_REQUIRED: &str = "Sign in is required.";

/// An authorized request without a session: `AuthApiError(401, "unauthorized", sourceText("error.auth.signInRequired"))`
/// (`#authorizedRequestEffect`), reference `http/401/unauthorized`.
pub fn sign_in_required() -> ServiceError {
    ServiceError::with_reference(TEXT_SIGN_IN_REQUIRED, "http/401/unauthorized")
}

/// The account before its owner installs it: nobody is signed in.
pub struct SignedOutAccount;

impl CentralAuth for SignedOutAccount {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_form_is_encoded_as_undici_encodes_form_data() {
        let fields = vec![
            FormField::text("snapshot", "{\"a\":\"x\ny\"}"),
            FormField::text("na\"me\r\n", "a\rb"),
            FormField::file("avatar", vec![0x89, b'P', b'N', b'G'], "image/png", "avatar"),
            FormField::file("blob", vec![1], "", ""),
        ];
        let (content_type, body) = encode_form_data(&fields, 42);
        let boundary = "----formdata-undici-000000000042";
        assert_eq!(content_type, format!("multipart/form-data; boundary={boundary}"));
        let mut expected = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"snapshot\"\r\n\r\n{{\"a\":\"x\r\ny\"}}\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"na%22me%0D%0A\"\r\n\r\na\r\nb\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"avatar\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .into_bytes();
        expected.extend_from_slice(&[0x89, b'P', b'N', b'G']);
        expected.extend_from_slice(
            format!(
                "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"blob\"\r\nContent-Type: application/octet-stream\r\n\r\n\u{1}\r\n--{boundary}--\r\n"
            )
            .as_bytes(),
        );
        assert_eq!(body, expected);
        assert_eq!(AuthRequest::form("POST", fields.clone()).form, Some(fields));
    }

    #[tokio::test]
    async fn the_signed_out_account_resolves_addresses_and_refuses_the_rest() {
        let account = SignedOutAccount;
        assert_eq!(account.resolve_api_url("/").await.as_deref(), Ok("http://account-service.invalid/"));
        assert_eq!(
            account.resolve_api_url("/v2/skills").await.as_deref(),
            Ok("http://account-service.invalid/v2/skills")
        );
        let avatar = "https://cdn.example.com/a.png";
        assert_eq!(account.resolve_api_url(avatar).await.as_deref(), Ok(avatar));
        assert_eq!(resolve_url("http://h.test/api/", "v2/x").as_deref(), Ok("http://h.test/api/v2/x"));
        assert_eq!(resolve_url("http://h.test/api/", "/v2/x").as_deref(), Ok("http://h.test/v2/x"));
        assert_eq!(account.download_authorized("/v2/file", Some(1000)).await, Err(ServiceError::sign_in_first()));
        assert_eq!(AuthRequest::json("POST", &json!({ "a": 1 })).body.as_deref(), Some(r#"{"a":1}"#));
    }

    #[test]
    fn the_placeholder_address_is_that_of_the_app() {
        let source =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/account-service-access.ts"))
                .unwrap();
        assert!(source.contains(&format!("const ACCOUNT_SERVICE_PLACEHOLDER_URL = \"{PLACEHOLDER_API_URL}\";")));
        let auth =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/central-auth-manager.ts"))
                .unwrap();
        assert!(auth.contains("return new URL(path, this.#apiUrl).toString();"));
    }
}
