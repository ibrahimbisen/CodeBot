//! The `messaging` channels of src/main/ipc/messaging-handlers.ts (Slack, Discord, Telegram, direct mode and the
//! `host-*` channels of a server's connections), and the main-only `messaging:app.completeInstall` of the deep links.
//! The WhatsApp channels are in `whatsapp/`.
use codebot_bridge::server::{Call, Registry};
use codebot_messaging::direct::{DirectProbe, DirectTokens};
use codebot_messaging::js::prefix_utf16;
use codebot_messaging::types::Platform;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::app::MessagingApp;
use crate::connect::RelayedPlatform;
use crate::error::{AppError, AppResult, ErrorKind};
use crate::flows::ConnectPage;
use crate::inputs::{
    DirectInput, HostConnectInput, OrchestratorInput, TelegramPlace, agent_request, parse_add_messaging_orchestrator_input,
    parse_add_telegram_orchestrator_input, parse_connect_telegram_chat_input, parse_host_add_messaging_orchestrator_input,
    parse_host_messaging_connect_input, parse_host_messaging_platform_input, parse_host_messaging_workspace_input,
    parse_host_set_messaging_enabled_input, parse_messaging_direct_input, parse_messaging_workspace_input,
    parse_set_discord_access_input, parse_set_messaging_enabled_input,
};
use crate::remote::{
    decode_discord_access, decode_discord_roles, decode_empty, decode_host_overview, decode_orchestrator, decode_page,
    routes,
};
use crate::texts;

/// The main-only method of the deep links `slack-workspace` and `discord-guild` (the shell calls it).
pub const COMPLETE_INSTALL: &str = "messaging:app.completeInstall";

/// The main-only methods for a person on another computer (`connectors-v1`), with the envelope of the `host-*` channels:
/// the page of a sign-in opens on that computer, and its grant comes back from there.
pub const CONNECT_PAGE: &str = "messaging:app.connectPage";
pub const RECONNECT_PAGE: &str = "messaging:app.reconnectPage";
pub const COMPLETE_PAGE: &str = "messaging:app.completePage";
pub const FOR_ANOTHER_COMPUTER: [&str; 3] = [CONNECT_PAGE, RECONNECT_PAGE, COMPLETE_PAGE];

/// The 33 renderer channels of this file.
pub const METHODS: &[&str] = &[
    "messaging:get-slack-overview",
    "messaging:connect-slack-workspace",
    "messaging:disconnect-slack-workspace",
    "messaging:reconnect-slack-workspace",
    "messaging:set-slack-enabled",
    "messaging:add-slack-orchestrator",
    "messaging:get-discord-overview",
    "messaging:connect-discord-guild",
    "messaging:disconnect-discord-guild",
    "messaging:reconnect-discord-guild",
    "messaging:set-discord-enabled",
    "messaging:add-discord-orchestrator",
    "messaging:get-discord-access",
    "messaging:list-discord-roles",
    "messaging:set-discord-access",
    "messaging:get-telegram-overview",
    "messaging:connect-telegram-chat",
    "messaging:disconnect-telegram-chat",
    "messaging:reconnect-telegram-chat",
    "messaging:set-telegram-enabled",
    "messaging:add-telegram-orchestrator",
    "messaging:get-direct-mode",
    "messaging:probe-direct",
    "messaging:connect-direct",
    "messaging:host-overview",
    "messaging:host-connect",
    "messaging:host-disconnect",
    "messaging:host-reconnect",
    "messaging:host-set-enabled",
    "messaging:host-add-orchestrator",
    "messaging:host-get-discord-access",
    "messaging:host-list-discord-roles",
    "messaging:host-set-discord-access",
];

/// The scoped channels of this file: each routes another server itself.
pub const REMOTE: &[&str] = &[
    "messaging:host-overview",
    "messaging:host-connect",
    "messaging:host-disconnect",
    "messaging:host-reconnect",
    "messaging:host-set-enabled",
    "messaging:host-add-orchestrator",
    "messaging:host-get-discord-access",
    "messaging:host-list-discord-roles",
    "messaging:host-set-discord-access",
];

