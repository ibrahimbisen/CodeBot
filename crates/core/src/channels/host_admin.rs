//! `hostAdmin` (`IPC_ENDPOINTS.hostAdmin`), owner HOSTADMIN. Electron: `src/main/ipc/host-admin-handlers.ts`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use std::sync::Arc;

use super::{Context, Group};
use crate::app_prefs::Preference;
use codebot_bridge::server::Registry;
use async_trait::async_trait;
use codebot_host::error::HostError;
use codebot_host::ports::{HostResult, MemberStores};
use codebot_host_admin::access::SetFailure;
use codebot_host_admin::fail::{Failure, Outcome};
use codebot_host_admin::ports::SharedPreference;
use codebot_host_admin::voice::VoiceModels;
use codebot_host_admin::{HostAdmin, HostAdminConfig};
use codebot_voice::Voice;
use codebot_voice::error::VoiceError;
use serde_json::Value;
use tokio::sync::broadcast;

/// Every channel is scoped to a server: the handler routes another server itself (`routeToServer`).
pub const GROUP: Group = Group {
    name: "hostAdmin",
    requests: &[
        "host-admin:update-identity",
        "host-admin:rotate-host-key",
        "host-admin:restart-host",
        "host-admin:get-release-status",
        "host-admin:check-release",
        "host-admin:get-update-status",
        "host-admin:check-for-update",
        "host-admin:start-update",
        "host-admin:cancel-update",
        "host-admin:set-update-settings",
        "host-admin:get-timezone",
        "host-admin:set-timezone",
        "host-admin:get-voice-model",
        "host-admin:change-voice-model",
        "host-admin:get-signal-home",
        "host-admin:set-signal-home",
        "host-admin:get-turn-limits",
        "host-admin:set-turn-limits",
        "host-admin:get-personality",
        "host-admin:set-personality",
        "host-admin:get-agent-memory-limit",
        "host-admin:set-agent-memory-limit",
        "host-admin:get-memory-review",
        "host-admin:set-memory-review",
        "host-admin:get-skill-learning",
        "host-admin:set-skill-learning",
        "host-admin:get-browsing-memory",
        "host-admin:set-browsing-memory",
        "host-admin:get-machine-alerts",
        "host-admin:set-machine-alerts",
        "host-admin:get-prompt-cache-ttl",
        "host-admin:set-prompt-cache-ttl",
        "host-admin:get-claude-user-setup",
        "host-admin:set-claude-user-setup",
        "host-admin:get-claude-chrome",
        "host-admin:set-claude-chrome",
        "host-admin:get-advanced-features",
        "host-admin:set-advanced-feature",
        "host-admin:get-browser-switch",
        "host-admin:set-browser-switch",
        "host-admin:get-browser-tab-limit",
        "host-admin:set-browser-tab-limit",
        "host-admin:get-cache-expiry-compaction",
        "host-admin:set-cache-expiry-compaction",
        "host-admin:get-project-scaffold",
        "host-admin:set-project-scaffold",
        "host-admin:get-claude-compact-window",
        "host-admin:set-claude-compact-window",
        "host-admin:get-provider-environment",
        "host-admin:set-provider-environment",
        "host-admin:get-provider-instance",
        "host-admin:set-provider-instance",
        "host-admin:get-model-visibility",
        "host-admin:set-model-visibility",
        "host-admin:set-model-name",
        "host-admin:get-agent-access",
        "host-admin:set-agent-access",
        "host-admin:get-audit-log",
    ],
    remote: &[
        "host-admin:update-identity",
        "host-admin:rotate-host-key",
        "host-admin:restart-host",
        "host-admin:get-release-status",
        "host-admin:check-release",
        "host-admin:get-update-status",
        "host-admin:check-for-update",
        "host-admin:start-update",
        "host-admin:cancel-update",
        "host-admin:set-update-settings",
        "host-admin:get-timezone",
        "host-admin:set-timezone",
        "host-admin:get-voice-model",
        "host-admin:change-voice-model",
        "host-admin:get-signal-home",
        "host-admin:set-signal-home",
        "host-admin:get-turn-limits",
        "host-admin:set-turn-limits",
        "host-admin:get-personality",
        "host-admin:set-personality",
        "host-admin:get-agent-memory-limit",
        "host-admin:set-agent-memory-limit",
        "host-admin:get-memory-review",
        "host-admin:set-memory-review",
        "host-admin:get-skill-learning",
        "host-admin:set-skill-learning",
        "host-admin:get-browsing-memory",
        "host-admin:set-browsing-memory",
        "host-admin:get-machine-alerts",
        "host-admin:set-machine-alerts",
        "host-admin:get-prompt-cache-ttl",
        "host-admin:set-prompt-cache-ttl",
        "host-admin:get-claude-user-setup",
        "host-admin:set-claude-user-setup",
        "host-admin:get-claude-chrome",
        "host-admin:set-claude-chrome",
        "host-admin:get-advanced-features",
        "host-admin:set-advanced-feature",
        "host-admin:get-browser-switch",
        "host-admin:set-browser-switch",
        "host-admin:get-browser-tab-limit",
        "host-admin:set-browser-tab-limit",
        "host-admin:get-cache-expiry-compaction",
        "host-admin:set-cache-expiry-compaction",
        "host-admin:get-project-scaffold",
        "host-admin:set-project-scaffold",
        "host-admin:get-claude-compact-window",
        "host-admin:set-claude-compact-window",
        "host-admin:get-provider-environment",
        "host-admin:set-provider-environment",
        "host-admin:get-provider-instance",
        "host-admin:set-provider-instance",
        "host-admin:get-model-visibility",
        "host-admin:set-model-visibility",
        "host-admin:set-model-name",
        "host-admin:get-agent-access",
        "host-admin:set-agent-access",
        "host-admin:get-audit-log",
    ],
    events: &["app:agent-memory-limit"],
    register,
};

