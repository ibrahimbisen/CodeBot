//! The `remote` branches of the scoped `agentAdmin`, `agentInstructions` and `replies` channels: a call for another
//! server goes to that server's Team API (`remoteServers.request(serverId, path, decoder, { method: "POST", body })`),
//! with the capability checks, refusal texts, request bodies and answer decoders of agent-admin-handlers.ts,
//! agent-instructions-handlers.ts and reply-handlers.ts. The server client is the shared one
//! (`codebot_app_services::AppServices::servers`, SRV1); a refused answer fails as `decodeOrProtocolError` makes it
//! fail (`error.remote.unsafeData`, reference `code/protocol_error`), so the decoders here only accept or refuse.
//!
//! The channels of [`AGENT_ADMIN`], [`AGENT_INSTRUCTIONS`] and [`REPLIES`] are the `remote` lists of their groups: the
//! shell lets a call for another server reach the core only for them (`channels::routes_remote`).
use codebot_app_services::{Decoder, RemoteRequestInit, RemoteServers};
use serde_json::{Map, Value, json};

use super::agents::wait;
use super::fail::{Failure, Outcome};
use super::inputs::{
    self, AGENT_DEFAULT_KEYS, AGENT_INSTRUCTIONS_READ_LIMIT, AGENT_REASONING_EFFORTS, REPLY_RULE_LIMIT,
    WORKING_STYLE_LIMIT, bounded_string, boolean, busy_message_mode, identifier, nullable_bounded_string, one_of,
    record,
};
use super::browser_profiles::parse::{avatar_hue, browser_profile_name};
use super::browser_profiles::{BROWSER_PROFILE_LIMIT, BROWSER_PROXY_ADDRESS_MAX, BROWSER_PROXY_LIMIT, address};
use super::{Prefs, catalog, texts};

/// The `agentAdmin` channels with a remote branch that is answered here (`GROUP.remote`).
pub const AGENT_ADMIN: &[&str] = &[
    "agent:admin:get-host-settings",
    "agent:admin:update-host-settings",
    "agent:admin:get-backup-models",
    "agent:admin:update-backup-models",
    "agent:admin:get-new-chat",
    "agent:admin:update-new-chat",
    "agent:admin:get-plan-card",
    "agent:admin:update-plan-card",
    "agent:admin:get-builtin-memory",
    "agent:admin:update-builtin-memory",
    "agent:admin:get-fast-mode",
    "agent:admin:update-fast-mode",
    "agent:admin:get-agent-defaults",
    "agent:admin:update-agent-defaults",
    "agent:admin:set-agent-default-choice",
    "agent:admin:get-browser-computer-sharing",
    "agent:admin:set-browser-computer-sharing",
    "agent:admin:get-settings",
    "agent:admin:update-settings",
    "agent:admin:list-browser-profiles",
    "agent:admin:create-browser-profile",
    "agent:admin:edit-browser-profile",
    "agent:admin:clear-browser-data",
    "agent:admin:delete-browser-profile",
    "agent:admin:get-browser-profile",
    "agent:admin:update-browser-profile",
    "agent:admin:list-browser-proxies",
    "agent:admin:save-browser-proxy",
    "agent:admin:delete-browser-proxy",
    "agent:admin:set-browser-profile-proxy",
    "agent:admin:list-browser-tab-profiles",
    "agent:admin:list-skills",
    "agent:admin:install-skill",
    "agent:admin:uninstall-skill",
    "agent:admin:set-skill-enabled",
    "agent:admin:read-github-skills",
    "agent:admin:add-marketplace-agent",
    "agent:admin:add-template-agent",
    "agent:admin:preview-template",
    "agent:admin:publish-template",
    "agent:admin:unpublish-template",
];

/// The `agentInstructions` channels with a remote branch (`reveal` is a `payloadHandler`: this computer only).
pub const AGENT_INSTRUCTIONS: &[&str] = &["agent:instructions:read", "agent:instructions:save"];

/// The `replies` channels (each has a remote branch).
pub const REPLIES: &[&str] = &[
    "replies:get-rule",
    "replies:set-rule",
    "replies:get-working-style",
    "replies:set-working-style",
    "replies:get-thread-opening",
    "replies:set-thread-opening",
    "replies:read-turn-steps",
];

/// The capabilities (`*_CAPABILITY` of packages/contracts/src/team-protocol and `ipc-replies.ts`).
pub mod capability {
    pub const AGENT_ADMIN: &str = "agent-admin-v1";
    pub const AGENT_HOST_SETTINGS: &str = "agent-host-settings-v1";
    pub const AGENT_BACKUP_MODELS: &str = "agent-backup-models-v1";
    pub const AGENT_NEW_CHAT: &str = "agent-new-chat-v1";
    pub const AGENT_PLAN_CARD: &str = "agent-plan-card-v1";
    pub const AGENT_BUILTIN_MEMORY: &str = "agent-builtin-memory-v1";
    pub const AGENT_SPEED: &str = "agent-speed-v1";
    pub const AGENT_FAST_MODE: &str = "agent-fast-mode-v1";
    pub const AGENT_DEFAULTS: &str = "agent-defaults-v1";
    pub const AGENT_INSTRUCTIONS: &str = "agent-instructions-v1";
    pub const REPLY_RULE: &str = "reply-rule-v1";
    pub const WORKING_STYLE: &str = "working-style-v1";
    pub const THREAD_OPENING: &str = "agent-thread-opening-v1";
    pub const TURN_STEP_DETAILS: &str = "turn-step-details-v1";
    pub const BROWSER_PROFILES: &str = "browser-profiles-v1";
    pub const BROWSER_PROXIES: &str = "browser-proxies-v1";
    pub const SKILLS_ADMIN: &str = "skills-admin-v1";
    pub const GITHUB_SKILLS: &str = "github-skills-v1";
    pub const AGENT_INSTALL: &str = "agent-install-v1";
    pub const AGENT_UPDATE: &str = "agent-update-v1";
    pub const AGENT_PUBLISH: &str = "agent-publish-v1";
}

