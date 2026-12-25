use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use codebot_agent_host::admin::sidebar_pins::{OWNER_PIN_KEY, Pin, decode_pin};
use codebot_agent_host::admin::{save_owner_pins, with_pins};
use codebot_agent_host::error::AgentResult;
use codebot_agent_host::host::AgentHost;
use codebot_agent_host::threads::deps;
use codebot_agent_host::tools::api_keys;
use codebot_agent_host::transfer_parts;
use codebot_app_catalog::error::ChannelError;
use codebot_app_catalog::js::js_len;
use codebot_app_services::ServiceError;
use codebot_host::app::service_error;
use codebot_host_admin::LOCAL_SERVER_ID;
use codebot_instance_transfer::extras::{ServerIdentity, ServerIdentityPort, ServerLogo, ServerPreferencePort, TransferExtras};
use codebot_instance_transfer::parts::{
    ChannelStorePort, MemberPreferences, MemberPreferencesPort, SharedSkill, SharedSkillList, SharedSkillsPort,
    TransferParts, TransferPin, WebhookRoutinesPort, WorkflowsPort,
};
use codebot_instance_transfer::ports::{Outcome, TransferPreferencePort};
use codebot_servers::levels::OWNER_NOTIFICATION_KEY;
use codebot_team::store::{MemberAccount, TeamStore};
use serde_json::{Value, json};

use crate::channels::{Context, agent, events, host, host_admin, servers, skills, workflows};
use crate::prefs::Prefs;

const SERVER_LEVELS: [&str; 3] = ["all", "needs-me", "nothing"];
const PROVIDERS: usize = 64;
const PROVIDER_NAME: usize = 128;
const HIDDEN_MODELS: usize = 2000;
const MODEL_ID: usize = 256;

struct AppTransfer(Context);

pub fn extras(context: &Context) -> TransferExtras {
    let app = Arc::new(AppTransfer(context.clone()));
    let owner = Arc::clone(&app);
    TransferExtras {
        server_identity: Some(app.clone()),
        server_preferences: Some(app),
        owner_member_id: Some(Arc::new(move || owner.team(|team| team.configured().then(|| team.owner_member_id())).flatten())),
    }
}

pub fn parts(context: &Context) -> TransferParts {
    let app = Arc::new(AppTransfer(context.clone()));
    TransferParts {
        channel_store: Some(app.clone()),
        shared_skills: Some(app.clone()),
        webhooks: Some(app.clone()),
        agent_preferences: Some(app.clone()),
        members: Some(app.clone()),
        workflows: Some(app),
    }
}

fn catalog_error(error: ChannelError) -> ServiceError {
    ServiceError { message: error.message, reference: error.reference }
}

fn bounded(value: &Value, limit: usize) -> Option<String> {
    value.as_str().filter(|text| js_len(text) <= limit).map(str::to_owned)
}

fn hidden_models(value: &Value) -> Option<Vec<(String, Vec<String>)>> {
    value
        .as_array()
        .filter(|entries| entries.len() <= PROVIDERS)?
        .iter()
        .map(|entry| {
            let ids = entry["hidden"].as_array().filter(|ids| ids.len() <= HIDDEN_MODELS)?;
            let ids = ids.iter().map(|id| bounded(id, MODEL_ID)).collect::<Option<_>>()?;
            Some((bounded(&entry["provider"], PROVIDER_NAME)?, ids))
        })
        .collect()
}