/// The agent memory limit of the app's preference files: `app:get-agent-memory-limit` and the host settings use one
/// store, as `agentMemoryLimit` of application-services.ts.
struct AgentMemoryLimit(Arc<Preference>);

impl SharedPreference for AgentMemoryLimit {
    fn get(&self) -> Outcome<Value> {
        self.0.get().map_err(Failure::text)
    }

    fn set(&self, value: Value) -> Outcome<Value> {
        self.0.set_blocking(value).map_err(Failure::text)
    }
}

/// The `voice:model-status` events of the voice group (`voice.on("modelStatus", listener)` of host-voice-model.ts).
/// The voice group gives every event that it sends to [`VoiceModelStatuses::saw`].
pub struct VoiceModelStatuses(broadcast::Sender<Value>);

impl VoiceModelStatuses {
    pub fn saw(&self, event: &str, payload: &Value) {
        if event == codebot_voice::events::MODEL_STATUS {
            let _ = self.0.send(payload.clone());
        }
    }

    fn listen(&self) -> broadcast::Receiver<Value> {
        self.0.subscribe()
    }
}

pub fn voice_model_statuses(context: &Context) -> Arc<VoiceModelStatuses> {
    context.shared(|_| VoiceModelStatuses(broadcast::channel(64).0))
}

/// The voice service of the app as `HostVoiceModelService` uses it (`VoiceModels`): the dictation models of the
/// `voice` group (`voice.dictation`), which also answer `voice:*`.
struct HostVoice {
    voice: Arc<Voice>,
    statuses: Arc<VoiceModelStatuses>,
}

fn voice_failure(error: VoiceError) -> Failure {
    Failure { message: error.message, reference: error.reference, invalid: false }
}

#[async_trait]
impl VoiceModels for HostVoice {
    async fn get_model_statuses(&self) -> Outcome<Vec<Value>> {
        let statuses = self.voice.dictation.get_model_statuses().await.map_err(voice_failure)?;
        Ok(statuses.iter().map(codebot_voice::models::ModelStatus::to_json).collect())
    }

    async fn get_settings(&self) -> Outcome<Value> {
        Ok(self.voice.dictation.get_settings())
    }

    async fn set_settings(&self, settings: Value) -> Outcome<Value> {
        let settings = codebot_voice::inputs::voice_settings(&settings).map_err(voice_failure)?;
        self.voice.dictation.set_settings(settings).await.map_err(voice_failure)
    }

    /// `downloadModel(modelId)` raced with the first status event of the model whose phase is not `missing`. The
    /// download goes on after the race (`ModelService::prepare` runs it on its own task).
    async fn start_download(&self, model_id: &str) -> Outcome<()> {
        let mut statuses = self.statuses.listen();
        let download = self.voice.dictation.download_model(model_id);
        tokio::pin!(download);
        let mut listening = true;
        loop {
            tokio::select! {
                done = &mut download => return done.map(|_| ()).map_err(voice_failure),
                status = statuses.recv(), if listening => match status {
                    Ok(status) if status["modelId"] == model_id && status["phase"] != "missing" => return Ok(()),
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => listening = false,
                },
            }
        }
    }

    async fn cancel_model_download(&self, model_id: &str) -> Outcome<Value> {
        let status = self.voice.dictation.cancel_model_download(model_id).await.map_err(voice_failure)?;
        Ok(status.to_json())
    }