/// The Team API routes (`*_ROUTES`).
pub mod route {
    pub const AGENT_ADMIN_SETTINGS: &str = "/v1/admin/agents/settings";
    pub const AGENT_ADMIN_UPDATE: &str = "/v1/admin/agents/settings/update";
    pub const HOST_SETTINGS: &str = "/v1/admin/agents/host-settings";
    pub const HOST_SETTINGS_UPDATE: &str = "/v1/admin/agents/host-settings/update";
    pub const BACKUP_MODELS: &str = "/v1/admin/agents/backup-models";
    pub const BACKUP_MODELS_UPDATE: &str = "/v1/admin/agents/backup-models/update";
    pub const NEW_CHAT: &str = "/v1/admin/agents/new-chat";
    pub const NEW_CHAT_UPDATE: &str = "/v1/admin/agents/new-chat/update";
    pub const PLAN_CARD: &str = "/v1/admin/agents/plan-card";
    pub const PLAN_CARD_UPDATE: &str = "/v1/admin/agents/plan-card/update";
    pub const BUILTIN_MEMORY: &str = "/v1/admin/agents/builtin-memory";
    pub const BUILTIN_MEMORY_UPDATE: &str = "/v1/admin/agents/builtin-memory/update";
    pub const SPEED: &str = "/v1/agent-speed";
    pub const SPEED_UPDATE: &str = "/v1/agent-speed/update";
    pub const FAST_MODE: &str = "/v1/agent-fast-mode";
    pub const FAST_MODE_UPDATE: &str = "/v1/agent-fast-mode/update";
    pub const DEFAULTS: &str = "/v1/admin/agents/defaults";
    pub const DEFAULTS_UPDATE: &str = "/v1/admin/agents/defaults/update";
    pub const DEFAULTS_CHOICE: &str = "/v1/admin/agents/defaults/choice";
    pub const INSTRUCTIONS: &str = "/v1/admin/agents/instructions";
    pub const INSTRUCTIONS_SAVE: &str = "/v1/admin/agents/instructions/save";
    pub const REPLY_RULE: &str = "/v1/host/reply-rule";
    pub const REPLY_RULE_UPDATE: &str = "/v1/admin/host/reply-rule/update";
    pub const WORKING_STYLE: &str = "/v1/host/working-style";
    pub const WORKING_STYLE_UPDATE: &str = "/v1/admin/host/working-style/update";
    pub const THREAD_OPENING: &str = "/v1/host/agent-thread-opening";
    pub const THREAD_OPENING_UPDATE: &str = "/v1/admin/host/agent-thread-opening/update";
    pub const TURN_STEP_DETAILS: &str = "/v1/agents/turn-step-details";
    pub const BROWSER_PROFILES: &str = "/v1/admin/browser-profiles";
    pub const BROWSER_PROFILES_CREATE: &str = "/v1/admin/browser-profiles/create";
    pub const BROWSER_PROFILES_UPDATE: &str = "/v1/admin/browser-profiles/update";
    pub const BROWSER_PROFILES_CLEAR: &str = "/v1/admin/browser-profiles/clear";
    pub const BROWSER_PROFILES_DELETE: &str = "/v1/admin/browser-profiles/delete";
    pub const AGENT_BROWSER_PROFILE: &str = "/v1/admin/agents/browser-profile";
    pub const AGENT_BROWSER_PROFILE_UPDATE: &str = "/v1/admin/agents/browser-profile/update";
    pub const BROWSER_TAB_PROFILES: &str = "/v1/browser/tab-profiles";
    pub const BROWSER_PROXIES: &str = "/v1/admin/browser-proxies";
    pub const BROWSER_PROXIES_SAVE: &str = "/v1/admin/browser-proxies/save";
    pub const BROWSER_PROXIES_DELETE: &str = "/v1/admin/browser-proxies/delete";
    pub const BROWSER_PROFILE_PROXY: &str = "/v1/admin/browser-profiles/proxy";
    pub const SKILLS_LIST: &str = "/v1/admin/skills/list";
    pub const SKILLS_INSTALL: &str = "/v1/admin/skills/install";
    pub const SKILLS_UNINSTALL: &str = "/v1/admin/skills/uninstall";
    pub const SKILLS_SET_ENABLED: &str = "/v1/admin/skills/set-enabled";
    pub const GITHUB_SKILLS_READ: &str = "/v1/admin/skills/github/read";
    pub const INSTALL_MARKETPLACE: &str = "/v1/admin/agents/install-marketplace";
    pub const INSTALL_TEMPLATE: &str = "/v1/admin/agents/install-template";
    pub const UPDATE_MARKETPLACE: &str = "/v1/admin/agents/update-marketplace";
    pub const TEMPLATE_PREVIEW: &str = "/v1/admin/agents/template-preview";
    pub const TEMPLATE_PUBLISH: &str = "/v1/admin/agents/template-publish";
    pub const TEMPLATE_UNPUBLISH: &str = "/v1/admin/agents/template-unpublish";
}

/// The server of one call and its client.
pub(super) struct Remote<'a> {
    pub(super) servers: &'a dyn RemoteServers,
    pub(super) server: &'a str,
}

impl Remote<'_> {
    /// `remoteServers.supportsCapability(serverId, capability)`.
    pub(super) fn supports(&self, capability: &str) -> bool {
        wait(self.servers.supports_capability(self.server, capability))
    }

    pub(super) fn server_name(&self) -> String {
        let servers = wait(self.servers.list());
        servers
            .iter()
            .find(|server| server["id"] == self.server)
            .and_then(|server| server["name"].as_str())
            .unwrap_or(self.server)
            .to_string()
    }

    /// `runCauseEffect(remoteServers.request(serverId, path, decoder, { method: "POST", body }))`.
    pub(super) fn post(&self, path: &str, body: Value, decode: Decoder) -> Outcome<Value> {
        Ok(wait(self.servers.request_decoded(self.server, path, RemoteRequestInit::post(body), decode))?)
    }

    /// The `remote*` helpers of agent-admin-handlers.ts and agent-instructions-handlers.ts: the capability, or the
    /// refusal text, then the request.
    pub(super) fn checked(
        &self,
        capability: &str,
        refusal: &str,
        path: &str,
        body: Value,
        decode: Decoder,
    ) -> Outcome<Value> {
        if !self.supports(capability) {
            return Err(Failure::text(refusal));
        }
        self.post(path, body, decode)
    }

    /// `runCauseEffect(remoteServers.request(serverId, path, decoder))`: a `GET`.
    pub(super) fn get(&self, path: &str, decode: Decoder) -> Outcome<Value> {
        let init = RemoteRequestInit { method: None, body: None, timeout_ms: None };
        Ok(wait(self.servers.request_decoded(self.server, path, init, decode))?)
    }

    /// The agent settings routes (`remoteHostSettings`, `remoteBackupModels`, ...): `error.team.agentSettingsUnsupported`.
    fn settings(&self, capability: &str, path: &str, body: Value, decode: Decoder) -> Outcome<Value> {
        self.checked(capability, texts::AGENT_SETTINGS_UNSUPPORTED, path, body, decode)
    }

    /// `remote` of reply-handlers.ts: the capability from the server list (`compatibility.capabilities`), or
    /// "The server does not have <capability>.".
    fn replies(&self, capability: &str, path: &str, body: Value, decode: Decoder) -> Outcome<Value> {
        let servers = wait(self.servers.list());
        let listed = servers.iter().find(|server| server.get("id").and_then(Value::as_str) == Some(self.server));
        let has = listed
            .and_then(|server| server.get("compatibility"))
            .and_then(|compatibility| compatibility.get("capabilities"))
            .and_then(Value::as_array)
            .is_some_and(|capabilities| capabilities.iter().any(|known| known.as_str() == Some(capability)));
        if !has {
            return Err(Failure::text(format!("The server does not have {capability}.")));
        }
        self.post(path, body, decode)
    }

    /// `remoteFastMode(serverId, { agentId }, update?)`: the speed routes when the server has them, else the fast mode
    /// routes (no ultrafast there).
    fn fast_mode(&self, agent_id: &str, update: Option<&Value>) -> Outcome<Value> {
        if self.supports(capability::AGENT_SPEED) {
            let (path, body) = match update {
                Some(update) => (route::SPEED_UPDATE, json!({ "agentId": agent_id, "speed": agent_speed(update) })),
                None => (route::SPEED, json!({ "agentId": agent_id })),
            };
            let settings = self.post(path, body, decode_speed_settings)?;
            return Ok(fast_mode_settings(&settings));
        }
        if !self.supports(capability::AGENT_FAST_MODE) {
            return Err(Failure::text(texts::AGENT_SETTINGS_UNSUPPORTED));
        }
        if update.is_some_and(|update| update.get("ultrafast") == Some(&Value::Bool(true))) {
            return Err(Failure::text(texts::AGENT_SETTINGS_LOCAL_ONLY));
        }
        let (path, body) = match update {
            Some(update) => (route::FAST_MODE_UPDATE, json!({ "agentId": agent_id, "fastMode": update["fastMode"] })),
            None => (route::FAST_MODE, json!({ "agentId": agent_id })),
        };
        self.post(path, body, decode_remote_fast_mode)
    }
}