/// `LOCAL_SERVER_ID`.
const LOCAL: &str = "local";

fn null<T>(result: AppResult<T>) -> AppResult<Value> {
    result.map(|_| Value::Null)
}

/// `MESSAGING_LIMITS.name`, `.scope`, `.scopes`, `MESSAGING_DIRECT_LIMITS.placeId`, `.places` and `.message`.
const NAME_LIMIT: usize = 256;
const SCOPE_LIMIT: usize = 64;
const SCOPES_LIMIT: usize = 32;
const PLACE_ID_LIMIT: usize = 64;
const PLACES_LIMIT: usize = 10_000;
const MESSAGE_LIMIT: usize = 1_000;

/// `clip`.
fn clip(text: &str, limit: usize) -> String {
    prefix_utf16(text, limit)
}

fn scopes(list: &[String]) -> Vec<String> {
    list.iter().take(SCOPES_LIMIT).map(|scope| clip(scope, SCOPE_LIMIT)).collect()
}

/// `directFailure`: the failure of a direct-mode call, by its kind.
pub(crate) fn direct_failure(error: &AppError) -> Value {
    let code = match &error.kind {
        ErrorKind::Direct(code) => serde_json::to_value(code).unwrap_or_else(|_| json!("failed")),
        ErrorKind::PlaceRequired => json!("place_required"),
        ErrorKind::DirectUnavailable => json!("unavailable"),
        ErrorKind::Failed | ErrorKind::Invalid => json!("failed"),
    };
    json!({ "ok": false, "code": code, "message": clip(&error.message, MESSAGE_LIMIT) })
}

fn place_view(id: &str, name: &str, kind: &str) -> Value {
    json!({ "id": id, "name": clip(name, NAME_LIMIT), "kind": clip(kind, SCOPE_LIMIT) })
}

fn place_id_fits(id: &str) -> bool {
    !id.is_empty() && codebot_messaging::js::utf16_len(id) <= PLACE_ID_LIMIT
}

/// `directProbeView`: no app id, every text within the IPC limits.
pub(crate) fn direct_probe_view(probe: &DirectProbe) -> Value {
    let places: Vec<Value> = probe
        .places
        .iter()
        .filter(|place| place_id_fits(&place.id))
        .take(PLACES_LIMIT)
        .map(|place| place_view(&place.id, &place.name, &place.kind))
        .collect();
    let place = probe
        .place
        .as_ref()
        .filter(|place| place_id_fits(&place.id))
        .map_or(Value::Null, |place| place_view(&place.id, &place.name, &place.kind));
    json!({
        "botUserId": clip(&probe.bot_user_id, NAME_LIMIT),
        "botName": clip(&probe.bot_name, NAME_LIMIT),
        "places": places,
        "place": place,
        "missingScopes": scopes(&probe.missing_scopes),
    })
}

/// `tokens(input)`: the app token only when there is one.
fn tokens(input: &DirectInput) -> DirectTokens {
    DirectTokens {
        bot_token: input.bot_token.clone(),
        app_token: input.app_token.clone().filter(|token| !token.is_empty()),
    }
}

/// `probeDirect` of messaging-direct-results.ts.
async fn probe_direct(app: &MessagingApp, input: &DirectInput) -> Value {
    match app.probe_direct(input.platform, &tokens(input), input.place.as_deref()).await {
        Ok(probe) => json!({ "ok": true, "probe": direct_probe_view(&probe) }),
        Err(error) => direct_failure(&error),
    }
}