impl AppTransfer {
    async fn on_agent_thread<T: Send + 'static>(
        &self,
        work: impl FnOnce(Arc<AgentHost>) -> AgentResult<T> + Send + 'static,
    ) -> Result<T, ServiceError> {
        Ok(agent::host(&self.0).run(move |host| async move { work(host) }).await??)
    }

    async fn preference(&self, method: &'static str, payload: Value) -> Outcome<Value> {
        let context = self.0.clone();
        let params = json!({ "serverId": LOCAL_SERVER_ID, "payload": payload });
        let answer = tokio::task::spawn_blocking(move || {
            Prefs::shared(&context).answer(method, &params, &|event, payload| context.emit(event, payload))
        });
        match answer.await {
            Ok(Some(answer)) => answer.map_err(|failure| Some(failure.message)),
            Ok(None) | Err(_) => Err(None),
        }
    }

    fn lasting_levels(&self, key: &str) -> Vec<(String, String)> {
        let store = servers::notification_levels(&self.0);
        let muted = store.snapshot(key, &[])["mutedUntil"].clone();
        store.levels(key).into_iter().filter(|(agent, _)| muted.get(agent).is_none()).collect()
    }

    fn pins(&self, key: &str) -> Vec<Pin> {
        with_pins(&agent::host(&self.0), |pins| Ok(pins.snapshot(key, &HashSet::new())))
            .map(|snapshot| snapshot["items"].as_array().into_iter().flatten().filter_map(decode_pin).collect())
            .unwrap_or_default()
    }

    async fn add_pins(&self, key: &str, added: Vec<Pin>) -> Outcome<()> {
        let mut items = self.pins(key);
        let before = items.len();
        for pin in added {
            if !items.contains(&pin) {
                items.push(pin);
            }
        }
        if items.len() == before {
            return Ok(());
        }
        let key = key.to_owned();
        self.on_agent_thread(move |host| {
            if key == OWNER_PIN_KEY {
                save_owner_pins(&host, &items, false).map(drop)
            } else {
                with_pins(&host, |pins| pins.set(&key, &items, &HashSet::new())).map(drop)
            }
        })
        .await
        .map_err(|error| Some(error.message))
    }

    fn team<T>(&self, read: impl FnOnce(&TeamStore) -> T) -> T {
        let app = host::app_host(&self.0);
        let team = app.service.store().lock();
        read(&team)
    }

    fn member_accounts(&self) -> Vec<MemberAccount> {
        self.team(|team| team.member_accounts().unwrap_or_default())
    }
}

#[async_trait]
impl ServerIdentityPort for AppTransfer {
    fn read(&self) -> Option<ServerIdentity> {
        self.team(|team| {
            let logo = team.resolve_logo().map(|logo| ServerLogo { path: logo.path, mime_type: logo.mime_type });
            team.identity().map(|identity| ServerIdentity { name: identity.server_name, logo })
        })
    }

    async fn save(&self, input: Value) -> Outcome<Value> {
        self.0.services.host().update_identity(input).await.map_err(|error| Some(error.message))
    }
}

#[async_trait]
impl ServerPreferencePort for AppTransfer {
    fn get(&self, key: &str) -> Value {
        let admin = host_admin::host_admin(&self.0);
        let stores = admin.stores();
        let (store, field) = match key {
            "timezone" => (&stores.server_timezone, Some("timezone")),
            "personality" => (&stores.server_personality, None),
            "memoryReview" => (&stores.memory_review, None),
            "skillLearning" => (&stores.skill_learning, None),
            "promptCacheTtl" => (&stores.prompt_cache_ttl, Some("ttl")),
            "browsingMemory" => (&stores.browsing_memory, None),
            "claudeUserSetup" => (&stores.claude_user_setup, Some("enabled")),
            "cacheExpiryCompaction" => (&stores.cache_expiry_compaction, Some("enabled")),
            "claudeCompactWindow" => (&stores.claude_compact_window, Some("tokens")),
            "machineAlerts" => (&stores.machine_alerts, None),
            "memoryLimit" => return admin.agent_memory_limit().get().unwrap_or_default(),
            "turnLimits" => {
                let limits = stores.host_turn_limits.get().unwrap_or_default();
                return json!({ "turnLimit": limits["turnLimit"], "agentTaskLimit": limits["agentTaskLimit"] });
            }
            "busyMessageMode" => return json!({ "mode": Prefs::shared(&self.0).busy_message_mode().unwrap_or_default() }),
            "agentDefaults" => return Prefs::shared(&self.0).agent_defaults().unwrap_or_default(),
            "ownerNotificationLevel" => {
                return json!(servers::notification_levels(&self.0).server_level(OWNER_NOTIFICATION_KEY));
            }
            "modelVisibility" => return json!(admin.models().hidden_models().unwrap_or_default()),
            _ => return Value::Null,
        };
        let value = store.get().unwrap_or_default();
        field.map_or(value.clone(), |field| value[field].clone())
    }