impl Prefs {
    /// The remote branch of `method` for a call to another server: `None` when the call is for this computer, when
    /// its envelope is refused (the local path gives the same error), or when the channel has no remote branch here
    /// (the local path refuses the server).
    pub(super) fn answer_remote(&self, method: &str, params: &Value) -> Option<Outcome<Value>> {
        use super::browser_profiles::parse as browser;
        use inputs::agent_id;
        let Ok((server, payload)) = inputs::envelope(params) else { return None };
        if server == inputs::LOCAL_SERVER_ID {
            return None;
        }
        let servers = self.services.servers();
        let remote = Remote { servers: servers.as_ref(), server: &server };
        let by_agent = |payload: &Value| agent_id(payload).map(|id| json!({ "agentId": id }));
        Some(match method {
            "agent:admin:get-host-settings" => by_agent(&payload).and_then(|body| {
                remote.settings(capability::AGENT_HOST_SETTINGS, route::HOST_SETTINGS, body, decode_host_settings)
            }),
            "agent:admin:update-host-settings" => inputs::update_agent_host_settings(&payload).and_then(|body| {
                remote.settings(capability::AGENT_HOST_SETTINGS, route::HOST_SETTINGS_UPDATE, body, decode_host_settings)
            }),
            "agent:admin:get-backup-models" => by_agent(&payload).and_then(|body| {
                remote.settings(capability::AGENT_BACKUP_MODELS, route::BACKUP_MODELS, body, decode_backup_model_settings)
            }),
            "agent:admin:update-backup-models" => inputs::update_agent_backup_models(&payload).and_then(|body| {
                let path = route::BACKUP_MODELS_UPDATE;
                remote.settings(capability::AGENT_BACKUP_MODELS, path, body, decode_backup_model_settings)
            }),
            "agent:admin:get-new-chat" => by_agent(&payload).and_then(|body| {
                remote.settings(capability::AGENT_NEW_CHAT, route::NEW_CHAT, body, decode_remote_new_chat)
            }),
            "agent:admin:update-new-chat" => inputs::update_agent_new_chat(&payload).and_then(|body| {
                remote.settings(capability::AGENT_NEW_CHAT, route::NEW_CHAT_UPDATE, body, decode_remote_new_chat)
            }),
            "agent:admin:get-plan-card" => by_agent(&payload).and_then(|body| {
                remote.settings(capability::AGENT_PLAN_CARD, route::PLAN_CARD, body, decode_plan_card)
            }),
            "agent:admin:update-plan-card" => inputs::update_agent_plan_card(&payload).and_then(|body| {
                remote.settings(capability::AGENT_PLAN_CARD, route::PLAN_CARD_UPDATE, body, decode_plan_card)
            }),
            "agent:admin:get-builtin-memory" => by_agent(&payload).and_then(|body| {
                remote.settings(capability::AGENT_BUILTIN_MEMORY, route::BUILTIN_MEMORY, body, decode_builtin_memory)
            }),
            "agent:admin:update-builtin-memory" => inputs::update_agent_builtin_memory(&payload).and_then(|body| {
                let path = route::BUILTIN_MEMORY_UPDATE;
                remote.settings(capability::AGENT_BUILTIN_MEMORY, path, body, decode_builtin_memory)
            }),
            "agent:admin:get-fast-mode" => agent_id(&payload).and_then(|id| remote.fast_mode(&id, None)),
            "agent:admin:update-fast-mode" => inputs::update_agent_fast_mode(&payload).and_then(|update| {
                let id = update["agentId"].as_str().unwrap_or_default().to_owned();
                remote.fast_mode(&id, Some(&update))
            }),
            "agent:admin:get-agent-defaults" => {
                remote.settings(capability::AGENT_DEFAULTS, route::DEFAULTS, json!({}), decode_defaults_overview)
            }
            "agent:admin:update-agent-defaults" => inputs::update_agent_defaults(&payload).and_then(|body| {
                remote.settings(capability::AGENT_DEFAULTS, route::DEFAULTS_UPDATE, body, decode_defaults_overview)
            }),
            "agent:admin:set-agent-default-choice" => inputs::set_agent_default_choice(&payload).and_then(|body| {
                remote.settings(capability::AGENT_DEFAULTS, route::DEFAULTS_CHOICE, body, decode_defaults_overview)
            }),
            "agent:admin:get-browser-computer-sharing" => {
                Ok(wait(servers.browser_computer_sharing(&server)).unwrap_or(Value::Null))
            }
            "agent:admin:set-browser-computer-sharing" => inputs::browser_computer_sharing(&payload)
                .and_then(|sharing| Ok(wait(servers.set_browser_computer_sharing(&server, sharing)).map(|()| Value::Null)?)),
            "agent:admin:get-settings" => by_agent(&payload).and_then(|body| {
                let refusal = texts::AGENT_SETTINGS_LOCAL_ONLY;
                remote.checked(capability::AGENT_ADMIN, refusal, route::AGENT_ADMIN_SETTINGS, body, decode_admin_settings)
            }),
            "agent:admin:update-settings" => inputs::update_agent_admin_settings(&payload).and_then(|body| {
                let refusal = texts::AGENT_SETTINGS_LOCAL_ONLY;
                remote.checked(capability::AGENT_ADMIN, refusal, route::AGENT_ADMIN_UPDATE, body, decode_admin_settings)
            }),
            "agent:admin:list-browser-profiles" => {
                remote.settings(capability::BROWSER_PROFILES, route::BROWSER_PROFILES, json!({}), decode_profile_list)
            }
            "agent:admin:create-browser-profile" => browser::profile_name(&payload).and_then(|name| {
                let path = route::BROWSER_PROFILES_CREATE;
                remote.settings(capability::BROWSER_PROFILES, path, json!({ "name": name }), decode_profile_summary)
            }),
            "agent:admin:edit-browser-profile" => browser::update_profile(&payload).and_then(|body| {
                let path = route::BROWSER_PROFILES_UPDATE;
                remote.settings(capability::BROWSER_PROFILES, path, body, decode_profile_summary)
            }),
            "agent:admin:clear-browser-data" => browser::clear_data(&payload).and_then(|body| {
                remote.settings(capability::BROWSER_PROFILES, route::BROWSER_PROFILES_CLEAR, body, accept_empty)
            }),
            "agent:admin:delete-browser-profile" => browser::profile_id(&payload).and_then(|id| {
                let body = json!({ "profileId": id });
                remote.settings(capability::BROWSER_PROFILES, route::BROWSER_PROFILES_DELETE, body, accept_empty)
            }),
            "agent:admin:get-browser-profile" => by_agent(&payload).and_then(|body| {
                let path = route::AGENT_BROWSER_PROFILE;
                remote.settings(capability::BROWSER_PROFILES, path, body, decode_agent_browser_profile)
            }),
            "agent:admin:update-browser-profile" => browser::update_agent_profile(&payload).and_then(|body| {
                let path = route::AGENT_BROWSER_PROFILE_UPDATE;
                remote.settings(capability::BROWSER_PROFILES, path, body, decode_agent_browser_profile)
            }),
            "agent:admin:list-browser-proxies" => {
                if remote.supports(capability::BROWSER_PROXIES) {
                    remote.post(route::BROWSER_PROXIES, json!({}), decode_proxy_list)
                } else {
                    Ok(Value::Null)
                }
            }
            "agent:admin:save-browser-proxy" => browser::save_proxy(&payload).and_then(|body| {
                remote.settings(capability::BROWSER_PROXIES, route::BROWSER_PROXIES_SAVE, body, decode_proxy_summary)
            }),
            "agent:admin:delete-browser-proxy" => browser::delete_proxy(&payload).and_then(|body| {
                remote.settings(capability::BROWSER_PROXIES, route::BROWSER_PROXIES_DELETE, body, accept_empty)
            }),
            "agent:admin:set-browser-profile-proxy" => browser::set_profile_proxy(&payload).and_then(|body| {
                remote.settings(capability::BROWSER_PROXIES, route::BROWSER_PROFILE_PROXY, body, accept_empty)
            }),
            "agent:admin:list-browser-tab-profiles" => {
                if remote.supports(capability::BROWSER_PROFILES) {
                    remote.post(route::BROWSER_TAB_PROFILES, json!({}), decode_host_tab_profiles)
                } else {
                    Ok(json!([]))
                }
            }
            "agent:admin:list-skills" => by_agent(&payload).and_then(|body| {
                let refusal = texts::SKILLS_LOCAL_ONLY;
                remote.checked(capability::SKILLS_ADMIN, refusal, route::SKILLS_LIST, body, decode_installed_skills)
            }),
            "agent:admin:install-skill" => catalog::install_skill(&payload).and_then(|body| {
                let refusal = texts::SKILLS_LOCAL_ONLY;
                remote.checked(capability::SKILLS_ADMIN, refusal, route::SKILLS_INSTALL, body, decode_installed_skill)
            }),
            "agent:admin:uninstall-skill" => catalog::uninstall_skill(&payload).and_then(|body| {
                remote.checked(capability::SKILLS_ADMIN, texts::SKILLS_LOCAL_ONLY, route::SKILLS_UNINSTALL, body, accept_empty)
            }),
            "agent:admin:set-skill-enabled" => catalog::set_skill_enabled(&payload).and_then(|body| {
                let (refusal, path) = (texts::SKILLS_LOCAL_ONLY, route::SKILLS_SET_ENABLED);
                remote.checked(capability::SKILLS_ADMIN, refusal, path, body, decode_installed_skill)
            }),
            "agent:admin:read-github-skills" => catalog::github_link(&payload).and_then(|link| {
                let (refusal, path, body) = (texts::GITHUB_HOST_TOO_OLD, route::GITHUB_SKILLS_READ, json!({ "link": link }));
                remote.checked(capability::GITHUB_SKILLS, refusal, path, body, decode_github_skill_source)
            }),
            "agent:admin:add-marketplace-agent" => catalog::marketplace_installation(&payload).and_then(|input| {
                let body = marketplace_body(&input);
                match input.agent_id {
                    None => {
                        let (refusal, path) = (texts::ADD_LOCAL_ONLY, route::INSTALL_MARKETPLACE);
                        remote.checked(capability::AGENT_INSTALL, refusal, path, body, decode_added_agent)
                    }
                    Some(_) => {
                        let (refusal, path) = (texts::JOINED_SERVER_UPDATE, route::UPDATE_MARKETPLACE);
                        remote.checked(capability::AGENT_UPDATE, refusal, path, body, decode_added_agent)
                    }
                }
            }),
            "agent:admin:add-template-agent" => catalog::template_installation(&payload).and_then(|input| {
                let body = json!({
                    "templateId": input.template_id,
                    "timezone": input.timezone,
                    "expectedUpdatedAt": input.expected_updated_at,
                });
                let (refusal, path) = (texts::ADD_LOCAL_ONLY, route::INSTALL_TEMPLATE);
                remote.checked(capability::AGENT_INSTALL, refusal, path, body, decode_added_agent)
            }),
            "agent:admin:preview-template" => by_agent(&payload).and_then(|body| {
                let (refusal, path) = (texts::AGENT_PUBLISH_UNSUPPORTED, route::TEMPLATE_PREVIEW);
                remote.checked(capability::AGENT_PUBLISH, refusal, path, body, decode_template_preview)
            }),
            "agent:admin:publish-template" => catalog::template_publication(&payload).and_then(|input| {
                use base64::Engine as _;
                let card = input
                    .card
                    .filter(|card| card.len() <= AGENT_PUBLISH_IMAGE_BYTES)
                    .map(|card| base64::engine::general_purpose::STANDARD.encode(card));
                let body = json!({ "agentId": input.agent_id, "card": card });
                let (refusal, path) = (texts::AGENT_PUBLISH_UNSUPPORTED, route::TEMPLATE_PUBLISH);
                remote.checked(capability::AGENT_PUBLISH, refusal, path, body, decode_template_publication)
            }),
            "agent:admin:unpublish-template" => by_agent(&payload).and_then(|body| {
                let (refusal, path) = (texts::AGENT_PUBLISH_UNSUPPORTED, route::TEMPLATE_UNPUBLISH);
                remote.checked(capability::AGENT_PUBLISH, refusal, path, body, accept_empty)
            }),
            "agent:instructions:read" => by_agent(&payload).and_then(|body| {
                let refusal = texts::AGENT_INSTRUCTIONS_UNSUPPORTED;
                remote.checked(capability::AGENT_INSTRUCTIONS, refusal, route::INSTRUCTIONS, body, decode_instructions)
            }),
            "agent:instructions:save" => {
                inputs::save_agent_instructions(&payload).and_then(|(agent_id, text, expected)| {
                    let body = json!({ "agentId": agent_id, "text": text, "expected": expected });
                    let (refusal, path) = (texts::AGENT_INSTRUCTIONS_UNSUPPORTED, route::INSTRUCTIONS_SAVE);
                    remote.checked(capability::AGENT_INSTRUCTIONS, refusal, path, body, decode_instructions)
                })
            }
            "replies:get-rule" => remote.replies(capability::REPLY_RULE, route::REPLY_RULE, json!({}), decode_reply_rule),
            "replies:set-rule" => inputs::reply_rule_settings(&payload).and_then(|body| {
                remote.replies(capability::REPLY_RULE, route::REPLY_RULE_UPDATE, body, decode_reply_rule)
            }),
            "replies:get-working-style" => {
                remote.replies(capability::WORKING_STYLE, route::WORKING_STYLE, json!({}), decode_working_style)
            }
            "replies:set-working-style" => inputs::working_style_settings(&payload).and_then(|body| {
                remote.replies(capability::WORKING_STYLE, route::WORKING_STYLE_UPDATE, body, decode_working_style)
            }),
            "replies:get-thread-opening" => {
                remote.replies(capability::THREAD_OPENING, route::THREAD_OPENING, json!({}), decode_thread_opening)
            }
            "replies:set-thread-opening" => inputs::thread_opening_settings(&payload).and_then(|body| {
                remote.replies(capability::THREAD_OPENING, route::THREAD_OPENING_UPDATE, body, decode_thread_opening)
            }),
            "replies:read-turn-steps" => inputs::turn_step_details(&payload).and_then(|(agent_id, turn_id)| {
                let body = json!({ "agentId": agent_id, "turnId": turn_id });
                remote.replies(capability::TURN_STEP_DETAILS, route::TURN_STEP_DETAILS, body, decode_turn_step_details)
            }),
            _ => return None,
        })
    }
}

