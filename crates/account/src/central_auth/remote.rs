//! The remote host calls of `CentralAuthManager`: host registration and its machine credential, the host's tickets
//! and routes (Signal, webhooks, GitHub, Slack, Discord, Telegram, pushes), remote sessions, invitations, members,
//! the host's logo and appearance, team tickets and the owner session of a transferred host.
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::{CentralAuth, DEFAULT_TIMEOUT, HOST_ID_HEADER, HOST_TOKEN_HEADER, Init, api_error_from_response};
use crate::errors::{ApiError, AuthError};
use crate::http::Response;
use crate::js;
use crate::mobile_connect::server_clock_offset_ms;
use crate::records::{self, Decoded};
use crate::remote_records as decode;
use crate::remote_ticket;
use crate::texts;

/// `RelayCaller`: a request of a host (with its machine credential) or of the signed-in person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayCaller {
    Server { host_id: String },
    Personal,
}

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const JWKS_TIMEOUT: Duration = Duration::from_secs(10);

enum Failure {
    Jose(remote_ticket::JoseError),
    Auth(AuthError),
}

fn host_path(host_id: &str, rest: &str) -> String {
    format!("/v2/remote/hosts/{}{rest}", js::encode_uri_component(host_id))
}

fn ignore(_: Value, _: &Response) -> Result<(), AuthError> {
    Ok(())
}

/// `isFinalClientError(error)`: a 4xx answer other than 408 and 429.
pub fn is_final_client_error(error: &AuthError) -> bool {
    error.api().is_some_and(|api| (400..500).contains(&api.status) && api.status != 408 && api.status != 429)
}

/// `{ machineToken, ...fields }`.
fn with_machine_token(machine_token: &str, fields: &Value) -> Value {
    let mut body = Map::new();
    body.insert("machineToken".to_owned(), json!(machine_token));
    if let Some(fields) = fields.as_object() {
        for (key, value) in fields {
            body.insert(key.clone(), value.clone());
        }
    }
    Value::Object(body)
}

