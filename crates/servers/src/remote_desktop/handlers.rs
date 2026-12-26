//! The `remoteDesktop` app channels (the `remoteDesktop` part of `src/main/ipc/team-handlers.ts`). The setup check
//! and the test go to the host of this computer for `local` (its remote screen gateway, SRV2's `HostService`) and to
//! the joined server otherwise (`RemoteServerManager.checkRemoteDesktopSetup` / `testRemoteDesktop`); the sessions are
//! the [`RemoteDesktopManager`]'s.
use super::manager::{RemoteDesktopManager, routes};
use crate::LOCAL_SERVER_ID;
use crate::error::{Failure, Outcome};
use crate::host_borrow::contract::IDENTIFIER_LIMIT;
use crate::host_borrow::handlers::{require_string, service_failure};
use crate::texts::text;
use codebot_app_services::{AppServices, RemoteRequestInit};
use codebot_bridge::protocol::RpcError;
use serde_json::{Value, json};

/// The request channels of the group, in the order of the contract.
pub const REQUESTS: [&str; 9] = [
    "remote-desktop:check-setup",
    "remote-desktop:open-setup",
    "remote-desktop:test",
    "remote-desktop:list",
    "remote-desktop:connect",
    "remote-desktop:select-display",
    "remote-desktop:disconnect",
    "remote-desktop:get-locked-access",
    "remote-desktop:set-locked-access",
];

/// The event of the group: the session list, to the main window only (`forwardRemoteDesktopSessions`).
pub const EVENT: &str = "remote-desktop:event";

/// `REMOTE_DESKTOP_SETUP_CAPABILITY`.
pub const REMOTE_DESKTOP_SETUP_CAPABILITY: &str = "remote-desktop-setup";

fn refuse<T>(message: &str) -> Outcome<T> {
    Err(Failure::plain(message))
}

/// `parseRemoteDesktopSetupAction`.
pub fn parse_setup_action(value: &Value) -> Outcome<&str> {
    match value.as_str() {
        Some(action @ ("screen-recording" | "accessibility" | "reveal")) => Ok(action),
        _ => refuse("Unknown remote desktop setup action."),
    }
}

/// `RemoteDesktopTestInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestInput {
    pub server_id: String,
    pub session_id: String,
    pub action: String,
}

/// `parseRemoteDesktopTest`.
pub fn parse_test(value: &Value) -> Outcome<TestInput> {
    let record = value.as_object();
    let action = record.and_then(|record| record.get("action")).and_then(Value::as_str);
    let (Some(record), Some(action @ ("start" | "status" | "stop"))) = (record, action) else {
        return refuse("Invalid remote desktop test action.");
    };
    Ok(TestInput {
        server_id: require_string(record.get("serverId"), "serverId", IDENTIFIER_LIMIT)?,
        session_id: require_string(record.get("sessionId"), "sessionId", IDENTIFIER_LIMIT)?,
        action: action.to_string(),
    })
}

/// `parseRemoteDesktopConnect`: the server id.
pub fn parse_connect(value: &Value) -> Outcome<String> {
    let Some(record) = value.as_object() else { return refuse("Remote control details are required.") };
    require_string(record.get("serverId"), "serverId", IDENTIFIER_LIMIT)
}

/// `parseRemoteDesktopDisplay`: the server id and the display id.
pub fn parse_display(value: &Value) -> Outcome<(String, String)> {
    let Some(record) = value.as_object() else { return refuse("Remote display details are required.") };
    Ok((
        require_string(record.get("serverId"), "serverId", IDENTIFIER_LIMIT)?,
        require_string(record.get("displayId"), "displayId", IDENTIFIER_LIMIT)?,
    ))
}

/// `RemoteServerManager.checkRemoteDesktopSetup(serverId)`.
async fn remote_setup(services: &AppServices, server_id: &str) -> Outcome<Value> {
    let servers = services.servers();
    if !servers.supports_capability(server_id, REMOTE_DESKTOP_SETUP_CAPABILITY).await {
        return Err(Failure::plain(text("error.remote.desktopSetupHostUpdate")));
    }
    let init = RemoteRequestInit::post(json!({}));
    servers.request_decoded(server_id, routes::SETUP, init, crate::decode::remote_desktop_setup).await.map_err(service_failure)
}