// ---- speed and fast mode (ipc-agent-admin.ts) ----------------------------------------------------------------------

/// `agentSpeed(update)` of an `UpdateAgentFastModeInput` (its `fastMode` is a boolean).
fn agent_speed(update: &Value) -> &'static str {
    if update["fastMode"] != Value::Bool(true) {
        "standard"
    } else if update.get("ultrafast") == Some(&Value::Bool(true)) {
        "ultrafast"
    } else {
        "fast"
    }
}

/// `agentFastModeSettings({ speed })`.
fn fast_mode_settings(settings: &Value) -> Value {
    match settings["speed"].as_str() {
        None => json!({ "fastMode": null }),
        Some("ultrafast") => json!({ "fastMode": true, "ultrafast": true }),
        Some(speed) => json!({ "fastMode": speed != "standard" }),
    }
}

// ---- the answer decoders -------------------------------------------------------------------------------------------

type Decoded = Result<Value, String>;

fn refused(label: &str) -> Decoded {
    Err(format!("Invalid {label}."))
}

/// `guardedDecoder(guard, label)`: the answer itself when the guard accepts it.
fn guarded(value: &Value, accepted: bool, label: &str) -> Decoded {
    if accepted { Ok(value.clone()) } else { refused(label) }
}

fn is_flag(value: Option<&Value>) -> bool {
    boolean(value).is_some()
}

/// `isAgentAccess`.
fn is_agent_access(value: Option<&Value>) -> bool {
    one_of(&inputs::AGENT_ACCESS_MODES, value).is_some()
}

/// `decodeAgentHostSettingsFromHost` (`isAgentHostSettings`).
fn decode_host_settings(value: &Value) -> Decoded {
    let accepted = record(value).is_some_and(|settings| {
        is_flag(settings.get("computerUse"))
            && is_flag(settings.get("allowAutomation"))
            && (settings.get("busyMessageMode") == Some(&Value::Null)
                || busy_message_mode(settings.get("busyMessageMode")).is_some())
            && busy_message_mode(settings.get("defaultBusyMessageMode")).is_some()
    });
    guarded(value, accepted, "agent host settings response")
}