    async fn remove_model(&self, model_id: &str) -> Outcome<Value> {
        let status = self.voice.dictation.remove_model(model_id).await.map_err(voice_failure)?;
        Ok(status.to_json())
    }
}

/// Gives `HostAdmin` the voice service of the `voice` group (`get-voice-model`, `change-voice-model`). The voice group
/// calls it once its service has started.
pub fn install_voice(context: &Context, voice: &Arc<Voice>) {
    let statuses = voice_model_statuses(context);
    host_admin(context).set_voice(Arc::new(HostVoice { voice: Arc::clone(voice), statuses }));
}

/// The per member stores of the host (`codebot_host::ports::MemberStores`) over the stores of `HostAdmin`: the agent
/// access roles (`agentAccess.removeMember`) and the server audit log (`serverAudit.record`), and the notification
/// levels and the sidebar pins of other groups. The host gets it from [`member_stores`] (SRV2: `HostPorts.members`).
struct HostAdminMembers(Arc<HostAdmin>, Context);

impl MemberStores for HostAdminMembers {
    fn people_changed(&self) {
        crate::member_rules::departed::people_changed(&self.1);
    }

    fn end_guest_access(&self, email: String) -> codebot_host::ports::BoxFuture<'_, ()> {
        let host = crate::channels::agent::host(&self.1);
        Box::pin(async move {
            if let Err(error) = codebot_agent_host::channels::guests::end_person(&host, &email).await {
                tracing::warn!(error = %error.message, "The chat guest access of a removed member did not end.");
            }
        })
    }

    fn forget_member_roles(&self, host_id: &str, member_id: &str) -> HostResult<()> {
        if self.0.project_shares().remove_member(host_id, member_id).is_err() {
            tracing::warn!("The project shares of a removed member did not save.");
        }
        self.0.access().remove_member(host_id, member_id).map_err(|failure| match failure {
            SetFailure::Stale => HostError::plain("The agent access changed."),
            SetFailure::Failed(failure) => HostError::plain(failure.message),
        })
    }

    fn forget_notification_levels(&self, member_id: &str) -> HostResult<()> {
        let levels = super::servers::notification_levels(&self.1);
        let member_id = member_id.to_owned();
        tokio::spawn(async move {
            if let Err(error) = levels.remove_member(&member_id).await {
                tracing::warn!(%error, "The notification levels of a removed member did not save.");
            }
        });
        Ok(())
    }

    fn forget_sidebar_pins(&self, member_id: &str) -> HostResult<()> {
        let host = super::agent::host(&self.1);
        codebot_agent_host::admin::with_pins(&host, |pins| pins.remove_member(member_id))
            .map_err(|error| HostError::plain(error.message))
    }

    /// `serverAudit.record(hostId, actor, changes)`: each change is `{ change, at? }` (`at` an ISO text). A failed
    /// write is logged by the store, as Electron's.
    fn record_audit(&self, host_id: &str, actor: Option<Value>, changes: Vec<Value>) -> HostResult<()> {
        let changes = changes
            .into_iter()
            .map(|entry| {
                let at = entry.get("at").and_then(Value::as_str).map(str::to_owned);
                (entry.get("change").cloned().unwrap_or(Value::Null), at)
            })
            .collect();
        self.0.audit().record(host_id, &actor.unwrap_or(Value::Null), changes);
        Ok(())
    }
}

/// The per member stores for the host of the app (`HostPorts.members`), over the one `HostAdmin`.
pub fn member_stores(context: &Context) -> Arc<dyn MemberStores> {
    Arc::new(HostAdminMembers(host_admin(context), context.clone()))
}

/// The one `HostAdmin` of the app. The team API of the host gets the same stores with `host_admin(context)`.
pub fn host_admin(context: &Context) -> Arc<HostAdmin> {
    context.shared(|context| {
        let windows = context.clone();
        let mut config = HostAdminConfig::new(context.user_data.clone(), context.services.clone());
        config.agent_memory_limit = Some(Arc::new(AgentMemoryLimit(Arc::clone(&context.preferences.agent_memory_limit))));
        config.events = Some(Arc::new(move |event: &str, value| windows.emit(event, value)));
        HostAdmin::new(config)
    })
}

/// The workflow schedules use the host's zone (`timezone: () => serverTimezone.effective()` of
/// application-services.ts).
fn register(registry: &mut Registry, context: &Context) {
    let admin = host_admin(context);
    let zone = Arc::clone(&admin);
    super::workflows::shared(context).set_timezone(Arc::new(move || zone.timezone()));
    codebot_host_admin::register(registry, &admin);
}