/// `connectDirect` of messaging-direct-results.ts.
async fn connect_direct(app: &MessagingApp, input: &DirectInput) -> Value {
    match app.connect_direct(input.platform, &tokens(input), input.place.as_deref()).await {
        Ok(connected) => {
            let missing: Vec<String> = connected["missingScopes"]
                .as_array()
                .map(|list| list.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            json!({
                "ok": true,
                "workspaceId": connected["workspaceId"],
                "workspaceName": clip(connected["workspaceName"].as_str().unwrap_or_default(), NAME_LIMIT),
                "missingScopes": scopes(&missing),
            })
        }
        Err(error) => direct_failure(&error),
    }
}

/// `overview(platform)` of the handlers.
fn overview(app: &MessagingApp, platform: Platform) -> Value {
    app.overview(platform)
}

/// The decoded `{ platform, nonce, grant }` of a deep link.
fn parse_install(params: &Value) -> AppResult<(RelayedPlatform, String, String)> {
    let invalid = || AppError::invalid(crate::texts::INVALID_REQUEST);
    let record = params.as_object().ok_or_else(invalid)?;
    let platform =
        record.get("platform").and_then(Value::as_str).and_then(RelayedPlatform::parse).ok_or_else(invalid)?;
    let text = |field: &str| record.get(field).and_then(Value::as_str).map(str::to_owned).ok_or_else(invalid);
    Ok((platform, text("nonce")?, text("grant")?))
}

/// Registers the channels of this file and the deep link method. Each call runs in its own task, so a dropped call
/// does not stop a flow halfway (`Effect.uninterruptible` of the TypeScript flows).
pub fn register(registry: &mut Registry, app: &Arc<MessagingApp>) {
    for &method in METHODS.iter().chain(std::iter::once(&COMPLETE_INSTALL)).chain(&FOR_ANOTHER_COMPUTER) {
        let app = Arc::clone(app);
        registry.register(method, move |call: Call| {
            let app = Arc::clone(&app);
            async move {
                let Call { method, params, .. } = call;
                match tokio::spawn(async move { dispatch(app, &method, params).await }).await {
                    Ok(result) => result.map_err(AppError::into_rpc),
                    Err(_) => Err(AppError::new(texts::ACTION_FAILED).into_rpc()),
                }
            }
        });
    }
}

/// One call of a channel of this file (the handler of src/main/ipc/messaging-handlers.ts).
pub(crate) async fn dispatch(app: Arc<MessagingApp>, method: &str, params: Value) -> AppResult<Value> {
    let (slack, discord, telegram) = (Platform::Slack, Platform::Discord, Platform::Telegram);
    match method {
        "messaging:get-slack-overview" => Ok(overview(&app, slack)),
        "messaging:get-discord-overview" => Ok(overview(&app, discord)),
        "messaging:get-telegram-overview" => Ok(overview(&app, telegram)),

        "messaging:connect-slack-workspace" => null(app.connect_slack_workspace(true).await),
        "messaging:connect-discord-guild" => null(app.connect_discord_guild(true).await),
        "messaging:connect-telegram-chat" => {
            let place = parse_connect_telegram_chat_input(&params)?;
            null(app.connect_telegram_chat(place, true).await)
        }

        "messaging:disconnect-slack-workspace" => {
            null(app.disconnect_slack_workspace(&parse_messaging_workspace_input(&params)?).await)
        }
        "messaging:disconnect-discord-guild" => {
            null(app.disconnect_discord_guild(&parse_messaging_workspace_input(&params)?).await)
        }
        "messaging:disconnect-telegram-chat" => {
            null(app.disconnect_telegram_chat(&parse_messaging_workspace_input(&params)?).await)
        }

        "messaging:reconnect-slack-workspace" => reconnect(&app, slack, &params).await,
        "messaging:reconnect-discord-guild" => reconnect(&app, discord, &params).await,
        "messaging:reconnect-telegram-chat" => reconnect(&app, telegram, &params).await,

        "messaging:set-slack-enabled" => set_enabled(&app, slack, &params).await,
        "messaging:set-discord-enabled" => set_enabled(&app, discord, &params).await,
        "messaging:set-telegram-enabled" => set_enabled(&app, telegram, &params).await,

        "messaging:add-slack-orchestrator" | "messaging:add-discord-orchestrator" => {
            let platform = if method == "messaging:add-slack-orchestrator" { slack } else { discord };
            let (workspace_id, input) = parse_add_messaging_orchestrator_input(&params)?;
            app.add_orchestrator(platform, &workspace_id, &input).await
        }
        "messaging:add-telegram-orchestrator" => {
            let input = parse_add_telegram_orchestrator_input(&params)?;
            app.add_shared_orchestrator(telegram, &input).await
        }

        "messaging:get-discord-access" => app.discord_access(&parse_messaging_workspace_input(&params)?),
        "messaging:list-discord-roles" => app.list_discord_roles(&parse_messaging_workspace_input(&params)?).await,
        "messaging:set-discord-access" => {
            let (workspace_id, roles) = parse_set_discord_access_input(&params)?;
            app.set_discord_access(&workspace_id, &roles)
        }

        "messaging:get-direct-mode" => Ok(json!({ "available": app.direct_mode_available() })),
        "messaging:probe-direct" => Ok(probe_direct(&app, &parse_messaging_direct_input(&params)?).await),
        "messaging:connect-direct" => Ok(connect_direct(&app, &parse_messaging_direct_input(&params)?).await),

        COMPLETE_INSTALL => {
            let (platform, nonce, grant) = parse_install(&params)?;
            let accepted = app.complete_install(platform, &nonce, &grant).await?;
            Ok(json!({ "accepted": accepted }))
        }

        CONNECT_PAGE => {
            let (_, input) = agent_request(&params, parse_host_messaging_connect_input)?;
            Ok(connect(&app, input, false).await?.to_value())
        }
        RECONNECT_PAGE => {
            let (_, (platform, workspace_id)) = agent_request(&params, parse_host_messaging_workspace_input)?;
            let page = app.reconnect(platform, &workspace_id, false).await?;
            Ok(page.unwrap_or_else(|| json!({ "url": null, "nonce": null })))
        }
        COMPLETE_PAGE => {
            let (_, (platform, nonce, grant)) = agent_request(&params, parse_install)?;
            let accepted = match platform {
                RelayedPlatform::Slack => app.complete_slack_workspace(&nonce, &grant).await?,
                RelayedPlatform::Discord => app.complete_discord_guild(&nonce, &grant).await?,
            };
            Ok(json!({ "accepted": accepted }))
        }

        _ => host(&app, method, &params).await,
    }
}

async fn connect(app: &MessagingApp, input: HostConnectInput, opens_page: bool) -> AppResult<ConnectPage> {
    match input.platform {
        Platform::Slack => app.connect_slack_workspace(opens_page).await,
        Platform::Discord => app.connect_discord_guild(opens_page).await,
        _ => app.connect_telegram_chat(input.place.unwrap_or(TelegramPlace::Group), opens_page).await,
    }
}

async fn reconnect(app: &MessagingApp, platform: Platform, params: &Value) -> AppResult<Value> {
    let workspace_id = parse_messaging_workspace_input(params)?;
    null(app.reconnect(platform, &workspace_id, true).await)
}

async fn set_enabled(app: &MessagingApp, platform: Platform, params: &Value) -> AppResult<Value> {
    let input = parse_set_messaging_enabled_input(params)?;
    null(app.set_enabled(platform, &input.workspace_id, input.enabled).await)
}

/// The `host-*` channels (`scopedHandler`): the server of the call first, then its payload; `local` is this app, any
/// other server a joined one.
async fn host(app: &MessagingApp, method: &str, params: &Value) -> AppResult<Value> {
    match method {
        "messaging:host-overview" => {
            let (server, platform) = agent_request(params, parse_host_messaging_platform_input)?;
            if server == LOCAL {
                return Ok(overview(app, platform));
            }
            let body = json!({ "platform": platform.as_str() });
            app.remote_post(&server, routes::OVERVIEW, decode_host_overview, body).await
        }
        "messaging:host-connect" => {
            let (server, input) = agent_request(params, parse_host_messaging_connect_input)?;
            if server == LOCAL {
                return null(connect(app, input, true).await);
            }
            let place = input.place.map_or(Value::Null, |place| json!(place.as_str()));
            let body = json!({ "platform": input.platform.as_str(), "place": place });
            let page = app.remote_post(&server, routes::CONNECT, decode_page, body).await?;
            null(app.open_remote_page(&server, input.platform, &page).await)
        }
        "messaging:host-disconnect" => {
            let (server, (platform, workspace_id)) = agent_request(params, parse_host_messaging_workspace_input)?;
            if server == LOCAL {
                return null(match platform {
                    Platform::Slack => app.disconnect_slack_workspace(&workspace_id).await,
                    Platform::Discord => app.disconnect_discord_guild(&workspace_id).await,
                    _ => app.disconnect_telegram_chat(&workspace_id).await,
                });
            }
            let body = json!({ "platform": platform.as_str(), "workspaceId": workspace_id });
            null(app.remote_post(&server, routes::DISCONNECT, decode_empty, body).await)
        }
        "messaging:host-reconnect" => {
            let (server, (platform, workspace_id)) = agent_request(params, parse_host_messaging_workspace_input)?;
            if server == LOCAL {
                return null(app.reconnect(platform, &workspace_id, true).await);
            }
            let body = json!({ "platform": platform.as_str(), "workspaceId": workspace_id });
            let page = app.remote_post(&server, routes::RECONNECT, decode_page, body).await?;
            null(app.open_remote_page(&server, platform, &page).await)
        }
        "messaging:host-set-enabled" => {
            let (server, (platform, input)) = agent_request(params, parse_host_set_messaging_enabled_input)?;
            if server == LOCAL {
                return null(app.set_enabled(platform, &input.workspace_id, input.enabled).await);
            }
            let body = json!({
                "platform": platform.as_str(),
                "workspaceId": input.workspace_id,
                "enabled": input.enabled,
            });
            null(app.remote_post(&server, routes::ENABLED, decode_empty, body).await)
        }
        "messaging:host-add-orchestrator" => {
            let (server, (platform, workspace_id)) = agent_request(params, parse_host_add_messaging_orchestrator_input)?;
            if server == LOCAL {
                // As the TypeScript: Telegram, or no workspace, adds the shared Telegram orchestrator.
                return match workspace_id {
                    Some(workspace_id) if platform != Platform::Telegram => {
                        app.add_orchestrator(platform, &workspace_id, &OrchestratorInput::default()).await
                    }
                    _ => app.add_shared_orchestrator(Platform::Telegram, &OrchestratorInput::default()).await,
                };
            }
            let body = json!({ "platform": platform.as_str(), "workspaceId": workspace_id });
            app.remote_post(&server, routes::ORCHESTRATOR, decode_orchestrator, body).await
        }
        "messaging:host-get-discord-access" => {
            let (server, workspace_id) = agent_request(params, parse_messaging_workspace_input)?;
            if server == LOCAL {
                return app.discord_access(&workspace_id);
            }
            let body = json!({ "workspaceId": workspace_id });
            app.remote_access(&server, routes::DISCORD_ACCESS, decode_discord_access, body).await
        }
        "messaging:host-list-discord-roles" => {
            let (server, workspace_id) = agent_request(params, parse_messaging_workspace_input)?;
            if server == LOCAL {
                return app.list_discord_roles(&workspace_id).await;
            }
            let body = json!({ "workspaceId": workspace_id });
            app.remote_access(&server, routes::DISCORD_ROLES, decode_discord_roles, body).await
        }
        "messaging:host-set-discord-access" => {
            let (server, (workspace_id, roles)) = agent_request(params, parse_set_discord_access_input)?;
            if server == LOCAL {
                return app.set_discord_access(&workspace_id, &roles);
            }
            let roles: Vec<Value> = roles.iter().map(|role| json!({ "id": role.id, "name": role.name })).collect();
            let body = json!({ "workspaceId": workspace_id, "allowedRoles": roles });
            app.remote_access(&server, routes::DISCORD_ACCESS_UPDATE, decode_discord_access, body).await
        }
        _ => Err(AppError::new(format!("{method} is not a messaging channel."))),
    }
}