    async fn set(&self, key: &str, value: Value) -> Outcome<()> {
        let (channel, payload) = match key {
            "timezone" => ("host-admin:set-timezone", value),
            "personality" => ("host-admin:set-personality", value),
            "memoryLimit" => ("host-admin:set-agent-memory-limit", value["limit"].clone()),
            "memoryReview" => ("host-admin:set-memory-review", value["interval"].clone()),
            "skillLearning" => ("host-admin:set-skill-learning", value["mode"].clone()),
            "promptCacheTtl" => ("host-admin:set-prompt-cache-ttl", value),
            "browsingMemory" => ("host-admin:set-browsing-memory", value["enabled"].clone()),
            "claudeUserSetup" => ("host-admin:set-claude-user-setup", value),
            "cacheExpiryCompaction" => ("host-admin:set-cache-expiry-compaction", value),
            "claudeCompactWindow" => ("host-admin:set-claude-compact-window", value),
            "machineAlerts" => ("host-admin:set-machine-alerts", value),
            "turnLimits" => ("host-admin:set-turn-limits", value),
            "agentDefaults" => return self.preference("agent:admin:update-agent-defaults", value).await.map(drop),
            "busyMessageMode" => {
                let update = json!({ "busyMessageMode": value["mode"] });
                return self.preference("agent:admin:update-agent-defaults", update).await.map(drop);
            }
            "ownerNotificationLevel" => {
                let level = value.as_str();
                if !value.is_null() && !level.is_some_and(|level| SERVER_LEVELS.contains(&level)) {
                    return Err(None);
                }
                let levels = servers::notification_levels(&self.0);
                return levels.set_server(OWNER_NOTIFICATION_KEY, level).await.map(drop).map_err(|error| Some(error.message()));
            }
            "modelVisibility" => {
                let models = hidden_models(&value).ok_or(None)?;
                let admin = host_admin::host_admin(&self.0);
                return admin.models().replace_hidden(models, &self.0.services).await.map_err(|error| Some(error.message));
            }
            _ => return Err(None),
        };
        let params = json!({ "serverId": LOCAL_SERVER_ID, "payload": payload });
        host_admin::host_admin(&self.0).call(channel, &params).await.map(drop).map_err(|failure| Some(failure.message))
    }
}

#[async_trait]
impl TransferPreferencePort for AppTransfer {
    fn notification_level(&self, agent_id: &str) -> Option<String> {
        self.lasting_levels(OWNER_NOTIFICATION_KEY).into_iter().find(|(agent, _)| agent == agent_id).map(|(_, level)| level)
    }

    async fn set_notification_level(&self, agent_id: &str, level: &str) -> Outcome<Value> {
        let levels = servers::notification_levels(&self.0);
        levels.set(OWNER_NOTIFICATION_KEY, agent_id, Some(level)).await.map_err(|error| Some(error.message()))
    }

    fn pinned(&self, agent_id: &str) -> bool {
        self.pins(OWNER_PIN_KEY).iter().any(|pin| pin.kind == "agent" && pin.id == agent_id)
    }

    async fn pin(&self, agent_id: &str) -> Outcome<Value> {
        let pin = Pin { kind: "agent".to_owned(), id: agent_id.to_owned() };
        self.add_pins(OWNER_PIN_KEY, vec![pin]).await.map(|()| Value::Null)
    }

    fn auto_approves(&self, agent_id: &str) -> bool {
        Prefs::shared(&self.0).approval().auto_approves(agent_id, &[agent_id.to_owned()]).unwrap_or(false)
    }

    async fn set_auto_approve(&self, agent_id: &str, auto_approve: bool) -> Outcome<Value> {
        let update = json!({ "agentId": agent_id, "autoApprove": auto_approve });
        self.preference("agent:admin:update-settings", update).await
    }

    async fn api_key_names(&self, agent_id: &str) -> Outcome<Vec<String>> {
        let agent_id = agent_id.to_owned();
        let keys = agent::host(&self.0).run(move |host| async move { api_keys::list(&host, &agent_id) }).await;
        let keys = keys.map_err(|error| Some(error.message))?.map_err(Some)?;
        let own = keys.iter().filter(|key| key["source"] != "vault");
        Ok(own.filter_map(|key| key["name"].as_str()).map(str::to_owned).collect())
    }
}

#[async_trait]
impl MemberPreferencesPort for AppTransfer {
    fn read(&self) -> Vec<MemberPreferences> {
        let levels = servers::notification_levels(&self.0);
        self.member_accounts()
            .into_iter()
            .filter(|member| !member.owner)
            .map(|member| MemberPreferences {
                server: levels.server_level(&member.member_id),
                agents: self.lasting_levels(&member.member_id),
                pins: self.pins(&member.member_id).into_iter().map(|pin| TransferPin { kind: pin.kind, id: pin.id }).collect(),
                account_id: member.account_id,
            })
            .collect()
    }

    async fn apply(&self, preferences: MemberPreferences, owner: bool) -> Outcome<bool> {
        let accounts = self.member_accounts();
        let Some(member) = accounts.iter().find(|member| member.account_id == preferences.account_id) else {
            return Ok(false);
        };
        if member.owner && !owner {
            return Ok(false);
        }
        let id = member.member_id.as_str();
        let (level_key, pin_key) = if member.owner { (OWNER_NOTIFICATION_KEY, OWNER_PIN_KEY) } else { (id, id) };
        let levels = servers::notification_levels(&self.0);
        if let Some(level) = &preferences.server {
            levels.set_server(level_key, Some(level)).await.map_err(|error| Some(error.message()))?;
        }
        for (agent_id, level) in &preferences.agents {
            levels.set(level_key, agent_id, Some(level)).await.map_err(|error| Some(error.message()))?;
        }
        let pins = preferences.pins.into_iter().map(|pin| Pin { kind: pin.kind, id: pin.id }).collect();
        self.add_pins(pin_key, pins).await?;
        Ok(true)
    }
}