/// `isAgentUsageLimitReturn`.
fn is_usage_limit_return(value: &Value) -> bool {
    inputs::is_agent_model_choice(value)
        && one_of(&AGENT_REASONING_EFFORTS, value.get("reasoningEffort")).is_some()
        && value.get("cause").is_none_or(Value::is_string)
        && value.get("fastMode").is_none_or(Value::is_boolean)
        && value.get("ultrafast").is_none_or(Value::is_boolean)
}

/// `decodeAgentBackupModelSettings`: a copy of the known fields.
fn decode_backup_model_settings(value: &Value) -> Decoded {
    const LABEL: &str = "backup models";
    let Some(settings) = record(value) else { return refused(LABEL) };
    let back = settings.get("usageLimitReturn");
    let usage_limit_return = match back {
        Some(Value::Null) => Value::Null,
        Some(back) if is_usage_limit_return(back) => {
            let mut copy = inputs::copy_model_choice(back.as_object().expect("a record"));
            copy["reasoningEffort"] = back["reasoningEffort"].clone();
            copy
        }
        _ => return refused(LABEL),
    };
    let Ok(backup_models) = inputs::decode_backup_models(settings.get("backupModels")) else { return refused(LABEL) };
    Ok(json!({ "backupModels": backup_models, "usageLimitReturn": usage_limit_return }))
}

/// A record with one boolean field, copied (`decodeRemoteAgentNewChatSettings`, `decodeAgentPlanCardSettings`,
/// `decodeAgentBuiltinMemorySettings`).
fn one_flag(value: &Value, field: &str, label: &str) -> Decoded {
    match record(value).and_then(|settings| boolean(settings.get(field))) {
        Some(on) => {
            let mut copy = Map::new();
            copy.insert(field.to_owned(), json!(on));
            Ok(Value::Object(copy))
        }
        None => refused(label),
    }
}

fn decode_remote_new_chat(value: &Value) -> Decoded {
    one_flag(value, "allowNewChat", "remote new chat setting")
}

fn decode_plan_card(value: &Value) -> Decoded {
    one_flag(value, "quickAcknowledgement", "plan card setting")
}

fn decode_builtin_memory(value: &Value) -> Decoded {
    one_flag(value, "memory", "memory setting")
}

/// `decodeAgentSpeedSettings`: `{ speed }`.
fn decode_speed_settings(value: &Value) -> Decoded {
    let speed = record(value).and_then(|settings| match settings.get("speed") {
        Some(Value::Null) => Some(Value::Null),
        speed => one_of(&["standard", "fast", "ultrafast"], speed).map(|speed| json!(speed)),
    });
    match speed {
        Some(speed) => Ok(json!({ "speed": speed })),
        None => refused("speed setting"),
    }
}

/// `decodeRemoteAgentFastModeSettings`: `{ fastMode }`.
fn decode_remote_fast_mode(value: &Value) -> Decoded {
    match record(value).and_then(|settings| settings.get("fastMode")) {
        Some(fast) if fast.is_null() || fast.is_boolean() => Ok(json!({ "fastMode": fast })),
        _ => refused("remote fast mode setting"),
    }
}

/// `decodeOwnFlag`.
fn own_flag(value: Option<&Value>) -> Option<Value> {
    match value {
        Some(flag) if flag.is_null() || flag.is_boolean() => Some(flag.clone()),
        _ => None,
    }
}

/// `decodeAgentDefaultsOverview`: a copy of the known fields.
fn decode_defaults_overview(value: &Value) -> Decoded {
    const LABEL: &str = "agent defaults";
    let Some(overview) = record(value) else { return refused(LABEL) };
    let defaults = overview.get("defaults").and_then(Value::as_object);
    let is_defaults = defaults.is_some_and(|defaults| {
        AGENT_DEFAULT_KEYS.iter().all(|key| is_flag(defaults.get(*key)))
            && defaults.get("planStartAfterMs").is_some_and(inputs::is_plan_start_after_ms)
            && defaults.get("automationRunsPerHour").is_some_and(inputs::is_automation_runs_per_hour)
            && is_flag(defaults.get("commitCoAuthor"))
    });
    let (Some(defaults), true, Some(mode), Some(agents)) = (
        defaults,
        is_defaults,
        busy_message_mode(overview.get("busyMessageMode")),
        overview.get("agents").and_then(Value::as_array),
    ) else {
        return refused(LABEL);
    };
    let mut copied = Vec::with_capacity(agents.len());
    for agent in agents {
        let Some(agent) = record(agent) else { return refused(LABEL) };
        let Some(id) = identifier(agent.get("agentId")) else { return refused(LABEL) };
        let busy = agent.get("busyMessageMode");
        if busy != Some(&Value::Null) && busy_message_mode(busy).is_none() {
            return refused(LABEL);
        }
        let (Some(automation), Some(new_chat), Some(acknowledgement)) = (
            own_flag(agent.get("allowAutomation")),
            own_flag(agent.get("allowNewChat")),
            own_flag(agent.get("quickAcknowledgement")),
        ) else {
            return refused(LABEL);
        };
        copied.push(json!({
            "agentId": id,
            "allowAutomation": automation,
            "allowNewChat": new_chat,
            "quickAcknowledgement": acknowledgement,
            "busyMessageMode": busy,
        }));
    }
    let field = |key: &str| defaults.get(key).cloned().unwrap_or(Value::Null);
    Ok(json!({
        "defaults": {
            "allowAutomation": field("allowAutomation"),
            "allowNewChat": field("allowNewChat"),
            "quickAcknowledgement": field("quickAcknowledgement"),
            "planStartAfterMs": field("planStartAfterMs"),
            "automationRunsPerHour": field("automationRunsPerHour"),
            "commitCoAuthor": field("commitCoAuthor"),
        },
        "busyMessageMode": mode,
        "agents": copied,
    }))
}

/// `decodeAgentAdminSettings` (`isAgentAdminSettings`).
fn decode_admin_settings(value: &Value) -> Decoded {
    let accepted = record(value).is_some_and(|settings| {
        is_agent_access(settings.get("access"))
            && is_flag(settings.get("autoApprove"))
            && is_flag(settings.get("autoApproveLocked"))
    });
    guarded(value, accepted, "agent settings response")
}

/// `decodeRemoteAgentInstructionsFile` (`isAgentInstructionsFile`).
fn decode_instructions(value: &Value) -> Decoded {
    let accepted = record(value).is_some_and(|file| {
        one_of(&["AGENTS.md", "CLAUDE.md"], file.get("fileName")).is_some()
            && is_flag(file.get("exists"))
            && bounded_string(file.get("text"), AGENT_INSTRUCTIONS_READ_LIMIT).is_some()
    });
    guarded(value, accepted, "remote agent instructions")
}

/// `decodeReplyRuleFromHost` (`isReplyRuleSettings`).
fn decode_reply_rule(value: &Value) -> Decoded {
    let accepted =
        record(value).is_some_and(|settings| nullable_bounded_string(settings.get("rule"), REPLY_RULE_LIMIT).is_some());
    guarded(value, accepted, "reply rule response")
}

/// `decodeWorkingStyleFromHost` (`isWorkingStyleSettings`).
fn decode_working_style(value: &Value) -> Decoded {
    let accepted = record(value)
        .is_some_and(|settings| nullable_bounded_string(settings.get("style"), WORKING_STYLE_LIMIT).is_some());
    guarded(value, accepted, "working style response")
}

fn decode_thread_opening(value: &Value) -> Decoded {
    let accepted =
        record(value).is_some_and(|settings| one_of(inputs::THREAD_OPENINGS, settings.get("opening")).is_some());
    guarded(value, accepted, "thread opening response")
}

/// `TURN_STEP_DETAIL_LIMITS`.
mod turn_limits {
    pub const INPUT: usize = 2_000;
    pub const OUTPUT: usize = 8_000;
    pub const DIFF: usize = 16_000;
    pub const DIFF_FILES: usize = 8;
    pub const PATH: usize = 500;
    pub const STEPS: usize = 500;
}

/// `isTruncatedMark`: absent or `true`.
fn is_truncated_mark(value: Option<&Value>) -> bool {
    value.is_none_or(|mark| mark == &Value::Bool(true))
}

