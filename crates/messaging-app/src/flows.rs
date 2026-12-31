//! The flows of `MessagingService` (src/backend/messaging/messaging-service.ts) that the renderer starts: reconnect,
//! enable, the orchestrators, the Slack and Discord installs over the relay, Discord access, direct mode and the
//! relay deliveries. The Telegram flows are in `telegram.rs`.
use codebot_messaging::direct::{DirectProbe, DirectTokens};
use codebot_messaging::service::outcome::role_name;
use codebot_messaging::slack::web_api::SlackWebApi;
use codebot_messaging::store::{AllowedRole, ConnectionChanges, ConnectionRecord, StoreError};
use codebot_messaging::types::{AdapterError, ConnectionState, IngressAnswer, IngressDelivery, Platform};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::app::{DIRECT_MODE, MessagingApp, warn};
use crate::connect::RelayedPlatform;
use crate::credentials::Values;
use crate::error::{AppError, AppResult};
use crate::grant::{GrantError, decode_discord_guild, decode_slack_workspace};
use crate::inputs::{OrchestratorInput, Role, TelegramPlace};
use crate::orchestrator;
use crate::texts;

/// `MessagingConnectPage`: the page of an install, and the nonce of a relay install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectPage {
    pub url: String,
    pub nonce: Option<String>,
}

impl ConnectPage {
    pub fn to_value(&self) -> Value {
        json!({ "url": self.url, "nonce": self.nonce })
    }
}

/// `CONNECTORS_ROUTES.messagingComplete`: a joined server finishes an install that this host's page started.
pub const MESSAGING_COMPLETE_ROUTE: &str = "/v1/admin/connectors/messaging/complete";

pub(crate) fn store_error(error: StoreError) -> AppError {
    AppError::new(error.to_string())
}

pub(crate) fn grant_error(error: GrantError) -> AppError {
    AppError::new(error.0)
}

/// `{ agentId, sectionId }` of an orchestrator call.
fn orchestrator_result(agent_id: &str, section_id: Option<String>) -> Value {
    json!({ "agentId": agent_id, "sectionId": section_id })
}

impl MessagingApp {
    /// `reconnect`: a connection that lost its relay link or Discord token gets a new install page; any other starts
    /// again. The page, when there is one.
    pub(crate) async fn reconnect(
        &self,
        platform: Platform,
        workspace_id: &str,
        opens_page: bool,
    ) -> AppResult<Option<Value>> {
        let record = self.require_linked(platform, workspace_id)?;
        let direct = self.is_direct(&record.connection_id);
        if !direct && platform == Platform::Discord && record.last_error_code.as_deref() == Some("invalid_token") {
            return Ok(Some(self.connect_discord_guild(opens_page).await?.to_value()));
        }
        let not_linked = self
            .engine
            .live_snapshot(&record.connection_id)
            .is_some_and(|live| live.state == ConnectionState::NotLinked);
        if !direct && not_linked {
            let page = match platform {
                Platform::Slack => Some(self.connect_slack_workspace(opens_page).await?),
                Platform::Discord => Some(self.connect_discord_guild(opens_page).await?),
                Platform::Telegram => {
                    let place =
                        if workspace_id.starts_with('-') { TelegramPlace::Group } else { TelegramPlace::Direct };
                    Some(self.connect_telegram_chat(place, opens_page).await?)
                }
                Platform::Whatsapp => None,
            };
            if let Some(page) = page {
                return Ok(Some(page.to_value()));
            }
        }
        self.stop_connection(&record.connection_id).await;
        self.store.update_connection(
            &record.connection_id,
            ConnectionChanges { enabled: Some(true), last_error_code: Some(None), ..ConnectionChanges::default() },
        );
        if let Some(updated) = self.store.connection(&record.connection_id) {
            self.start_connection(updated).await;
        }
        self.reconnect_ingress();
        Ok(None)
    }

    /// `setEnabled`.
    pub(crate) async fn set_enabled(&self, platform: Platform, workspace_id: &str, enabled: bool) -> AppResult<()> {
        let record = self.require_linked(platform, workspace_id)?;
        self.stop_connection(&record.connection_id).await;
        self.store.update_connection(
            &record.connection_id,
            ConnectionChanges { enabled: Some(enabled), last_error_code: Some(None), ..ConnectionChanges::default() },
        );
        if enabled && let Some(updated) = self.store.connection(&record.connection_id) {
            self.start_connection(updated).await;
        }
        Ok(())
    }