#[async_trait]
impl ChannelStorePort for AppTransfer {
    async fn messages(&self, channel_id: &str, limit: Option<u64>) -> Result<Vec<Value>, ServiceError> {
        let channel_id = channel_id.to_owned();
        self.on_agent_thread(move |host| transfer_parts::channel_messages(&host, &channel_id, limit)).await
    }

    async fn context_thread(&self, channel_id: &str, agent_id: &str) -> Result<String, ServiceError> {
        let (channel_id, agent_id) = (channel_id.to_owned(), agent_id.to_owned());
        self.on_agent_thread(move |host| transfer_parts::channel_context_thread(&host, &channel_id, &agent_id)).await
    }

    async fn stage_generated_copy(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(agent::host(&self.0).run(move |host| async move { deps::stage_generated_copy(&host, input).await }).await??)
    }

    async fn persist_messages(&self, channel_id: &str, staged: &[String], messages: Vec<Value>) -> Result<(), ServiceError> {
        let (channel_id, staged) = (channel_id.to_owned(), staged.to_vec());
        self.on_agent_thread(move |host| transfer_parts::import_channel_messages(&host, &channel_id, &staged, messages)).await
    }

    async fn discard_staged(&self, staged: &[String]) {
        let staged = staged.to_vec();
        let _ = agent::host(&self.0)
            .run(move |host| async move { deps::discard_staged_generated_attachments(&host, &staged).await })
            .await;
    }
}

#[async_trait]
impl SharedSkillsPort for AppTransfer {
    async fn list(&self) -> Result<SharedSkillList, ServiceError> {
        let listed = skills::skill_service(&self.0).library_list().await.map_err(catalog_error)?;
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let entries = |name: &str| listed[name].as_array().cloned().unwrap_or_default();
        Ok(SharedSkillList {
            skills: entries("skills")
                .iter()
                .map(|skill| SharedSkill {
                    id: text(&skill["id"]),
                    slug: text(&skill["slug"]),
                    name: text(&skill["name"]),
                    version: skill["version"].as_u64().unwrap_or(1),
                })
                .collect(),
            unreadable: entries("unreadable").iter().map(|skill| text(&skill["skillId"])).collect(),
        })
    }

    async fn assigned(&self, agent_ids: &[String]) -> Result<HashSet<String>, ServiceError> {
        let skills = skills::skill_service(&self.0);
        let mut assigned = HashSet::new();
        for agent_id in agent_ids {
            assigned.extend(skills.locked_skill_ids(agent_id).await.unwrap_or_default());
        }
        Ok(assigned)
    }

    async fn bundle(&self, id: &str, version: u64) -> Result<Vec<u8>, ServiceError> {
        let revision = i64::try_from(version).unwrap_or(i64::MAX);
        skills::skill_service(&self.0).library_bundle(id, revision).await.map_err(catalog_error)
    }

    async fn add(&self, bytes: Vec<u8>) -> Result<(), ServiceError> {
        skills::skill_service(&self.0).library_add(bytes).await.map(drop).map_err(catalog_error)
    }
}

#[async_trait]
impl WebhookRoutinesPort for AppTransfer {
    async fn list(&self, owner: Value) -> Result<Vec<Value>, ServiceError> {
        let service = Arc::clone(&events::app_events(&self.0).service);
        let routines = service.list_routines(&json!({ "owner": owner })).await.map_err(service_error)?;
        Ok(routines.as_array().cloned().unwrap_or_default())
    }

    async fn save(&self, input: Value) -> Result<Value, ServiceError> {
        let service = Arc::clone(&events::app_events(&self.0).service);
        service.save_routine(&input).await.map_err(service_error)
    }
}

#[async_trait]
impl WorkflowsPort for AppTransfer {
    async fn list(&self) -> Result<Vec<Value>, ServiceError> {
        let listed = workflows::shared(&self.0).list_with_graphs().await;
        listed.map_err(|failure| ServiceError { message: failure.message, reference: failure.reference })
    }

    async fn create(&self, input: Value) -> Result<Value, ServiceError> {
        let created = workflows::shared(&self.0).create_copy(input).await;
        created.map_err(|failure| ServiceError { message: failure.message, reference: failure.reference })
    }
}
