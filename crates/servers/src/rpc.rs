//! The `servers:*` request channels of `src/main/ipc/team-handlers.ts` (without `servers:take-pending-invite`, a
//! deep-link channel of the shell) and the forwarders of the manager's events (`renderer-forwarders.ts`).
//!
//! The local server answers through the host service (`AppServices::host`), another server through the manager.
//! `servers:update-member`, `servers:remove-member`, `servers:revoke-invite`, `servers:create-invite` and the owner
//! transfer channels are scoped (`{ serverId, payload }`); the shell lets every scope through and this module routes it.
use crate::error::{Failure, Outcome};
use crate::inputs;
use crate::js;
use crate::manager::RemoteServerManager;
use crate::ports;
use crate::LOCAL_SERVER_ID;
use codebot_app_services::AppServices;
use codebot_bridge::protocol::RpcError;
use serde_json::{Value, json};

/// `OWNER_TRANSFER_CAPABILITY`.
pub const OWNER_TRANSFER_CAPABILITY: &str = "owner-transfer-v1";

/// The request channels this module answers.
pub const REQUESTS: &[&str] = &[
    "servers:list",
    "servers:list-problem",
    "servers:select",
    "servers:reorder",
    "servers:set-muted",
    "servers:set-hidden",
    "servers:set-usage-handoff",
    "servers:set-notification-level",
    "servers:join",
    "servers:preview-invite",
    "servers:login",
    "servers:retry-connection",
    "servers:remove",
    "servers:get-presence",
    "servers:get-presence-for",
    "servers:refresh-identity",
    "servers:list-members",
    "servers:list-people",
    "servers:update-member",
    "servers:remove-member",
    "servers:list-invites",
    "servers:revoke-invite",
    "servers:create-invite",
    "servers:get-owner-transfer",
    "servers:start-owner-transfer",
    "servers:cancel-owner-transfer",
    "servers:set-typing",
    "servers:list-direct-threads",
    "servers:read-direct-conversation",
    "servers:read-direct-conversation-page",
    "servers:send-direct-message",
    "servers:mark-direct-read",
    "servers:set-direct-typing",
];

/// The scoped channels that route another server themselves.
pub const REMOTE: &[&str] = &[
    "servers:update-member",
    "servers:remove-member",
    "servers:revoke-invite",
    "servers:create-invite",
    "servers:get-owner-transfer",
    "servers:start-owner-transfer",
    "servers:cancel-owner-transfer",
];

/// `servers:event` (`ServerSummary[]`, app windows).
pub const EVENT: &str = "servers:event";
/// `servers:presence` (`{ serverId, snapshot }`, app windows).
pub const PRESENCE_EVENT: &str = "servers:presence";
/// `servers:direct-message` (`{ serverId, event }`, main window).
pub const DIRECT_MESSAGE_EVENT: &str = "servers:direct-message";
/// `servers:direct-typing` (`{ serverId, event }`, main window).
pub const DIRECT_TYPING_EVENT: &str = "servers:direct-typing";