    /// `addOrchestrator`: the connection's orchestrator, the one of the platform, or a new one in the Integrations
    /// section. WhatsApp shares one orchestrator for all its numbers.
    pub(crate) async fn add_orchestrator(
        &self,
        platform: Platform,
        workspace_id: &str,
        input: &OrchestratorInput,
    ) -> AppResult<Value> {
        if platform == Platform::Whatsapp {
            return self.add_shared_orchestrator(platform, input).await;
        }
        let record = self.require_connection(platform, workspace_id)?;
        if let Some(current) = self.orchestrator_for(&record).await? {
            self.share_orchestrator(platform, &current).await?;
            return Ok(orchestrator_result(&current, None));
        }
        let agent_id = self.create_orchestrator(platform, input).await?;
        self.share_orchestrator(platform, &agent_id).await?;
        let section_id = self.placed_in_integrations(&agent_id).await;
        Ok(orchestrator_result(&agent_id, section_id))
    }

    /// `#addSharedOrchestrator` (Telegram and WhatsApp): one orchestrator for every connection of the platform.
    pub(crate) async fn add_shared_orchestrator(
        &self,
        platform: Platform,
        input: &OrchestratorInput,
    ) -> AppResult<Value> {
        if !self.store.connections().iter().any(|record| record.platform == platform) {
            return Err(AppError::new(if platform == Platform::Telegram {
                texts::TELEGRAM_NOT_CONNECTED
            } else {
                texts::WHATSAPP_NOT_CONNECTED
            }));
        }
        if let Some(current) = self.platform_orchestrator(platform).await? {
            self.assign_shared_orchestrator(platform, &current);
            return Ok(orchestrator_result(&current, None));
        }
        let agent_id = self.create_orchestrator(platform, input).await?;
        self.assign_shared_orchestrator(platform, &agent_id);
        let section_id = self.placed_in_integrations(&agent_id).await;
        Ok(orchestrator_result(&agent_id, section_id))
    }

    /// The new agent with the platform's profile and memories.
    async fn create_orchestrator(&self, platform: Platform, input: &OrchestratorInput) -> AppResult<String> {
        let agent_id = self.bindings.create_agent_profile(orchestrator::profile_input(platform, input)).await?;
        for text in orchestrator::memories(platform) {
            self.bindings.create_memory(&agent_id, &text).await?;
        }
        Ok(agent_id)
    }

    /// `#placeInIntegrations`, whose failure is logged: the section id, or none.
    async fn placed_in_integrations(&self, agent_id: &str) -> Option<String> {
        match self.place_in_integrations(agent_id).await {
            Ok(section_id) => section_id,
            Err(error) => {
                warn(&error);
                None
            }
        }
    }

    /// `#shareOrchestrator`: the connections of the platform without an orchestrator get this one.
    async fn share_orchestrator(&self, platform: Platform, agent_id: &str) -> AppResult<()> {
        let agents = self.bindings.agent_ids().await?;
        for record in self.store.connections() {
            if record.platform != platform {
                continue;
            }
            let current = self
                .store
                .connection(&record.connection_id)
                .and_then(|record| record.orchestrator_agent_id)
                .filter(|id| agents.contains(id));
            if current.is_none() {
                self.store.update_connection(
                    &record.connection_id,
                    ConnectionChanges {
                        orchestrator_agent_id: Some(Some(agent_id.to_owned())),
                        ..ConnectionChanges::default()
                    },
                );
            }
        }
        Ok(())
    }

    /// `#assignSharedOrchestrator`: every connection of the platform gets this orchestrator.
    fn assign_shared_orchestrator(&self, platform: Platform, agent_id: &str) {
        for record in self.store.connections() {
            if record.platform == platform && record.orchestrator_agent_id.as_deref() != Some(agent_id) {
                self.store.update_connection(
                    &record.connection_id,
                    ConnectionChanges {
                        orchestrator_agent_id: Some(Some(agent_id.to_owned())),
                        ..ConnectionChanges::default()
                    },
                );
            }
        }
    }

    // Slack.

    /// `connectSlackWorkspace`: the Slack sign-in page of a new install (opened when `opens_page`).
    pub(crate) async fn connect_slack_workspace(&self, opens_page: bool) -> AppResult<ConnectPage> {
        self.start_install(RelayedPlatform::Slack, opens_page).await
    }