/// `value === undefined || isBoundedString(value, maximum)`.
fn optional_bounded(value: Option<&Value>, maximum: usize) -> bool {
    value.is_none() || bounded_string(value, maximum).is_some()
}

/// `isTurnStepDetail`.
fn is_turn_step_detail(value: &Value) -> bool {
    record(value).is_some_and(|step| {
        identifier(step.get("stepId")).is_some()
            && optional_bounded(step.get("input"), turn_limits::INPUT)
            && is_truncated_mark(step.get("inputTruncated"))
            && optional_bounded(step.get("output"), turn_limits::OUTPUT)
            && is_truncated_mark(step.get("outputTruncated"))
            && step.get("diffs").is_none_or(|diffs| {
                diffs.as_array().is_some_and(|diffs| {
                    diffs.len() <= turn_limits::DIFF_FILES
                        && diffs.iter().all(|diff| {
                            record(diff).is_some_and(|diff| {
                                bounded_string(diff.get("path"), turn_limits::PATH).is_some()
                                    && bounded_string(diff.get("diff"), turn_limits::DIFF).is_some()
                                    && is_truncated_mark(diff.get("truncated"))
                            })
                        })
                })
            })
    })
}

/// `decodeTurnStepDetailsFromHost` (`isTurnStepDetails`).
fn decode_turn_step_details(value: &Value) -> Decoded {
    let accepted = record(value).is_some_and(|details| {
        identifier(details.get("turnId")).is_some()
            && details.get("steps").and_then(Value::as_array).is_some_and(|steps| {
                steps.len() <= turn_limits::STEPS && steps.iter().all(is_turn_step_detail)
            })
    });
    guarded(value, accepted, "turn step details response")
}

// ---- browser profiles and proxies (ipc-browser-profiles.ts, ipc-browser-proxies.ts) -------------------------------

/// `acceptEmpty`: any answer, the result is `undefined` (null).
fn accept_empty(_value: &Value) -> Decoded {
    Ok(Value::Null)
}

/// `integerInRange(value, minimum, maximum)` for a JSON number.
fn integer_in_range(value: Option<&Value>, minimum: f64, maximum: f64) -> Option<f64> {
    let number = value?.as_f64()?;
    (number.fract() == 0.0 && number >= minimum && number <= maximum).then_some(number)
}

/// A list of `isBrowserProfileId` texts, copied.
fn profile_ids(value: Option<&Value>) -> Option<Value> {
    let ids = value?.as_array()?;
    ids.iter().all(|id| inputs::hex_id(Some(id)).is_some()).then(|| Value::Array(ids.clone()))
}

/// `decodeBrowserProfileSummary`: a copy, the name trimmed.
fn profile_summary(value: &Value) -> Option<Value> {
    let profile = record(value)?;
    let id = inputs::hex_id(profile.get("id"))?;
    let name = browser_profile_name(profile.get("name"))?;
    let hue = avatar_hue(profile.get("hue"))?;
    let agent_ids = profile.get("agentIds")?.as_array()?;
    if !agent_ids.iter().all(|id| identifier(Some(id)).is_some()) {
        return None;
    }
    integer_in_range(profile.get("tabCount"), 0.0, 9_007_199_254_740_991.0)?;
    Some(json!({ "id": id, "name": name, "hue": hue, "agentIds": agent_ids, "tabCount": profile["tabCount"] }))
}

fn decode_profile_summary(value: &Value) -> Decoded {
    profile_summary(value).map_or_else(|| refused("browser profile"), Ok)
}

/// `decodeBrowserProfileList`.
fn decode_profile_list(value: &Value) -> Decoded {
    const LABEL: &str = "browser profiles";
    let Some(list) = record(value) else { return refused(LABEL) };
    let (Some(profiles), Some(shared)) =
        (list.get("profiles").and_then(Value::as_array), list.get("sharedAgentIds").and_then(Value::as_array))
    else {
        return refused(LABEL);
    };
    if profiles.len() > BROWSER_PROFILE_LIMIT || !shared.iter().all(|id| identifier(Some(id)).is_some()) {
        return refused(LABEL);
    }
    let Some(profiles) = profiles.iter().map(profile_summary).collect::<Option<Vec<_>>>() else {
        return refused("browser profile");
    };
    Ok(json!({ "profiles": profiles, "sharedAgentIds": shared }))
}

/// `decodeAgentBrowserProfile`.
fn decode_agent_browser_profile(value: &Value) -> Decoded {
    inputs::agent_browser_profile(Some(value)).map_err(|failure| failure.message)
}

/// `decodeHostBrowserTabProfiles`: `decodeBrowserTabProfiles(value.tabs)`.
fn decode_host_tab_profiles(value: &Value) -> Decoded {
    let Some(tabs) = record(value).and_then(|value| value.get("tabs")).and_then(Value::as_array) else {
        return refused("browser tab profiles");
    };
    let mut decoded = Vec::with_capacity(tabs.len());
    for tab in tabs {
        let Some((entry, tab_id)) = record(tab).and_then(|entry| Some((entry, identifier(entry.get("tabId"))?)))
        else {
            return refused("browser tab profile");
        };
        if entry.get("name") == Some(&Value::Null) && entry.get("hue") == Some(&Value::Null) {
            decoded.push(json!({ "tabId": tab_id, "name": null, "hue": null }));
            continue;
        }
        let (Some(name), Some(hue)) = (browser_profile_name(entry.get("name")), avatar_hue(entry.get("hue"))) else {
            return refused("browser tab profile");
        };
        decoded.push(json!({ "tabId": tab_id, "name": name, "hue": hue }));
    }
    Ok(Value::Array(decoded))
}

/// `isBrowserProxyFailure` or null.
fn proxy_failure(value: Option<&Value>) -> bool {
    value == Some(&Value::Null) || one_of(&["unreachable", "signIn"], value).is_some()
}

/// `decodeBrowserProxySummary`: a copy of the known fields.
fn proxy_summary(value: &Value) -> Option<Value> {
    let proxy = record(value)?;
    let id = inputs::hex_id(proxy.get("id"))?;
    let scheme = one_of(&["socks5", "http", "https"], proxy.get("scheme"))?;
    let host = proxy.get("host")?.as_str().filter(|host| address::proxy_host(host))?;
    integer_in_range(proxy.get("port"), 1.0, 65_535.0)?;
    let username = proxy.get("username")?;
    if !username.is_null() && bounded_string(Some(username), BROWSER_PROXY_ADDRESS_MAX).is_none() {
        return None;
    }
    let has_password = boolean(proxy.get("hasPassword"))?;
    let profiles = profile_ids(proxy.get("profileIds"))?;
    proxy_failure(proxy.get("failure")).then(|| {
        json!({
            "id": id, "scheme": scheme, "host": host, "port": proxy["port"], "username": username,
            "hasPassword": has_password, "profileIds": profiles, "failure": proxy["failure"],
        })
    })
}

fn decode_proxy_summary(value: &Value) -> Decoded {
    proxy_summary(value).map_or_else(|| refused("browser proxy"), Ok)
}

/// `decodeBrowserProxyComputer`: a copy of the known fields.
fn proxy_computer(value: &Value) -> Option<Value> {
    const MEMBER_ID_MAX: usize = 255;
    const MEMBER_NAME_MAX: usize = 255;
    let computer = record(value)?;
    let id = inputs::hex_id(computer.get("id"))?;
    let member_id = bounded_string(computer.get("memberId"), MEMBER_ID_MAX).filter(|id| !id.is_empty())?;
    let name = computer.get("name")?;
    if !name.is_null() && bounded_string(Some(name), MEMBER_NAME_MAX).is_none() {
        return None;
    }
    let (online, mine) = (boolean(computer.get("online"))?, boolean(computer.get("mine"))?);
    let profiles = profile_ids(computer.get("profileIds"))?;
    proxy_failure(computer.get("failure")).then(|| {
        json!({
            "id": id, "memberId": member_id, "name": name, "online": online, "mine": mine, "profileIds": profiles,
            "failure": computer["failure"],
        })
    })
}