/// `RemoteServerManager.testRemoteDesktop(input)`.
async fn remote_test(services: &AppServices, input: &TestInput) -> Outcome<Value> {
    let servers = services.servers();
    if !servers.supports_capability(&input.server_id, REMOTE_DESKTOP_SETUP_CAPABILITY).await {
        return Err(Failure::plain(text("error.remote.desktopTestHostUpdate")));
    }
    let init = RemoteRequestInit::post(json!({ "sessionId": input.session_id, "action": input.action }));
    servers
        .request_decoded(&input.server_id, routes::TEST, init, crate::decode::remote_desktop_test)
        .await
        .map_err(service_failure)
}

/// "Allow access when this computer is locked" of a joined computer. The host answers only its owner. This computer's
/// own setting is in the `host` group.
async fn locked_access(services: &AppServices, server_id: &str, enabled: Option<bool>) -> Outcome<Value> {
    if server_id == LOCAL_SERVER_ID {
        return Err(Failure::plain(text("error.remote.lockedAccessUnsupported")));
    }
    let (route, body) = match enabled {
        Some(enabled) => (routes::LOCKED_ACCESS, json!({ "enabled": enabled })),
        None => (routes::LOCKED_ACCESS_STATUS, json!({})),
    };
    services
        .servers()
        .request_decoded(server_id, route, RemoteRequestInit::post(body), |value| Ok(value.clone()))
        .await
        .map_err(service_failure)
}

/// Answers a request channel of the group (`params`: the renderer's argument).
pub async fn handle(
    services: &AppServices,
    manager: &RemoteDesktopManager,
    channel: &str,
    params: &Value,
) -> Outcome<Value> {
    match channel {
        "remote-desktop:check-setup" => {
            let server_id = require_string(Some(params), "serverId", IDENTIFIER_LIMIT)?;
            if server_id == LOCAL_SERVER_ID {
                services.host().check_remote_desktop_setup().await.map_err(service_failure)
            } else {
                remote_setup(services, &server_id).await
            }
        }
        "remote-desktop:open-setup" => {
            let action = parse_setup_action(params)?;
            services.host().open_remote_desktop_setup(action).await.map_err(service_failure)?;
            Ok(Value::Null)
        }
        "remote-desktop:test" => {
            let input = parse_test(params)?;
            if input.server_id == LOCAL_SERVER_ID {
                services
                    .host()
                    .test_local_remote_desktop(&input.session_id, &input.action)
                    .await
                    .map_err(service_failure)
            } else {
                remote_test(services, &input).await
            }
        }
        "remote-desktop:list" => Ok(manager.list()),
        "remote-desktop:connect" => {
            let server_id = parse_connect(params)?;
            manager.connect(&server_id).await
        }
        "remote-desktop:select-display" => {
            let (server_id, display_id) = parse_display(params)?;
            manager.select_display(&server_id, &display_id).await?;
            Ok(Value::Null)
        }
        "remote-desktop:disconnect" => {
            let session_id = require_string(Some(params), "sessionId", IDENTIFIER_LIMIT)?;
            manager.disconnect(&session_id).await;
            Ok(Value::Null)
        }
        "remote-desktop:get-locked-access" => {
            let server_id = require_string(Some(params), "serverId", IDENTIFIER_LIMIT)?;
            locked_access(services, &server_id, None).await
        }
        "remote-desktop:set-locked-access" => {
            let server_id = require_string(params.get("serverId"), "serverId", IDENTIFIER_LIMIT)?;
            let Some(enabled) = params.get("enabled").and_then(Value::as_bool) else {
                return refuse("The locked computer setting is required.");
            };
            locked_access(services, &server_id, Some(enabled)).await
        }
        other => Err(Failure::plain(format!("No handler for {other}."))),
    }
}

/// [`handle`] with the channel error (`Error[ref:<reference>]: <text>` in the renderer).
pub async fn answer(
    services: &AppServices,
    manager: &RemoteDesktopManager,
    channel: &str,
    params: &Value,
) -> Result<Value, RpcError> {
    handle(services, manager, channel, params).await.map_err(Failure::into_rpc)
}