    /// `SlackConnect.start` / `DiscordConnect.start` with the app's `authorize` and `openExternal`.
    async fn start_install(&self, platform: RelayedPlatform, opens_page: bool) -> AppResult<ConnectPage> {
        let installs = match platform {
            RelayedPlatform::Slack => &self.slack_installs,
            RelayedPlatform::Discord => &self.discord_installs,
        };
        let (nonce, public_key) = installs.begin().map_err(grant_error)?;
        let (path, what, unavailable) = match platform {
            RelayedPlatform::Slack => ("/v2/slack/authorize", "Slack sign-in", texts::SLACK_RELAY_UNAVAILABLE),
            RelayedPlatform::Discord => ("/v2/discord/authorize", "Discord sign-in", texts::DISCORD_RELAY_UNAVAILABLE),
        };
        let Some(host_id) = self.bindings.host_id().await else {
            return Err(AppError::new(unavailable));
        };
        let body = json!({ "hostId": host_id, "hostNonce": nonce, "hostPublicKey": public_key });
        let url = self.bindings.authorize(path, &body, what).await?;
        if opens_page {
            self.bindings.open_link(&url).await?;
        }
        Ok(ConnectPage { url, nonce: Some(nonce) })
    }

    /// `completeSlackWorkspace`: the grant of an install this run started. False when no install waits for the nonce.
    pub async fn complete_slack_workspace(&self, nonce: &str, grant: &str) -> AppResult<bool> {
        let Some(opened) = self.slack_installs.complete(nonce, grant) else {
            return Ok(false);
        };
        let opened = decode_slack_workspace(&opened.map_err(grant_error)?).map_err(grant_error)?;
        let record =
            self.store.ensure_connection(Platform::Slack, &opened.workspace_id, &opened.workspace_name).map_err(store_error)?;
        self.stop_connection(&record.connection_id).await;
        let values = Values::from([
            ("botToken".to_owned(), opened.bot_token.clone()),
            ("botUserId".to_owned(), opened.bot_user_id.clone()),
            ("appId".to_owned(), opened.app_id.clone()),
            ("workspaceId".to_owned(), opened.workspace_id.clone()),
        ]);
        self.credentials.set(&record.connection_id, values).await?;
        let orchestrator = self.orchestrator_for(&record).await?;
        self.store.update_connection(
            &record.connection_id,
            ConnectionChanges {
                enabled: Some(true),
                workspace_name: Some(opened.workspace_name.clone()),
                bot_user_id: Some(Some(opened.bot_user_id.clone())),
                app_id: Some(Some(opened.app_id.clone())),
                last_error_code: Some(None),
                orchestrator_agent_id: Some(orchestrator),
            },
        );
        self.reconnect_ingress();
        if let Some(updated) = self.store.connection(&record.connection_id) {
            self.start_connection(updated).await;
        }
        Ok(true)
    }

    /// `disconnectSlackWorkspace`: stops the connection, revokes the bot token, forgets it and ends the relay link.
    /// The orchestrator goes when no other connection shares it.
    pub(crate) async fn disconnect_slack_workspace(&self, workspace_id: &str) -> AppResult<()> {
        let record = self.require_connection(Platform::Slack, workspace_id)?;
        if self.is_direct(&record.connection_id) {
            return self.disconnect_direct(&record).await;
        }
        let orphan = self.orphaned_orchestrator(&record).await?;
        self.stop_connection(&record.connection_id).await;
        let bot_token = self
            .credentials
            .get(&record.connection_id)
            .and_then(|values| values.get("botToken").cloned())
            .filter(|token| !token.is_empty());
        if let Some(bot_token) = bot_token {
            let api = SlackWebApi::new(&bot_token, Some(&self.host.origins().slack_api), Arc::new(|_| {}));
            if let Err(error) = api.call("auth.revoke", json!({}), None).await {
                warn(&adapter_error(&error));
            }
        }
        self.credentials.clear(&record.connection_id).await?;
        self.store.update_connection(
            &record.connection_id,
            ConnectionChanges { enabled: Some(false), last_error_code: Some(None), ..ConnectionChanges::default() },
        );
        if let Err(error) = self.unlink_relay("slack", workspace_id).await {
            warn(&error);
        }
        self.reconnect_ingress();
        if let Some(orphan) = orphan {
            self.delete_orchestrator(&orphan).await;
        }
        Ok(())
    }