/// `decodeBrowserProxyList`.
fn decode_proxy_list(value: &Value) -> Decoded {
    let lists = record(value).and_then(|list| {
        let proxies = list.get("proxies")?.as_array()?;
        let computers = list.get("computers")?.as_array()?;
        (proxies.len() <= BROWSER_PROXY_LIMIT && computers.len() <= BROWSER_PROXY_LIMIT).then_some((proxies, computers))
    });
    let Some((proxies, computers)) = lists else { return refused("browser proxies") };
    let proxies = proxies.iter().map(proxy_summary).collect::<Option<Vec<_>>>();
    let computers = computers.iter().map(proxy_computer).collect::<Option<Vec<_>>>();
    match (proxies, computers) {
        (Some(proxies), Some(computers)) => Ok(json!({ "proxies": proxies, "computers": computers })),
        _ => refused("browser proxy"),
    }
}

// ---- skills (ipc-skills.ts, ipc-github-skills.ts) ------------------------------------------------------------------

/// `SKILL_DESCRIPTION_MAX_LENGTH`.
const SKILL_DESCRIPTION_MAX: usize = 1024;

/// `isSkillNote`: a text of 1 to 1024 UTF-16 units.
fn skill_note(value: Option<&Value>) -> Option<&str> {
    bounded_string(value, SKILL_DESCRIPTION_MAX).filter(|note| !note.is_empty())
}

/// One item of `decodeInstalledSkills`: the known fields, the optional ones only when valid.
fn installed_skill(value: &Value) -> Option<Value> {
    let skill = record(value)?;
    let text = |field: &str| skill.get(field).and_then(Value::as_str);
    let number = |field: &str| skill.get(field).filter(|value| value.is_number()).cloned();
    let state = one_of(&["installed", "update-available", "modified", "needs-repair"], skill.get("state"))?;
    let mut out = Map::new();
    out.insert("skillId".into(), json!(text("skillId")?));
    out.insert("slug".into(), json!(text("slug")?));
    out.insert("name".into(), json!(text("name")?));
    out.insert("installedVersion".into(), number("installedVersion")?);
    out.insert("availableVersion".into(), number("availableVersion")?);
    out.insert("state".into(), json!(state));
    if let Some(enabled) = boolean(skill.get("enabled")) {
        out.insert("enabled".into(), json!(enabled));
    }
    if let Some(origin) = one_of(&["marketplace", "managed", "local", "workspace"], skill.get("origin")) {
        out.insert("origin".into(), json!(origin));
    }
    // `optionalSkillDescription`: trimmed, kept when 1 to 1024 units.
    if let Some(description) = text("description").map(codebot_runtime::js_text::js_trim)
        && !description.is_empty()
        && codebot_runtime::js_text::utf16_len(description) <= SKILL_DESCRIPTION_MAX
    {
        out.insert("description".into(), json!(description));
    }
    for note in ["location", "problem"] {
        if let Some(text) = skill_note(skill.get(note)) {
            out.insert(note.into(), json!(text));
        }
    }
    Some(Value::Object(out))
}

/// `decodeInstalledSkills`.
fn decode_installed_skills(value: &Value) -> Decoded {
    let Some(list) = value.as_array() else { return refused("installed skill list") };
    list.iter().map(installed_skill).collect::<Option<Vec<_>>>().map_or_else(|| refused("installed skill"), |skills| Ok(Value::Array(skills)))
}

/// `decodeRemoteInstalledSkill`: `decodeInstalledSkills([value])[0]`.
fn decode_installed_skill(value: &Value) -> Decoded {
    installed_skill(value).map_or_else(|| refused("installed skill"), Ok)
}

/// `GITHUB_SKILLS_PER_LINK`, `GITHUB_SKILL_INSTRUCTIONS_MAX_LENGTH`.
const GITHUB_SKILLS_PER_LINK: usize = 100;
const GITHUB_SKILL_INSTRUCTIONS_MAX: usize = 128 * 1024;