impl CentralAuth {
    /// `registerRemoteHost({ hostId, name, ownerMembershipId, devicePublicKey?, automatic? })`: the stored machine
    /// token is sent again; a new one is kept.
    pub async fn register_remote_host(&self, input: &Value) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let host_id = input.get("hostId").and_then(Value::as_str).unwrap_or_default().to_owned();
        let (session_token, stored) = {
            let shared = self.shared();
            (shared.session_token.clone(), shared.host_token(&host_id))
        };
        let mut body = input.as_object().cloned().unwrap_or_default();
        body.insert("rotateCredential".to_owned(), json!(stored.is_none()));
        if let Some(token) = &stored {
            body.insert("machineToken".to_owned(), json!(token));
        }
        let init = Init::json("POST", &Value::Object(body));
        let result = self.authorized("/v2/remote/hosts/register", init, decode::decode_registered_remote_host).await?;
        if self.shared().session_token != session_token {
            return Err(AuthError::message(texts::ACCOUNT_CHANGED_DURING_REGISTER));
        }
        if let Some(token) = result.get("machineToken").and_then(Value::as_str).filter(|token| !token.is_empty()) {
            self.shared().set_host_token(&host_id, token);
        }
        self.write_stored_session(false).await?;
        Ok(result)
    }

    /// Forgets the host's machine token, also in the stored sign-in: the next registration asks for a new one.
    pub async fn forget_host_credential(&self, host_id: &str) -> Result<(), AuthError> {
        let _owned = self.owned();
        self.use_host_credential(host_id, None);
        self.write_stored_session(false).await
    }

    /// `handOverRemoteHostKey(hostId, handover)`: `accepted` or `refused`.
    pub async fn hand_over_remote_host_key(&self, host_id: &str, handover: &Value) -> Result<&'static str, AuthError> {
        let _owned = self.owned();
        let machine_token = self.shared().host_token(host_id);
        let Some(machine_token) = machine_token else {
            let hosts = self.list_hosts().await?;
            let key = host_id.to_lowercase();
            let host = hosts.iter().find(|entry| entry["hostId"].as_str().is_some_and(|id| id.to_lowercase() == key));
            let accepted = host.and_then(|host| host.get("devicePublicKey")) == handover.get("publicKey");
            return Ok(if accepted { "accepted" } else { "refused" });
        };
        let init = Init::json("POST", &json!({ "machineToken": machine_token, "handover": handover }));
        match self.authorized_request(&host_path(host_id, "/key-handover"), init, None, ignore).await {
            Ok(()) => Ok("accepted"),
            Err(error) if is_final_client_error(&error) => Ok("refused"),
            Err(error) => Err(error),
        }
    }

    /// `requestAsHost(hostId, path, init, decoder, timeoutMs)`: a request with the host's machine credential.
    pub async fn request_as_host(&self, host_id: &str, path: &str, init: Init, timeout: Option<Duration>) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let init = self.with_host_headers(host_id, init)?;
        self.request(path, init, timeout.unwrap_or(DEFAULT_TIMEOUT), |value, _| Ok(value)).await
    }

    /// `relayFetch(caller, path, init)`: the raw answer of the account service (`redirect: "error"`).
    pub async fn relay_fetch(&self, caller: &RelayCaller, path: &str, init: Init, timeout: Duration) -> Result<Response, AuthError> {
        let _owned = self.owned();
        let init = match caller {
            RelayCaller::Server { host_id } => self.with_host_headers(host_id, init)?,
            RelayCaller::Personal => {
                let token = self.shared().session_token.clone();
                let Some(token) = token else { return Err(ApiError::sign_in_required().into()) };
                init.with_header("Authorization", &format!("Bearer {token}"))
            }
        };
        self.fetch_with(path, init, timeout, true).await
    }

    /// `downloadAsHost(hostId, path, timeoutMs = 30_000)`.
    pub async fn download_as_host(&self, host_id: &str, path: &str, timeout: Option<Duration>) -> Result<Vec<u8>, AuthError> {
        let _owned = self.owned();
        let init = self.with_host_headers(host_id, Init::method("GET"))?;
        let response = self.fetch(path, init, timeout.unwrap_or(DOWNLOAD_TIMEOUT)).await?;
        if !response.ok() {
            return Err(api_error_from_response(&response).into());
        }
        Ok(response.body)
    }

    async fn host_request(&self, host_id: &str, rest: &str, method: &'static str, fields: &Value, decode: fn(&Value) -> Decoded) -> Decoded {
        let _owned = self.owned();
        let machine_token = self.host_machine_token(host_id)?;
        let init = Init::json(method, &with_machine_token(&machine_token, fields));
        self.request(&host_path(host_id, rest), init, DEFAULT_TIMEOUT, |value, _| decode(&value)).await
    }

    /// `issueRemoteHostTicket(hostId, home?)`: `{ ticket, expiresAt, signalUrl }`. With `home` the service may move the
    /// host to another Signal home.
    pub async fn issue_remote_host_ticket(&self, host_id: &str, home: Option<&Value>) -> Result<Value, AuthError> {
        let fields = match home {
            Some(home) => {
                let mut fields = Map::new();
                fields.insert("signalHome".to_owned(), json!(true));
                if let Some(failed) = home.get("failedSignalUrl") {
                    fields.insert("failedSignalUrl".to_owned(), failed.clone());
                }
                if let Some(preferred) = home.get("preferredSignalHome").filter(|value| value.as_str().is_some_and(|home| !home.is_empty())) {
                    fields.insert("preferredSignalHome".to_owned(), preferred.clone());
                }
                Value::Object(fields)
            }
            None => json!({ "signalHome": false }),
        };
        self.host_request(host_id, "/ticket", "POST", &fields, decode::decode_remote_session_ticket).await
    }

    /// `listRemoteSignalHomes(hostId)`: `[{ id, url }]`.
    pub async fn list_remote_signal_homes(&self, host_id: &str) -> Result<Vec<Value>, AuthError> {
        let homes = self.host_request(host_id, "/signal-homes", "POST", &json!({}), |value| decode::decode_remote_signal_homes(value).map(Value::Array)).await?;
        Ok(homes.as_array().cloned().unwrap_or_default())
    }

    /// `issueWebhookRoute(hostId)`: the route ticket.
    pub async fn issue_webhook_route(&self, host_id: &str) -> Result<String, AuthError> {
        let ticket = self.host_request(host_id, "/webhook-route", "POST", &json!({}), |value| decode::decode_field(value, "Webhook route", "ticket").map(Value::String)).await?;
        Ok(ticket.as_str().unwrap_or_default().to_owned())
    }

    /// `issueGitHubRoute(hostId, githubToken, repositories)`: `{ ticket, repositories }`.
    pub async fn issue_github_route(&self, host_id: &str, github_token: &str, repositories: &[String]) -> Result<Value, AuthError> {
        let fields = json!({ "githubToken": github_token, "repositories": repositories });
        self.host_request(host_id, "/github-route", "POST", &fields, decode::decode_github_route_ticket).await
    }

    /// `registerWebhookRoute(hostId, routeId)`.
    pub async fn register_webhook_route(&self, host_id: &str, route_id: &str) -> Result<(), AuthError> {
        let fields = json!({ "routeId": route_id });
        self.host_request(host_id, "/webhook-routes", "POST", &fields, |value| decode::decode_field(value, "Webhook route", "routeId").map(Value::String)).await?;
        Ok(())
    }

    /// `revokeWebhookRoute(hostId, routeId)`.
    pub async fn revoke_webhook_route(&self, host_id: &str, route_id: &str) -> Result<(), AuthError> {
        self.host_request(host_id, "/webhook-routes", "DELETE", &json!({ "routeId": route_id }), records::decode_void).await?;
        Ok(())
    }

    /// `issueSlackRoute(hostId)`: `{ ticket, ids }` (the linked Slack teams).
    pub async fn issue_slack_route(&self, host_id: &str) -> Result<Value, AuthError> {
        self.host_request(host_id, "/slack-route", "POST", &json!({}), |value| decode::decode_linked_route(value, "Slack route", "teams")).await
    }

    /// `unlinkSlackWorkspace(hostId, teamId)`.
    pub async fn unlink_slack_workspace(&self, host_id: &str, team_id: &str) -> Result<(), AuthError> {
        self.host_request(host_id, "/slack-disconnect", "POST", &json!({ "teamId": team_id }), |value| Ok(value.clone())).await?;
        Ok(())
    }

    /// `issueDiscordRoute(hostId)`: the route ticket.
    pub async fn issue_discord_route(&self, host_id: &str) -> Result<String, AuthError> {
        let ticket = self.host_request(host_id, "/discord-route", "POST", &json!({}), |value| decode::decode_field(value, "Discord route", "ticket").map(Value::String)).await?;
        Ok(ticket.as_str().unwrap_or_default().to_owned())
    }

    /// `unlinkDiscordGuild(hostId, guildId)`.
    pub async fn unlink_discord_guild(&self, host_id: &str, guild_id: &str) -> Result<(), AuthError> {
        self.host_request(host_id, "/discord-disconnect", "POST", &json!({ "guildId": guild_id }), |value| Ok(value.clone())).await?;
        Ok(())
    }

    /// `issueTelegramRoute(hostId)`: `{ ticket, ids }` (the linked Telegram chats).
    pub async fn issue_telegram_route(&self, host_id: &str) -> Result<Value, AuthError> {
        self.host_request(host_id, "/telegram-route", "POST", &json!({}), |value| decode::decode_linked_route(value, "Telegram route", "chats")).await
    }

    /// `createTelegramLink(hostId)`: `{ botUsername, code }`.
    pub async fn create_telegram_link(&self, host_id: &str) -> Result<Value, AuthError> {
        self.host_request(host_id, "/telegram-link", "POST", &json!({}), decode::decode_telegram_link).await
    }

    /// `unlinkTelegramChat(hostId, chatId)`.
    pub async fn unlink_telegram_chat(&self, host_id: &str, chat_id: &str) -> Result<(), AuthError> {
        self.host_request(host_id, "/telegram-disconnect", "POST", &json!({ "chatId": chat_id }), |value| Ok(value.clone())).await?;
        Ok(())
    }

    /// `sendLiveActivityPush(hostId, push)`: `sent`, or `gone` (410) when the device's activity ended.
    pub async fn send_live_activity_push(&self, host_id: &str, push: &Value) -> Result<&'static str, AuthError> {
        match self.host_request(host_id, "/live-activity", "POST", push, |value| Ok(value.clone())).await {
            Ok(_) => Ok("sent"),
            Err(error) if error.is_api_status(410) => Ok("gone"),
            Err(error) if route_missing(&error) => Ok("unavailable"),
            Err(error) => Err(error),
        }
    }

    /// `sendPushNotification(hostId, { platform, push })`: `sent`, or `gone` (410).
    pub async fn send_push_notification(&self, host_id: &str, request: &Value) -> Result<&'static str, AuthError> {
        let route = if request.get("platform").and_then(Value::as_str) == Some("android") { "/android-notification" } else { "/notification" };
        let push = request.get("push").cloned().unwrap_or(Value::Null);
        match self.host_request(host_id, route, "POST", &push, |value| Ok(value.clone())).await {
            Ok(_) => Ok("sent"),
            Err(error) if error.is_api_status(410) => Ok("gone"),
            Err(error) if route_missing(&error) => Ok("unavailable"),
            Err(error) => Err(error),
        }
    }

    /// `startRemoteSession(hostId)`: `{ sessionId, hostId, expiresAt }`.
    pub async fn start_remote_session(&self, host_id: &str) -> Result<Value, AuthError> {
        let _owned = self.owned();
        self.authorized("/v2/remote/sessions/", Init::json("POST", &json!({ "hostId": host_id })), decode::decode_remote_session).await
    }

    async fn list_hosts(&self) -> Result<Vec<Value>, AuthError> {
        self.authorized_request("/v2/remote/hosts/", Init::method("GET"), None, |value, _| decode::decode_remote_hosts(&value)).await
    }

    /// `listRemoteHosts()`.
    pub async fn list_remote_hosts(&self) -> Result<Vec<Value>, AuthError> {
        let _owned = self.owned();
        self.list_hosts().await
    }

    /// `issueRemoteSessionTicket(sessionId, clientPublicKey)`.
    pub async fn issue_remote_session_ticket(&self, session_id: &str, client_public_key: &str) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let path = format!("/v2/remote/sessions/{}/ticket", js::encode_uri_component(session_id));
        let init = Init::json("POST", &json!({ "clientPublicKey": client_public_key }));
        self.authorized(&path, init, decode::decode_remote_session_ticket).await
    }

    /// `endRemoteSession(sessionId)`.
    pub async fn end_remote_session(&self, session_id: &str) -> Result<(), AuthError> {
        let _owned = self.owned();
        let path = format!("/v2/remote/sessions/{}/end", js::encode_uri_component(session_id));
        self.authorized(&path, Init::method("POST"), records::decode_void).await.map(|_| ())
    }

    /// `createRemoteInvite(hostId, { role, email?, permanent? })`.
    pub async fn create_remote_invite(&self, host_id: &str, input: &Value) -> Result<Value, AuthError> {
        let _owned = self.owned();
        self.authorized(&host_path(host_id, "/invites"), Init::json("POST", input), decode::decode_created_remote_invite).await
    }

    /// `listRemoteInvites(hostId)`.
    pub async fn list_remote_invites(&self, host_id: &str) -> Result<Vec<Value>, AuthError> {
        let _owned = self.owned();
        self.authorized_request(&host_path(host_id, "/invites"), Init::method("GET"), None, |value, _| decode::decode_remote_invites(&value)).await
    }

    /// `previewRemoteInvite(token)` (no session needed).
    pub async fn preview_remote_invite(&self, token: &str) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let init = Init::json("POST", &json!({ "token": token }));
        self.request("/v2/remote/invites/preview", init, DEFAULT_TIMEOUT, |value, _| decode::decode_remote_invite_preview(&value)).await
    }

    /// `acceptRemoteInvite(token)`: `{ hostId, membershipId, role }`.
    pub async fn accept_remote_invite(&self, token: &str) -> Result<Value, AuthError> {
        let _owned = self.owned();
        self.authorized("/v2/remote/invites/accept", Init::json("POST", &json!({ "token": token })), decode::decode_accepted_remote_invite).await
    }

    /// `revokeRemoteInvite(inviteId)`.
    pub async fn revoke_remote_invite(&self, invite_id: &str) -> Result<(), AuthError> {
        let _owned = self.owned();
        let path = format!("/v2/remote/invites/{}", js::encode_uri_component(invite_id));
        self.authorized(&path, Init::method("DELETE"), records::decode_void).await.map(|_| ())
    }

    /// `listRemoteMembers(hostId)`: each `avatarUrl` resolved on the account service address.
    pub async fn list_remote_members(&self, host_id: &str) -> Result<Vec<Value>, AuthError> {
        let _owned = self.owned();
        let members = self
            .authorized_request(&host_path(host_id, "/members/"), Init::method("GET"), None, |value, _| decode::decode_remote_members(&value))
            .await?;
        members
            .into_iter()
            .map(|mut member| {
                let avatar = match member.get("avatarUrl").and_then(Value::as_str).filter(|url| !url.is_empty()) {
                    Some(url) => Value::String(self.resolve_api_url(url)?),
                    None => Value::Null,
                };
                member["avatarUrl"] = avatar;
                Ok(member)
            })
            .collect()
    }

    /// `updateRemoteMember(hostId, membershipId, role, reactivate = false)`.
    pub async fn update_remote_member(&self, host_id: &str, membership_id: &str, role: &str, reactivate: bool) -> Result<(), AuthError> {
        let _owned = self.owned();
        let path = host_path(host_id, &format!("/members/{}", js::encode_uri_component(membership_id)));
        let body = if reactivate { json!({ "role": role, "reactivate": true }) } else { json!({ "role": role }) };
        self.authorized(&path, Init::json("PATCH", &body), records::decode_void).await.map(|_| ())
    }

    /// `removeRemoteMember(hostId, membershipId)`.
    pub async fn remove_remote_member(&self, host_id: &str, membership_id: &str) -> Result<(), AuthError> {
        let _owned = self.owned();
        let path = host_path(host_id, &format!("/members/{}", js::encode_uri_component(membership_id)));
        self.authorized(&path, Init::method("DELETE"), records::decode_void).await.map(|_| ())
    }

    /// `removeOwnedRemoteHost(hostId)`.
    pub async fn remove_owned_remote_host(&self, host_id: &str) -> Result<(), AuthError> {
        let _owned = self.owned();
        self.authorized(&host_path(host_id, "/"), Init::method("DELETE"), records::decode_void).await.map(|_| ())
    }

    /// `setRemoteHostHidden(hostId, hidden)`.
    pub async fn set_remote_host_hidden(&self, host_id: &str, hidden: bool) -> Result<(), AuthError> {
        let _owned = self.owned();
        self.authorized(&host_path(host_id, "/hidden"), Init::json("PUT", &json!({ "hidden": hidden })), records::decode_void).await.map(|_| ())
    }

    /// `updateRemoteHostLogo(hostId, image | null, version?)`: the new logo key, or `None` when it was removed.
    pub async fn update_remote_host_logo(
        &self,
        host_id: &str,
        image: Option<(String, Vec<u8>)>,
        version: Option<&str>,
    ) -> Result<Option<String>, AuthError> {
        let _owned = self.owned();
        let path = host_path(host_id, "/logo");
        let Some((mime_type, bytes)) = image else {
            self.authorized(&path, Init::method("DELETE"), records::decode_void).await?;
            return Ok(None);
        };
        let mut init = Init::method("PUT").with_header("Content-Type", &mime_type);
        if let Some(version) = version.filter(|version| !version.is_empty()) {
            init = init.with_header("CodeBot-Logo-Version", version);
        }
        init.body = Some(bytes);
        let key = self
            .authorized_request(&path, init, None, |value, _| decode::decode_field(&value, "remote host logo", "logoKey"))
            .await?;
        Ok(Some(key))
    }

    /// `updateRemoteHostAppearance(hostId, appearance | null)`.
    pub async fn update_remote_host_appearance(&self, host_id: &str, appearance: &Value) -> Result<(), AuthError> {
        let _owned = self.owned();
        let init = Init::json("PUT", &json!({ "appearance": appearance }));
        self.authorized_request(&host_path(host_id, "/appearance"), init, None, |value, _| js::record(&value, "remote host appearance").map(|_| ()))
            .await
    }

    /// `downloadRemoteHostLogo(hostId, version)`: the bytes and their media type.
    pub async fn download_remote_host_logo(&self, host_id: &str, version: &str) -> Result<(Vec<u8>, String), AuthError> {
        let _owned = self.owned();
        let token = self.shared().session_token.clone();
        let Some(token) = token else { return Err(ApiError::sign_in_required().into()) };
        let base = self.shared().api_url.clone();
        let mut url = js::resolve(&host_path(host_id, "/logo"), &base)?;
        url.query_pairs_mut().append_pair("v", version);
        let init = Init::method("GET").with_header("Authorization", &format!("Bearer {token}"));
        let response = self.fetch(url.as_str(), init, DOWNLOAD_TIMEOUT).await?;
        if !response.ok() {
            return Err(api_error_from_response(&response).into());
        }
        let mime_type = response
            .header("content-type")
            .and_then(|value| value.split(';').next())
            .map(js::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("application/octet-stream")
            .to_owned();
        Ok((response.body, mime_type))
    }

    /// `redeemTeamAuthTicket(ticket, serverId)`: the user of the ticket, or `None` (no ticket, or 401).
    pub async fn redeem_team_auth_ticket(&self, ticket: &str, server_id: &str) -> Result<Option<Value>, AuthError> {
        let _owned = self.owned();
        if ticket.is_empty() {
            return Ok(None);
        }
        let init = Init::json("POST", &json!({ "ticket": ticket, "serverId": server_id }));
        match self.request("/v1/team-auth/redeem", init, DEFAULT_TIMEOUT, |value, _| records::decode_user(&value)).await {
            Ok(user) => Ok(Some(self.resolve_user_avatar(&user))),
            Err(error) if error.is_api_status(401) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// `sendTeamInviteEmail({ email, serverName, inviteUrl, role })`.
    pub async fn send_team_invite_email(&self, input: &Value) -> Result<(), AuthError> {
        let _owned = self.owned();
        self.authorized("/v1/team-invitations/email", Init::json("POST", input), records::decode_void).await.map(|_| ())
    }

    /// `requestTransferredOwnerSession(hostId)`: `{ sessionToken, user }`, or `None` (404) when the host has no
    /// transferred owner session.
    pub async fn request_transferred_owner_session(&self, host_id: &str) -> Result<Option<Value>, AuthError> {
        let _owned = self.owned();
        let machine_token = self.host_machine_token(host_id)?;
        let previous = self.shared().session_token.clone();
        let mut body = json!({ "machineToken": machine_token });
        if let Some(previous) = previous.filter(|token| !token.is_empty()) {
            body["previousSessionToken"] = json!(previous);
        }
        let path = host_path(host_id, "/owner-session");
        match self.request(&path, Init::json("POST", &body), DEFAULT_TIMEOUT, |value, _| records::decode_session(&value)).await {
            Ok(session) => Ok(Some(session)),
            Err(error) if error.is_api_status(404) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// `applyTransferredOwnerSession(hostId, session)`: the new session keeps only this host's machine credential.
    pub async fn apply_transferred_owner_session(&self, host_id: &str, session: &Value) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let key = host_id.to_lowercase();
        let token = session["sessionToken"].as_str().unwrap_or_default().to_owned();
        let previous = {
            let mut shared = self.shared();
            let machine_token = shared.host_token(&key);
            let previous = (shared.team_host_tokens.clone(), shared.session_token.take(), shared.mobile_connect_link.take());
            shared.team_host_tokens.clear();
            if let Some(machine_token) = machine_token {
                shared.set_host_token(&key, &machine_token);
            }
            shared.session_token = Some(token);
            previous
        };
        if let Err(error) = self.write_stored_session(true).await {
            let mut shared = self.shared();
            (shared.team_host_tokens, shared.session_token, shared.mobile_connect_link) = previous;
            return Err(error);
        }
        let user = self.resolve_user_avatar(session.get("user").unwrap_or(&Value::Null));
        self.set_state(json!({ "status": "signed_in", "user": user }));
        Ok(user)
    }

    /// `verifyRemoteSessionTicket(ticket)`: the claims of a remote session ticket that the account service signed
    /// (its key set is read once, and once more when no key matches). A ticket lives for three minutes, so a clock of
    /// this computer that is ahead makes each new ticket look old: then the time of the service decides.
    pub async fn verify_remote_session_ticket(&self, ticket: &str) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let claims = match self.verify_with_key_set(ticket, false).await {
            Err(Failure::Jose(error)) if matches!(error.code, remote_ticket::NO_MATCHING_KEY | remote_ticket::EXPIRED) => {
                self.verify_with_key_set(ticket, true).await
            }
            other => other,
        };
        let claims = claims.map_err(|failure| match failure {
            Failure::Jose(error) => AuthError::from(error),
            Failure::Auth(error) => error,
        })?;
        remote_ticket::session_claims(&claims)
    }

    async fn verify_with_key_set(&self, ticket: &str, read_again: bool) -> Result<Map<String, Value>, Failure> {
        let cached = self.shared().remote_ticket_jwks.clone().filter(|_| !read_again);
        let (jwks, ahead_ms) = match cached {
            Some(jwks) => (jwks, 0.0),
            None => {
                let (jwks, ahead_ms) = self.fetch_remote_ticket_jwks().await.map_err(Failure::Auth)?;
                self.shared().remote_ticket_jwks = Some(jwks.clone());
                (jwks, ahead_ms)
            }
        };
        let now = ((js::now_ms() + ahead_ms) / 1_000.0).floor() as i64;
        remote_ticket::verify(ticket, &jwks, now).map_err(Failure::Jose)
    }

    /// `#fetchRemoteTicketJwks()`: the key set, and how many milliseconds the clock of the service is ahead.
    async fn fetch_remote_ticket_jwks(&self) -> Result<(Value, f64), AuthError> {
        let requested_at = js::now_ms();
        let response = self.fetch("/.well-known/jwks.json", Init::method("GET"), JWKS_TIMEOUT).await?;
        let received_at = js::now_ms();
        if !response.ok() {
            return Err(api_error_from_response(&response).into());
        }
        let value = js::parse_json_body(&response.body)?;
        let in_a_cache = response.header("Age").and_then(|age| age.trim().parse::<u32>().ok()).unwrap_or(0);
        let ahead_ms = server_clock_offset_ms(response.header("Date"), requested_at, received_at) + f64::from(in_a_cache) * 1_000.0;
        Ok((remote_ticket::decode_jwks(&value)?, ahead_ms))
    }

    /// The machine credential headers on a request (`#hostHeaders`).
    pub fn host_headers(&self, host_id: &str) -> Result<Vec<(String, String)>, AuthError> {
        let token = self.host_machine_token(host_id)?;
        Ok(vec![(HOST_ID_HEADER.to_owned(), host_id.to_owned()), (HOST_TOKEN_HEADER.to_owned(), token)])
    }
}

/// A clear "no push route here" answer: 501, a 404 that is not `host_not_found`, or the 503 of a service without a relay.
/// A temporary APNs 503 and `host_not_found` are errors: the caller retries them after a short wait.
fn route_missing(error: &AuthError) -> bool {
    let Some(api) = error.api() else { return false };
    match api.status {
        501 => true,
        404 => api.code != "host_not_found",
        503 => api.message == "Notifications are not available.",
        _ => false,
    }
}