    /// The account's unlink of a relay route (`unlinkSlackWorkspace`, `unlinkDiscordGuild`, `unlinkTelegramChat`);
    /// nothing without a host id.
    pub(crate) async fn unlink_relay(&self, what: &str, id: &str) -> AppResult<()> {
        let Some(host_id) = self.bindings.host_id().await else {
            return Ok(());
        };
        self.bindings.unlink(what, &host_id, id).await
    }

    // Discord.

    /// `discordAccess`: the roles that may ask the agents.
    pub(crate) fn discord_access(&self, guild_id: &str) -> AppResult<Value> {
        let record = self.require_connection(Platform::Discord, guild_id)?;
        Ok(json!({ "allowedRoles": self.store.allowed_roles(&record.connection_id) }))
    }

    /// `listDiscordRoles`: the roles of the server, from the running connection.
    pub(crate) async fn list_discord_roles(&self, guild_id: &str) -> AppResult<Value> {
        let record = self.require_connection(Platform::Discord, guild_id)?;
        let identified = self
            .engine
            .live_snapshot(&record.connection_id)
            .is_some_and(|live| live.identity.is_some());
        let adapter = if identified { self.engine.live_adapter(&record.connection_id) } else { None };
        let Some(adapter) = adapter else {
            return Err(AppError::new(texts::DISCORD_RELAY_UNAVAILABLE));
        };
        let roles = adapter.roles().await.map_err(|error| {
            AppError::new(match error {
                AdapterError::Discord { code, .. } if code == "invalid_request" => texts::DISCORD_ROLES_UNSUPPORTED,
                _ => texts::DISCORD_RELAY_UNAVAILABLE,
            })
        })?;
        let roles: Vec<Value> =
            roles.iter().map(|role| json!({ "id": role.id, "name": role_name(&role.name) })).collect();
        Ok(json!({ "roles": roles }))
    }

    /// `setDiscordAccess`.
    pub(crate) fn set_discord_access(&self, guild_id: &str, roles: &[Role]) -> AppResult<Value> {
        let record = self.require_connection(Platform::Discord, guild_id)?;
        let roles: Vec<AllowedRole> =
            roles.iter().map(|role| AllowedRole { id: role.id.clone(), name: role.name.clone() }).collect();
        self.store.replace_allowed_roles(&record.connection_id, &roles);
        Ok(json!({ "allowedRoles": self.store.allowed_roles(&record.connection_id) }))
    }

    /// `connectDiscordGuild`.
    pub(crate) async fn connect_discord_guild(&self, opens_page: bool) -> AppResult<ConnectPage> {
        self.start_install(RelayedPlatform::Discord, opens_page).await
    }

    /// `completeDiscordGuild`.
    pub async fn complete_discord_guild(&self, nonce: &str, grant: &str) -> AppResult<bool> {
        let Some(opened) = self.discord_installs.complete(nonce, grant) else {
            return Ok(false);
        };
        let opened = decode_discord_guild(&opened.map_err(grant_error)?).map_err(grant_error)?;
        let record =
            self.store.ensure_connection(Platform::Discord, &opened.guild_id, &opened.guild_name).map_err(store_error)?;
        self.stop_connection(&record.connection_id).await;
        let values = Values::from([
            ("guildId".to_owned(), opened.guild_id.clone()),
            ("guildName".to_owned(), opened.guild_name.clone()),
            ("appId".to_owned(), opened.app_id.clone()),
        ]);
        self.credentials.set(&record.connection_id, values).await?;
        let orchestrator = self.orchestrator_for(&record).await?;
        self.store.update_connection(
            &record.connection_id,
            ConnectionChanges {
                enabled: Some(true),
                workspace_name: Some(opened.guild_name.clone()),
                app_id: Some(Some(opened.app_id.clone())),
                last_error_code: Some(None),
                orchestrator_agent_id: Some(orchestrator),
                ..ConnectionChanges::default()
            },
        );
        if let Some(updated) = self.store.connection(&record.connection_id) {
            self.start_connection(updated).await;
        }
        self.reconnect_ingress();
        Ok(true)
    }