/// `COMMIT`: 40 lower-case hex digits.
fn is_commit(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `decodeGithubSkill`.
fn github_skill(value: &Value) -> Option<Value> {
    let skill = record(value)?;
    let text = |field: &str| skill.get(field).and_then(Value::as_str);
    let id = text("id")?;
    codebot_services::skill_lock::parse_github_skill_id(id)?;
    let instructions = bounded_string(skill.get("instructions"), GITHUB_SKILL_INSTRUCTIONS_MAX)?;
    let files = skill.get("files")?.as_array()?;
    if !files.iter().all(Value::is_string) {
        return None;
    }
    Some(json!({
        "id": id, "path": text("path")?, "slug": text("slug")?, "name": text("name")?,
        "description": text("description")?, "instructions": instructions, "files": files,
    }))
}

/// `decodeGithubSkillSource` (`decodeGithubSkillSourceFromHost`).
fn decode_github_skill_source(value: &Value) -> Decoded {
    const LABEL: &str = "GitHub skills response";
    let source = record(value).and_then(|source| {
        let text = |field: &str| source.get(field).and_then(Value::as_str);
        let commit = text("commit").filter(|commit| is_commit(commit))?;
        let skills = source.get("skills")?.as_array().filter(|skills| skills.len() <= GITHUB_SKILLS_PER_LINK)?;
        let (owner, repo, committed_at, path) = (text("owner")?, text("repo")?, text("committedAt")?, text("path")?);
        let skills = skills.iter().map(github_skill).collect::<Option<Vec<_>>>()?;
        Some(json!({
            "owner": owner, "repo": repo, "commit": commit, "committedAt": committed_at, "path": path,
            "skills": skills,
        }))
    });
    source.map_or_else(|| refused(LABEL), Ok)
}

// ---- marketplace and templates (ipc-agent-admin.ts, ipc-agent-templates.ts) ---------------------------------------

/// `AGENT_PUBLISH_IMAGE_BYTES`: a larger share card is sent as `null`.
const AGENT_PUBLISH_IMAGE_BYTES: usize = 524_288;

/// `decodeHostAddedAgent`: `{ id: agentId, name }`.
fn decode_added_agent(value: &Value) -> Decoded {
    let added = record(value).and_then(|added| {
        Some(json!({ "id": identifier(added.get("agentId"))?, "name": added.get("name")?.as_str()? }))
    });
    added.map_or_else(|| refused("added agent"), Ok)
}

/// `decodeHostAgentTemplatePublication`: the share link made again on its origin.
fn decode_template_publication(value: &Value) -> Decoded {
    use codebot_app_catalog::templates::contract::{is_share_origin, is_template_id, share_url};
    let publication = record(value).and_then(|publication| {
        let template_id = publication.get("templateId")?.as_str().filter(|id| is_template_id(id))?;
        let link = publication.get("shareUrl")?.as_str()?;
        let published_at = publication.get("publishedAt")?.as_str()?;
        let origin = url::Url::parse(link).ok()?.origin().ascii_serialization();
        if !is_share_origin(&origin) {
            return None;
        }
        let link = share_url(template_id, &origin).ok()?;
        Some(json!({ "templateId": template_id, "shareUrl": link, "publishedAt": published_at }))
    });
    publication.map_or_else(|| refused("agent publication"), Ok)
}

/// `isAgentTemplateSkill`: a marketplace skill, or an embedded one with a slug, a name and its text.
fn is_template_skill(skill: &Value) -> bool {
    use codebot_catalog::agents::{TEMPLATE_SKILL_MARKDOWN_MAX, TEMPLATE_SKILL_NAME_MAX};
    use codebot_catalog::{js_len, skills::js_trim};
    let text = |key: &str| skill.get(key).and_then(Value::as_str);
    match text("kind") {
        Some("marketplace") => {
            ["skillId", "versionId", "slug", "name"].iter().all(|key| text(key).is_some())
                && skill.get("version").is_some_and(Value::is_number)
        }
        Some("embedded") => {
            let (Some(slug), Some(name), Some(markdown)) = (text("slug"), text("name"), text("markdown")) else {
                return false;
            };
            let slug_chars = slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            slug_chars
                && slug.len() <= 64
                && slug.chars().next().is_some_and(|c| c != '-')
                && !js_trim(name).is_empty()
                && js_len(name) <= TEMPLATE_SKILL_NAME_MAX
                && !js_trim(markdown).is_empty()
                && js_len(markdown) <= TEMPLATE_SKILL_MARKDOWN_MAX
        }
        _ => false,
    }
}

/// `isAgentTemplateRoutine`: a named routine with its instruction, `active` and a released schedule.
fn is_template_routine(routine: &Value) -> bool {
    use codebot_catalog::agents::{ROUTINE_INSTRUCTION_MAX, ROUTINE_NAME_MAX, is_released_routine_schedule};
    use codebot_catalog::{js_len, skills::js_trim};
    let text = |key: &str| routine.get(key).and_then(Value::as_str);
    let (Some(name), Some(instruction)) = (text("name"), text("instruction")) else { return false };
    !js_trim(name).is_empty()
        && js_len(name) <= ROUTINE_NAME_MAX
        && !js_trim(instruction).is_empty()
        && js_len(instruction) <= ROUTINE_INSTRUCTION_MAX
        && routine.get("active").is_some_and(Value::is_boolean)
        && is_released_routine_schedule(routine.get("schedule").unwrap_or(&Value::Null))
}

/// `decodeHostAvatarImage`: `null`, or a picture sent as base64 that is a real PNG, JPEG or WebP. The bytes go to the
/// window as a `Uint8Array` does (`codebot_app_catalog::bytes::encode`).
fn decode_host_avatar_image(value: &Value) -> Option<Value> {
    use base64::Engine as _;
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    if value.is_null() {
        return Some(Value::Null);
    }
    let image = record(value)?;
    let mime_type = image.get("mimeType")?.as_str()?;
    // `atob` is forgiving: it drops ASCII whitespace, takes missing padding and ignores the trailing bits.
    let data: String = image.get("data")?.as_str()?.chars().filter(|c| !matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r')).collect();
    let config = GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true);
    let bytes = GeneralPurpose::new(&base64::alphabet::STANDARD, config).decode(data).ok()?;
    codebot_app_catalog::skills::contract::is_valid_avatar_image(mime_type, &bytes)
        .then(|| json!({ "mimeType": mime_type, "bytes": codebot_app_catalog::bytes::encode(&bytes) }))
}

/// `decodeHostAgentTemplatePreview`: the agent as a template, its picture, last change, publication and skill error.
fn decode_template_preview(value: &Value) -> Decoded {
    let preview = record(value).and_then(|preview| {
        let text = |key: &str| preview.get(key).and_then(Value::as_str);
        let null_or_text = |key: &str| preview.get(key).is_some_and(|value| value.is_null() || value.is_string());
        let list = |key: &str, check: fn(&Value) -> bool| {
            preview.get(key).and_then(Value::as_array).is_some_and(|items| items.iter().all(check))
        };
        let valid = text("agentId").is_some()
            && text("name").is_some()
            && text("title").is_some()
            && text("description").is_some()
            && codebot_app_catalog::templates::contract::valid_avatar(value)
            && list("skills", is_template_skill)
            && list("routines", is_template_routine)
            && null_or_text("updatedAt")
            && null_or_text("skillsError");
        if !valid {
            return None;
        }
        let avatar_image = decode_host_avatar_image(preview.get("avatarImage")?)?;
        let publication = match preview.get("publication")? {
            Value::Null => Value::Null,
            publication => decode_template_publication(publication).ok()?,
        };
        let Value::Object(mut decoded) = codebot_app_catalog::templates::contract::to_snapshot(value) else {
            return None;
        };
        decoded.insert("agentId".to_owned(), preview["agentId"].clone());
        decoded.insert("avatarUrl".to_owned(), Value::Null);
        decoded.insert("avatarImage".to_owned(), avatar_image);
        decoded.insert("updatedAt".to_owned(), preview["updatedAt"].clone());
        decoded.insert("publication".to_owned(), publication);
        decoded.insert("skillsError".to_owned(), preview["skillsError"].clone());
        Some(Value::Object(decoded))
    });
    preview.map_or_else(|| refused("agent preview"), Ok)
}

/// The Team body of a marketplace install or update: the list of community skill updates the person confirmed
/// goes with it, or the host refuses the update again.
fn marketplace_body(input: &codebot_app_catalog::marketplace::contract::Installation) -> Value {
    let mut body = Map::new();
    body.insert("listingId".into(), json!(input.listing_id));
    if let Some(agent_id) = &input.agent_id {
        body.insert("agentId".into(), json!(agent_id));
    }
    body.insert("timezone".into(), json!(input.timezone));
    body.insert("receiptId".into(), json!(input.receipt_id));
    if !input.accept_skill_updates.is_empty() {
        body.insert("acceptSkillUpdates".into(), json!(input.accept_skill_updates));
    }
    Value::Object(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds_and_fast_mode_settings_convert_as_in_the_contracts() {
        assert_eq!(agent_speed(&json!({ "agentId": "a", "fastMode": false })), "standard");
        assert_eq!(agent_speed(&json!({ "agentId": "a", "fastMode": true })), "fast");
        assert_eq!(agent_speed(&json!({ "agentId": "a", "fastMode": true, "ultrafast": true })), "ultrafast");
        assert_eq!(fast_mode_settings(&json!({ "speed": null })), json!({ "fastMode": null }));
        assert_eq!(fast_mode_settings(&json!({ "speed": "standard" })), json!({ "fastMode": false }));
        assert_eq!(fast_mode_settings(&json!({ "speed": "fast" })), json!({ "fastMode": true }));
        assert_eq!(fast_mode_settings(&json!({ "speed": "ultrafast" })), json!({ "fastMode": true, "ultrafast": true }));
    }

    #[test]
    fn decoders_refuse_what_the_typescript_guards_refuse() {
        assert!(decode_turn_step_details(&json!({ "turnId": "t", "steps": [{ "stepId": "s", "inputTruncated": false }] })).is_err());
        assert!(decode_turn_step_details(&json!({ "turnId": "t", "steps": [{ "stepId": "s", "diffs": [] }] })).is_ok());
        assert!(decode_remote_fast_mode(&json!({})).is_err());
        assert!(decode_defaults_overview(&json!({
            "defaults": { "allowAutomation": true, "allowNewChat": false, "quickAcknowledgement": false,
                "planStartAfterMs": null, "automationRunsPerHour": 30, "commitCoAuthor": true },
            "busyMessageMode": "steer",
            "agents": [{ "agentId": "a1", "allowAutomation": null, "allowNewChat": true, "busyMessageMode": null }],
        }))
        .is_err());
    }

    #[test]
    fn marketplace_body_carries_the_confirmed_skill_updates_and_passes_the_wire_table() {
        let payload = json!({ "listingId": "l1", "agentId": "a1", "timezone": "UTC", "receiptId": "r1", "acceptSkillUpdates": ["s1", "s2"] });
        let body = marketplace_body(&catalog::marketplace_installation(&payload).ok().unwrap());
        assert_eq!(body["acceptSkillUpdates"], json!(["s1", "s2"]));
        for path in [route::UPDATE_MARKETPLACE, route::INSTALL_MARKETPLACE] {
            let mut body = body.clone();
            if path == route::INSTALL_MARKETPLACE {
                body.as_object_mut().unwrap().remove("agentId");
            }
            let codec = codebot_team::wire::route_codec(path).expect("codec");
            // The decoder keeps the confirmed list; it may drop a field the route does not know.
            let decoded = codec.decode_request(&body).unwrap_or_else(|e| panic!("{path}: {e}"));
            assert_eq!(decoded["acceptSkillUpdates"], json!(["s1", "s2"]), "{path}");
        }
        let plain = json!({ "listingId": "l1", "timezone": "UTC", "receiptId": "r1" });
        assert_eq!(marketplace_body(&catalog::marketplace_installation(&plain).ok().unwrap()), plain);
    }
}