/// `withLocalHostSummary(servers, status)`: the local entry with the host's name, logo, appearance, address and state.
pub fn with_local_host_summary(servers: Vec<Value>, status: &Value) -> Vec<Value> {
    servers
        .into_iter()
        .map(|server| {
            if server.get("id").and_then(Value::as_str) != Some(LOCAL_SERVER_ID) {
                return server;
            }
            let mut record = server.as_object().cloned().unwrap_or_default();
            let field = |name: &str| status.get(name).cloned();
            let name = status.get("serverName").filter(|name| !name.is_null()).cloned().unwrap_or_else(|| json!("Local"));
            let state = if status.get("phase").and_then(Value::as_str) == Some("error") { "error" } else { "online" };
            let role = if status.get("configured").is_some_and(js_truthy) { json!("owner") } else { Value::Null };
            let fields: [(&str, Option<Value>); 7] = [
                ("name", Some(name)),
                ("logoUrl", field("logoUrl")),
                ("appearance", field("appearance")),
                ("apiUrl", field("apiUrl")),
                ("remoteDesktopAvailable", field("remoteDesktopReady")),
                ("state", Some(json!(state))),
                ("role", Some(role)),
            ];
            for (key, value) in fields {
                match value {
                    Some(value) => js::set_key(&mut record, key, value),
                    // `undefined` of the spread: the key stays, without a value the renderer can see.
                    None => {
                        record.shift_remove(key);
                    }
                }
            }
            Value::Object(record)
        })
        .collect()
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

/// The local host's status (`host.getStatus()`).
pub async fn host_status(manager: &RemoteServerManager) -> Value {
    ports::local_host_status(manager.services(), manager.user_data()).await
}

async fn summaries(manager: &RemoteServerManager, servers: Vec<Value>) -> Value {
    Value::Array(with_local_host_summary(servers, &host_status(manager).await))
}

/// The owner transfer channels: `ownerTransferHost(serverId)`.
fn owner_transfer_host(manager: &RemoteServerManager, server_id: &str) -> Outcome<String> {
    if server_id == LOCAL_SERVER_ID || !manager.supports_capability(server_id, OWNER_TRANSFER_CAPABILITY) {
        return Err(Failure::text("error.team.ownerTransferUnsupported"));
    }
    Ok(server_id.to_string())
}

/// Answers a request channel of [`REQUESTS`].
pub async fn handle(manager: &RemoteServerManager, method: &str, params: &Value) -> Result<Value, RpcError> {
    answer(manager, method, params).await.map_err(Failure::into_rpc)
}

async fn answer(manager: &RemoteServerManager, method: &str, params: &Value) -> Outcome<Value> {
    let services: &AppServices = manager.services();
    let local = || manager.active_server_id() == LOCAL_SERVER_ID;
    match method {
        "servers:list" => Ok(summaries(manager, manager.list()).await),
        "servers:list-problem" => Ok(manager.list_problem()),
        "servers:select" => {
            let server_id = inputs::string_payload(params, "serverId", inputs::IDENTIFIER)?;
            let servers = manager.select(&server_id).await?;
            Ok(summaries(manager, servers).await)
        }
        "servers:reorder" => {
            let server_ids = inputs::reorder_servers(params)?;
            let servers = manager.reorder(&server_ids).await?;
            Ok(summaries(manager, servers).await)
        }
        "servers:set-muted" => {
            let (server_id, muted, duration_ms) = inputs::set_server_muted(params)?;
            let servers = manager.set_muted(&server_id, muted, duration_ms).await?;
            Ok(summaries(manager, servers).await)
        }
        "servers:set-hidden" => {
            let (server_id, hidden) = inputs::set_server_hidden(params)?;
            let servers = manager.set_hidden(&server_id, hidden).await?;
            Ok(summaries(manager, servers).await)
        }
        "servers:set-usage-handoff" => {
            let (server_id, on) = inputs::set_server_usage_handoff(params)?;
            let servers = manager.set_usage_handoff(&server_id, on).await?;
            Ok(summaries(manager, servers).await)
        }
        "servers:set-notification-level" => {
            let (server_id, level) = inputs::set_server_notification_level(params)?;
            let servers = manager.set_notification_level(&server_id, &level).await?;
            Ok(summaries(manager, servers).await)
        }
        "servers:join" => {
            let invite_url = inputs::join_server(params)?;
            manager.join(&invite_url).await
        }
        "servers:preview-invite" => {
            let invite_url = inputs::join_server(params)?;
            manager.preview_invite(&invite_url).await
        }
        "servers:login" => {
            let server_id = inputs::login_server(params)?;
            manager.login(&server_id).await
        }
        "servers:retry-connection" => {
            let server_id = inputs::string_payload(params, "serverId", inputs::IDENTIFIER)?;
            match manager.local_servers().start_stopped(server_id.clone()).await? {
                Some(started) if js_truthy(&started) => Ok(started),
                _ => manager.retry_connection(&server_id).await,
            }
        }
        "servers:remove" => {
            let server_id = inputs::string_payload(params, "serverId", inputs::IDENTIFIER)?;
            manager.remove(&server_id).await?;
            Ok(Value::Null)
        }
        "servers:get-presence" => {
            if local() {
                Ok(services.host().get_presence().await?)
            } else {
                Ok(manager.get_presence(None))
            }
        }
        "servers:get-presence-for" => {
            let server_id = inputs::string_payload(params, "serverId", inputs::IDENTIFIER)?;
            if server_id == LOCAL_SERVER_ID {
                Ok(services.host().get_presence().await?)
            } else {
                manager.get_presence_for(&server_id).await
            }
        }
        "servers:refresh-identity" => {
            let server_id = inputs::string_payload(params, "serverId", inputs::IDENTIFIER)?;
            manager.refresh_identity(&server_id).await
        }
        "servers:list-members" => {
            let server_id = inputs::string_payload(params, "serverId", inputs::IDENTIFIER)?;
            manager.list_members(&server_id).await
        }
        "servers:list-people" => {
            let server_id = inputs::string_payload(params, "serverId", inputs::IDENTIFIER)?;
            manager.list_people(&server_id).await
        }
        "servers:update-member" => {
            let (server_id, update) = inputs::agent_request(params, inputs::update_team_member)?;
            manager.update_member(&server_id, &update).await
        }
        "servers:remove-member" => {
            let (server_id, member_id) =
                inputs::agent_request(params, |payload| inputs::string_payload(payload, "memberId", inputs::IDENTIFIER))?;
            manager.remove_member(&server_id, &member_id).await?;
            Ok(Value::Null)
        }
        "servers:list-invites" => {
            let server_id = inputs::string_payload(params, "serverId", inputs::IDENTIFIER)?;
            manager.list_invites(&server_id).await
        }
        "servers:revoke-invite" => {
            let (server_id, invite_id) =
                inputs::agent_request(params, |payload| inputs::string_payload(payload, "inviteId", inputs::IDENTIFIER))?;
            manager.revoke_invite(&server_id, &invite_id).await?;
            Ok(Value::Null)
        }
        "servers:create-invite" => {
            let (server_id, invite) = inputs::agent_request(params, inputs::create_team_invite)?;
            manager.create_invite(&server_id, invite.to_value()).await
        }
        "servers:get-owner-transfer" => {
            let server_id = inputs::agent_scope(params)?;
            let host_id = owner_transfer_host(manager, &server_id)?;
            Ok(services.account().pending_owner_transfer(&host_id).await?)
        }
        "servers:start-owner-transfer" => {
            let (server_id, email) =
                inputs::agent_request(params, |payload| inputs::string_payload(payload, "email", inputs::EMAIL))?;
            let host_id = owner_transfer_host(manager, &server_id)?;
            Ok(services.account().start_owner_transfer(&host_id, &email).await?)
        }
        "servers:cancel-owner-transfer" => {
            let server_id = inputs::agent_scope(params)?;
            let host_id = owner_transfer_host(manager, &server_id)?;
            services.account().cancel_owner_transfer(&host_id).await?;
            Ok(Value::Null)
        }
        "servers:set-typing" => {
            let parsed = inputs::set_team_typing(params)?;
            if local() {
                services.host().set_typing(parsed).await?;
            } else {
                let typing = parsed.get("typing").and_then(Value::as_bool).unwrap_or(false);
                manager.set_typing(parsed.get("agentId").and_then(Value::as_str), typing);
            }
            Ok(Value::Null)
        }
        "servers:list-direct-threads" => {
            if local() {
                Ok(services.host().list_direct_threads().await?)
            } else {
                manager.list_direct_threads().await
            }
        }
        "servers:read-direct-conversation" => {
            let member_id = inputs::string_payload(params, "memberId", inputs::IDENTIFIER)?;
            if local() {
                Ok(services.host().read_direct_conversation(&member_id).await?)
            } else {
                manager.read_direct_conversation(&member_id).await
            }
        }
        "servers:read-direct-conversation-page" => {
            let (member_id, anchor, limit) = inputs::read_direct_conversation_page(params)?;
            if local() {
                Ok(services.host().read_direct_conversation_page(&member_id, anchor, limit).await?)
            } else {
                manager.read_direct_conversation_page(&member_id, &anchor, i64::from(limit)).await
            }
        }
        "servers:send-direct-message" => {
            let parsed = inputs::send_direct_message(params)?;
            if local() {
                Ok(services.host().send_direct_message(parsed).await?)
            } else {
                manager.send_direct_message(parsed).await
            }
        }
        "servers:mark-direct-read" => {
            let parsed = inputs::mark_direct_read(params)?;
            if local() {
                Ok(services.host().mark_direct_read(parsed).await?)
            } else {
                let member_id = parsed.get("memberId").and_then(Value::as_str).unwrap_or_default().to_string();
                let through = parsed.get("throughSequence").cloned().unwrap_or(Value::Null);
                manager.mark_direct_read(&member_id, through).await
            }
        }
        "servers:set-direct-typing" => {
            let parsed = inputs::direct_typing(params)?;
            if local() {
                services.host().set_direct_typing(parsed).await?;
            } else {
                let member_id = parsed.get("memberId").and_then(Value::as_str).unwrap_or_default();
                let typing = parsed.get("typing").and_then(Value::as_bool).unwrap_or(false);
                manager.set_direct_typing(member_id, typing);
            }
            Ok(Value::Null)
        }
        _ => Err(Failure::plain(format!("Unknown channel: {method}"))),
    }
}

/// `{ serverId, snapshot }` of `servers:presence`.
pub fn presence_payload(server_id: &str, snapshot: Value) -> Value {
    json!({ "serverId": server_id, "snapshot": snapshot })
}

/// `{ serverId, event }` of `servers:direct-message` and `servers:direct-typing`.
pub fn direct_payload(server_id: &str, event: Value) -> Value {
    json!({ "serverId": server_id, "event": event })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_local_entry_takes_the_host_status() {
        let servers = vec![
            json!({"id": "local", "name": "Local", "kind": "local", "state": "online", "apiUrl": null,
                "remoteDesktopAvailable": false, "logoUrl": null, "role": null, "active": true,
                "compatibility": null, "issue": null}),
            json!({"id": "s1", "name": "S"}),
        ];
        let status = json!({"serverName": null, "logoUrl": null, "appearance": null, "apiUrl": "http://127.0.0.1:1",
            "remoteDesktopReady": true, "phase": "error", "configured": true});
        let out = with_local_host_summary(servers, &status);
        assert_eq!(
            out[0],
            json!({"id": "local", "name": "Local", "kind": "local", "state": "error", "apiUrl": "http://127.0.0.1:1",
                "remoteDesktopAvailable": true, "logoUrl": null, "role": "owner", "active": true,
                "compatibility": null, "issue": null, "appearance": null})
        );
        assert_eq!(out[1], json!({"id": "s1", "name": "S"}));
        let keys: Vec<&String> = out[0].as_object().map(|record| record.keys().collect()).unwrap_or_default();
        assert_eq!(keys.last().map(|key| key.as_str()), Some("appearance"));
    }

    #[test]
    fn the_channel_lists_match() {
        assert_eq!(REQUESTS.len(), 33);
        assert!(REMOTE.iter().all(|channel| REQUESTS.contains(channel)));
        assert!(!REQUESTS.contains(&"servers:take-pending-invite"));
    }
}