    /// `disconnectDiscordGuild`: the relay link ends first (its failure fails the disconnect), then the connection.
    pub(crate) async fn disconnect_discord_guild(&self, guild_id: &str) -> AppResult<()> {
        let record = self.require_connection(Platform::Discord, guild_id)?;
        if self.is_direct(&record.connection_id) {
            return self.disconnect_direct(&record).await;
        }
        let orphan = self.orphaned_orchestrator(&record).await?;
        self.unlink_relay("discord", guild_id).await?;
        self.stop_connection(&record.connection_id).await;
        self.credentials.clear(&record.connection_id).await?;
        self.store.update_connection(
            &record.connection_id,
            ConnectionChanges { enabled: Some(false), last_error_code: Some(None), ..ConnectionChanges::default() },
        );
        self.reconnect_ingress();
        if let Some(orphan) = orphan {
            self.delete_orchestrator(&orphan).await;
        }
        Ok(())
    }

    // The relay deliveries.

    /// `deliver`: a relay delivery for a workspace (Slack team, Discord guild, Telegram chat).
    pub async fn deliver(&self, workspace_id: &str, delivery: IngressDelivery, queued: bool) -> IngressAnswer {
        let platform = match &delivery {
            IngressDelivery::Telegram { .. } => {
                return match self.deliver_telegram(workspace_id, delivery, queued).await {
                    Ok(taken) => IngressAnswer::status(if taken { 200 } else { 503 }),
                    Err(error) => {
                        warn(&error);
                        IngressAnswer::status(503)
                    }
                };
            }
            IngressDelivery::Slack { .. } => Platform::Slack,
            IngressDelivery::Discord(_) => Platform::Discord,
        };
        let record = match self.store.try_connection_for_workspace(platform, workspace_id) {
            Ok(Some(record)) => record,
            Ok(None) => return IngressAnswer::status(404),
            Err(error) => {
                warn(&store_error(error));
                return IngressAnswer::status(503);
            }
        };
        self.engine.deliver(&record.connection_id, delivery, queued).await
    }

    // Installs.

    /// The deep links `slack-workspace` and `discord-guild` (`receiveMessagingInstall` of src/main/index.ts): an
    /// install of this run takes the grant; else the joined server whose page started it
    /// (`RelayedMessagingInstalls.forward`). True when one took it (the shell then shows the main window).
    pub async fn complete_install(&self, platform: RelayedPlatform, nonce: &str, grant: &str) -> AppResult<bool> {
        let accepted = match platform {
            RelayedPlatform::Slack => self.complete_slack_workspace(nonce, grant).await?,
            RelayedPlatform::Discord => self.complete_discord_guild(nonce, grant).await?,
        };
        let accepted = if accepted { true } else { self.forward_install(platform, nonce, grant).await? };
        if !accepted {
            tracing::warn!(
                platform = platform.as_str(),
                "An install link was not accepted: no install of this run waits for it, or the joined server refused it."
            );
        }
        Ok(accepted)
    }

    /// `RelayedMessagingInstalls.forward`.
    async fn forward_install(&self, platform: RelayedPlatform, nonce: &str, grant: &str) -> AppResult<bool> {
        let Some(server_id) = self.relayed.take(platform, nonce) else {
            return Ok(false);
        };
        let body = json!({ "platform": platform.as_str(), "nonce": nonce, "grant": grant });
        let answer = self
            .services()
            .servers()
            .request_decoded(
                &server_id,
                MESSAGING_COMPLETE_ROUTE,
                codebot_app_services::RemoteRequestInit::post(body),
                decode_install_answer,
            )
            .await
            .map_err(crate::bindings::service_error)?;
        Ok(answer.as_bool() == Some(true))
    }

    // Direct mode.

    /// `directModeAvailable`: the app runs the Rust core, so direct mode is there.
    pub(crate) fn direct_mode_available(&self) -> bool {
        true
    }

    /// `probeDirect`: what the platform says about the tokens.
    pub(crate) async fn probe_direct(
        &self,
        platform: Platform,
        tokens: &DirectTokens,
        place: Option<&str>,
    ) -> AppResult<DirectProbe> {
        self.direct().probe(platform, tokens, place).await.map_err(|error| AppError::direct(error.code, error.message))
    }

    /// `connectDirect`: the user's own bot. The tokens go to the system key store; the token file keeps only
    /// `mode: "direct"` and the ids.
    pub(crate) async fn connect_direct(
        &self,
        platform: Platform,
        tokens: &DirectTokens,
        place_id: Option<&str>,
    ) -> AppResult<Value> {
        let probe = self.probe_direct(platform, tokens, place_id).await?;
        let Some(place) = probe.place.clone() else {
            return Err(AppError::place_required(if platform == Platform::Discord {
                texts::DIRECT_PLACE_DISCORD
            } else {
                texts::DIRECT_PLACE_TELEGRAM
            }));
        };
        let place_name = codebot_messaging::js::prefix_utf16(&place.name, 256);
        let record = self.store.ensure_connection(platform, &place.id, &place_name).map_err(store_error)?;
        self.stop_connection(&record.connection_id).await;
        self.direct()
            .save(&record.connection_id, platform, tokens)
            .await
            .map_err(|error| AppError::direct(error.code, error.message))?;
        let name = if place_name.is_empty() { place.id.clone() } else { place_name };
        let mut values = Values::from([
            ("mode".to_owned(), DIRECT_MODE.to_owned()),
            ("connectionId".to_owned(), record.connection_id.clone()),
            ("appId".to_owned(), probe.app_id.clone()),
            ("botUserId".to_owned(), probe.bot_user_id.clone()),
        ]);
        match platform {
            Platform::Discord => {
                values.insert("guildId".into(), place.id.clone());
                values.insert("guildName".into(), name.clone());
            }
            Platform::Telegram => {
                values.insert("botId".into(), probe.bot_user_id.clone());
                values.insert("chatId".into(), place.id.clone());
                values.insert("chatTitle".into(), name.clone());
                values.insert("botUsername".into(), probe.bot_name.clone());
            }
            Platform::Slack => {
                values.insert("workspaceId".into(), place.id.clone());
            }
            Platform::Whatsapp => {}
        }
        self.credentials.set(&record.connection_id, values).await?;
        let orchestrator = self.orchestrator_for(&record).await?;
        self.store.update_connection(
            &record.connection_id,
            ConnectionChanges {
                enabled: Some(true),
                workspace_name: Some(name.clone()),
                bot_user_id: Some(Some(probe.bot_user_id.clone())),
                app_id: Some(Some(probe.app_id.clone())),
                last_error_code: Some(None),
                orchestrator_agent_id: Some(orchestrator),
            },
        );
        if let Some(updated) = self.store.connection(&record.connection_id) {
            self.start_connection(updated).await;
        }
        Ok(json!({ "workspaceId": place.id, "workspaceName": name, "missingScopes": probe.missing_scopes }))
    }

    /// `#disconnectDirect`: no relay call, no token revoke (the bot is the user's own).
    pub(crate) async fn disconnect_direct(&self, record: &ConnectionRecord) -> AppResult<()> {
        let orphan = self.orphaned_orchestrator(record).await?;
        self.stop_connection(&record.connection_id).await;
        if let Err(error) = self.direct().forget(&record.connection_id).await {
            warn(&AppError::direct(error.code, error.message));
        }
        if record.platform == Platform::Telegram {
            self.forget_history(&record.connection_id).await;
        }
        self.credentials.clear(&record.connection_id).await?;
        self.store.update_connection(
            &record.connection_id,
            ConnectionChanges { enabled: Some(false), last_error_code: Some(None), ..ConnectionChanges::default() },
        );
        if let Some(orphan) = orphan {
            self.delete_orchestrator(&orphan).await;
        }
        Ok(())
    }

    /// `threads.history.forget(connectionId)`: the messages this host kept of a Telegram chat.
    pub(crate) async fn forget_history(&self, connection_id: &str) {
        let history = Arc::clone(&self.history);
        let id = connection_id.to_owned();
        if tokio::task::spawn_blocking(move || history.forget(&id)).await.is_err() {
            tracing::warn!("A messaging action failed.");
        }
    }
}

/// `requiredBoolean(decodeRecord(value, "Messaging install"), "accepted")`.
fn decode_install_answer(value: &Value) -> Result<Value, String> {
    let Some(record) = value.as_object() else {
        return Err("Invalid Messaging install.".to_owned());
    };
    match record.get("accepted") {
        Some(Value::Bool(accepted)) => Ok(Value::Bool(*accepted)),
        _ => Err("Invalid accepted.".to_owned()),
    }
}

/// The error of an adapter call, for the log.
pub(crate) fn adapter_error(error: &AdapterError) -> AppError {
    match error {
        AdapterError::Slack { code, .. } | AdapterError::Discord { code, .. } => {
            AppError::with_reference(error.to_string(), Some(&format!("code/{code}")))
        }
        _ => AppError::new(error.to_string()),
    }
}
