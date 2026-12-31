//! The renderer's `agentAdmin`, `replies` and `agentInstructions` channels, answered by the core in an app without a
//! TypeScript main process (the Tauri shell): the handlers of src/main/ipc/agent-admin-handlers.ts, reply-handlers.ts
//! and agent-instructions-handlers.ts with the services and stores they compose. Each channel takes the Electron payload
//! (the scoped ones `{ serverId, payload }`), decodes it with Electron's decoders and texts, does what the TypeScript
//! service does, sends the same events, and fails with Electron's message and reference (`fail.rs`). The group modules
//! (`channels::agent_admin`, `channels::replies`, `channels::agent_instructions`) register the channels.
//!
//! A call for another server goes to that server's Team API (`remote.rs`, the `remote` branches of the handlers) for
//! the channels in the groups' `remote` lists; the others refuse it ("Remote server not found.", as the Tauri shell
//! does before the core). The agent service and the server client are the shared ones of `codebot_app_services`, read
//! at each call.
//!
//! One instance serves the three groups: [`Prefs::shared`] (`channels::Context::shared`).
//!
//! Parity: `src/main/rust-bridge/prefs-parity.test.ts` runs the TypeScript handlers with their real stores and services
//! on temporary folders and records their results, errors, events and files in `tests/fixtures/prefs.json`;
//! `tests.rs` replays them.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use codebot_app_services::AppServices;
use codebot_bridge::protocol::{RpcError, code};
use codebot_bridge::server::Call;
use codebot_db::endpoints::MainDb;
use codebot_services::Cipher;
use codebot_workspace::desktop::Desktop;
use serde_json::{Value, json};

use crate::app_prefs::{AppPreferences, Damage, Kind, versioned};

pub mod agents;
pub mod approval;
pub mod browser_profiles;
pub mod catalog;
pub mod fail;
pub mod files;
pub mod inputs;
mod instructions;
pub mod agent_remote;
pub mod agent_remote_chat;
pub mod remote;
mod settings;
pub mod store;
pub mod texts;
pub mod turn_steps;

#[cfg(test)]
mod tests;

use agents::wait;
use fail::{Failure, Outcome};
use store::FileStore;

/// `REPLY_RULE_PREFERENCE_FILE` (reply-rule-preference-store.ts).
pub static REPLY_RULE: Kind = Kind {
    file: "codebot-reply-rule-v1.json",
    default: || json!({ "rule": null }),
    decode: |parsed| {
        let record = versioned(parsed, 1.0)?;
        let rule = inputs::nullable_bounded_string(record.get("rule"), inputs::REPLY_RULE_LIMIT)?;
        // An empty rule or an earlier default text follows the current default.
        Some(json!({ "rule": codebot_runtime::thread_lifecycle::provider::stored_reply_rule(rule) }))
    },
    damage: Damage::KeepDefaultIfMissingOrInvalid,
};

/// `WORKING_STYLE_PREFERENCE_FILE` (working-style-preference-store.ts).
pub static WORKING_STYLE: Kind = Kind {
    file: "codebot-working-style-v1.json",
    default: || json!({ "style": null }),
    decode: |parsed| {
        let record = versioned(parsed, 1.0)?;
        let style = inputs::nullable_bounded_string(record.get("style"), inputs::WORKING_STYLE_LIMIT)?;
        Some(json!({ "style": style }))
    },
    damage: Damage::KeepDefaultIfMissingOrInvalid,
};

pub static THREAD_OPENING: Kind = Kind {
    file: "codebot-agent-thread-opening-v1.json",
    default: || json!({ "opening": inputs::THREADS_WHEN_ASKED }),
    decode: |parsed| {
        let record = versioned(parsed, 1.0)?;
        let opening = inputs::one_of(inputs::THREAD_OPENINGS, record.get("opening"))?;
        Some(json!({ "opening": opening }))
    },
    damage: Damage::KeepDefaultIfMissingOrInvalid,
};

/// Sends an event to the renderer at once, from the blocking thread of the call (Electron sends them inside the
/// call, in this order, before the result).
pub type Emit<'a> = &'a dyn Fn(&'static str, Value);

pub struct Prefs {
    app: Arc<AppPreferences>,
    services: AppServices,
    reply_rule: FileStore,
    working_style: FileStore,
    thread_opening: FileStore,
    approval: approval::ApprovalAutomation,
    desktop: Arc<dyn Desktop>,
    /// `AgentDefaultsSettingsService`'s `updates` semaphore.
    defaults_updates: Mutex<()>,
    /// `AgentAdminSettingsService`'s `writes` semaphore.
    admin_writes: Mutex<()>,
    instruction_saves: instructions::PerKey,
    browser: browser_profiles::BrowserProfiles,
}

impl Prefs {
    /// The one instance of the app (`context.shared`), for the three groups and for the other services that read the
    /// approval, reply rule and working style preferences.
    pub fn shared(context: &crate::channels::Context) -> Arc<Self> {
        context.shared(|context| {
            // In the test mode nothing opens on the user's screen.
            let desktop: Arc<dyn Desktop> = if codebot_os::test_mode::on() {
                Arc::new(codebot_workspace::desktop::RecordingDesktop::default())
            } else {
                Arc::new(codebot_workspace::desktop::SystemDesktop)
            };
            let cipher = Arc::new(context.cipher(texts::SECRET_STORAGE_UNAVAILABLE));
            Self::with_parts(
                &context.user_data,
                Arc::clone(&context.preferences),
                context.services.clone(),
                desktop,
                Arc::clone(&context.db),
                cipher,
            )
        })
    }

    /// For tests: the app database of `folder` and a fake proxy password cipher.
    pub fn with_desktop(
        folder: &Path,
        app: Arc<AppPreferences>,
        services: AppServices,
        desktop: Arc<dyn Desktop>,
    ) -> Self {
        let db = Arc::new(MainDb::new(Some(folder.to_path_buf())));
        Self::with_parts(folder, app, services, desktop, db, Arc::new(codebot_services::FakeCipher { persist: true }))
    }

    pub fn with_parts(
        folder: &Path,
        app: Arc<AppPreferences>,
        services: AppServices,
        desktop: Arc<dyn Desktop>,
        db: Arc<MainDb>,
        cipher: Arc<dyn Cipher + Sync>,
    ) -> Self {
        Self {
            app,
            services,
            reply_rule: FileStore::new(&REPLY_RULE, folder),
            working_style: FileStore::new(&WORKING_STYLE, folder),
            thread_opening: FileStore::new(&THREAD_OPENING, folder),
            approval: approval::ApprovalAutomation::new(folder),
            desktop,
            defaults_updates: Mutex::new(()),
            admin_writes: Mutex::new(()),
            instruction_saves: instructions::PerKey::default(),
            browser: browser_profiles::BrowserProfiles::new(db, cipher),
        }
    }

    /// The browser's tab sessions for the browser profiles and proxies (`BrowserHost`); [`browser_profiles::NoSessions`]
    /// until a browser with tab sessions installs its own.
    pub fn install_browser(&self, sessions: Arc<dyn browser_profiles::BrowserSessions>) {
        self.browser.install(sessions);
    }

    /// `replyRule.rule()`, for the agent service.
    pub fn reply_rule(&self) -> Outcome<Value> {
        Ok(self.reply_rule.get()?.get("rule").cloned().unwrap_or(Value::Null))
    }

    /// `workingStyle.get().style`, for the agent service.
    pub fn working_style(&self) -> Outcome<Value> {
        Ok(self.working_style.get()?.get("style").cloned().unwrap_or(Value::Null))
    }

    pub fn threads_on_request(&self) -> bool {
        self.thread_opening.get().map_or(true, |saved| saved["opening"] != inputs::THREADS_WHEN_HELPFUL)
    }

    /// The approval store (`autoApproves`, `deleteAgent` for the agent service).
    pub fn approval(&self) -> &approval::ApprovalAutomation {
        &self.approval
    }

    /// `app:get-approval-automation`: `approvalAutomation.current()`.
    pub fn approval_automation(&self) -> Outcome<Value> {
        let known = agents::agent_ids(&self.services)?;
        Ok(self.approval.current(&known)?.to_json())
    }

    /// The path of the reply rule file (tests).
    pub fn reply_rule_path(&self) -> PathBuf {
        self.reply_rule.path().to_path_buf()
    }

    /// One channel, blocking (file work; the agent service calls wait on this thread). Unknown names are not answered
    /// (`None`).
    pub fn answer(&self, method: &str, params: &Value, emit: Emit<'_>) -> Option<Outcome<Value>> {
        use browser_profiles::parse as browser;
        use inputs::{scoped, scoped_query};
        if let Some(outcome) = self.answer_remote(method, params) {
            return Some(outcome);
        }
        let host = |kind: &str| scoped(params, inputs::agent_id).and_then(|id| self.read_host(kind, &id));
        let update_host = |kind: &str, decode: fn(&Value) -> Outcome<Value>| {
            scoped(params, decode).and_then(|input| self.update_host(kind, &input))
        };
        Some(match method {
            "agent:admin:get-host-settings" => host("host-settings"),
            "agent:admin:update-host-settings" => update_host("host-settings", inputs::update_agent_host_settings),
            "agent:admin:get-backup-models" => host("backup-models"),
            "agent:admin:update-backup-models" => update_host("backup-models", inputs::update_agent_backup_models),
            "agent:admin:get-new-chat" => host("new-chat"),
            "agent:admin:update-new-chat" => update_host("new-chat", inputs::update_agent_new_chat),
            "agent:admin:get-plan-card" => host("plan-card"),
            "agent:admin:update-plan-card" => update_host("plan-card", inputs::update_agent_plan_card),
            "agent:admin:get-builtin-memory" => host("builtin-memory"),
            "agent:admin:update-builtin-memory" => update_host("builtin-memory", inputs::update_agent_builtin_memory),
            "agent:admin:get-fast-mode" => host("fast-mode"),
            "agent:admin:update-fast-mode" => update_host("fast-mode", inputs::update_agent_fast_mode),
            "agent:admin:get-agent-defaults" => scoped_query(params).and_then(|()| self.defaults_overview()),
            "agent:admin:update-agent-defaults" => {
                scoped(params, inputs::update_agent_defaults).and_then(|input| self.update_defaults(&input))
            }
            "agent:admin:set-agent-default-choice" => {
                scoped(params, inputs::set_agent_default_choice).and_then(|input| self.set_default_choice(&input))
            }
            "agent:admin:list-browser-profiles" => scoped_query(params).and_then(|()| self.list_browser_profiles()),
            "agent:admin:create-browser-profile" => {
                scoped(params, browser::profile_name).and_then(|name| self.create_browser_profile(&name))
            }
            "agent:admin:edit-browser-profile" => {
                scoped(params, browser::update_profile).and_then(|input| self.update_browser_profile(&input))
            }
            "agent:admin:clear-browser-data" => {
                scoped(params, browser::clear_data).and_then(|input| self.clear_browser_data(&input))
            }
            "agent:admin:delete-browser-profile" => {
                scoped(params, browser::profile_id).and_then(|id| self.delete_browser_profile(&id))
            }
            "agent:admin:get-browser-profile" => {
                scoped(params, inputs::agent_id).and_then(|id| self.read_agent_browser_profile(&id))
            }
            "agent:admin:update-browser-profile" => scoped(params, browser::update_agent_profile)
                .and_then(|input| self.update_agent_browser_profile(&input)),
            "agent:admin:list-browser-proxies" => scoped_query(params).and_then(|()| self.list_browser_proxies()),
            "agent:admin:save-browser-proxy" => {
                scoped(params, browser::save_proxy).and_then(|input| self.save_browser_proxy(&input))
            }
            "agent:admin:delete-browser-proxy" => {
                scoped(params, browser::delete_proxy).and_then(|input| self.delete_browser_proxy(&input))
            }
            "agent:admin:set-browser-profile-proxy" => {
                scoped(params, browser::set_profile_proxy).and_then(|input| self.set_browser_profile_proxy(&input))
            }
            "agent:admin:list-browser-tab-profiles" => scoped_query(params).and_then(|()| self.browser_tab_profiles()),
            "agent:admin:get-browser-computer-sharing" => scoped_query(params).map(|()| Value::Null),
            "agent:admin:set-browser-computer-sharing" => scoped(params, inputs::browser_computer_sharing)
                .and_then(|_| Err(Failure::text(texts::AGENT_SETTINGS_UNSUPPORTED))),
            "agent:admin:list-skills" => scoped(params, inputs::agent_id).and_then(|id| self.list_agent_skills(&id)),
            "agent:admin:install-skill" => {
                scoped(params, catalog::install_skill).and_then(|input| self.install_agent_skill(input))
            }
            "agent:admin:uninstall-skill" => {
                scoped(params, catalog::uninstall_skill).and_then(|input| self.uninstall_agent_skill(input))
            }
            "agent:admin:set-skill-enabled" => {
                scoped(params, catalog::set_skill_enabled).and_then(|input| self.set_agent_skill_enabled(input))
            }
            "agent:admin:read-github-skills" => {
                scoped(params, catalog::github_link).and_then(|link| self.read_github_skills(&link))
            }
            "agent:admin:add-marketplace-agent" => {
                scoped(params, catalog::marketplace_installation).and_then(|input| self.add_marketplace_agent(&input))
            }
            "agent:admin:add-template-agent" => {
                scoped(params, catalog::template_installation).and_then(|input| self.add_template_agent(&input))
            }
            "agent:admin:preview-template" => {
                scoped(params, inputs::agent_id).and_then(|id| self.preview_agent_template(&id))
            }
            "agent:admin:publish-template" => {
                scoped(params, catalog::template_publication).and_then(|input| self.publish_agent_template(&input))
            }
            "agent:admin:unpublish-template" => {
                scoped(params, inputs::agent_id).and_then(|id| self.unpublish_agent_template(&id))
            }
            "agent:admin:get-settings" => scoped(params, inputs::agent_id).and_then(|id| self.read_admin(&id)),
            "agent:admin:update-settings" => {
                scoped(params, inputs::update_agent_admin_settings).and_then(|input| self.update_admin(&input, emit))
            }
            "agent:instructions:read" => scoped(params, inputs::agent_id).and_then(|id| self.read_instructions(&id)),
            "agent:instructions:save" => scoped(params, inputs::save_agent_instructions)
                .and_then(|(id, text, expected)| self.save_instructions(&id, &text, &expected)),
            "agent:instructions:reveal" => inputs::agent_id(params).and_then(|id| self.reveal_instructions(&id)),
            "replies:get-rule" => scoped_query(params).and_then(|()| self.reply_rule.get()),
            "replies:set-rule" => {
                scoped(params, inputs::reply_rule_settings).and_then(|rule| self.reply_rule.set(rule))
            }
            "replies:get-working-style" => scoped_query(params).and_then(|()| self.working_style.get()),
            "replies:set-working-style" => {
                scoped(params, inputs::working_style_settings).and_then(|style| self.working_style.set(style))
            }
            "replies:get-thread-opening" => scoped_query(params).and_then(|()| self.thread_opening.get()),
            "replies:set-thread-opening" => {
                scoped(params, inputs::thread_opening_settings).and_then(|opening| self.thread_opening.set(opening))
            }
            "replies:read-turn-steps" => scoped(params, inputs::turn_step_details).and_then(|(agent_id, turn_id)| {
                Ok(wait(self.services.agents().read_turn_step_details(&agent_id, &turn_id))?)
            }),
            _ => return None,
        })
    }

    /// One channel through the bridge: the work and its events on a blocking thread, then the result.
    pub async fn call(self: Arc<Self>, call: Call) -> Result<Value, RpcError> {
        let Call { method, params, events, .. } = call;
        let prefs = Arc::clone(&self);
        let outcome = tokio::task::spawn_blocking(move || {
            prefs.answer(&method, &params, &|event, payload| {
                wait(events.emit(event, payload));
            })
        })
        .await
        .map_err(|error| RpcError::internal(format!("The preference task failed: {error}")))?
        .ok_or_else(|| RpcError::new(code::METHOD_NOT_FOUND, "Unknown preference channel."))?;
        outcome.map_err(Failure::into_rpc)
    }
}

/// Registers `channels` for `prefs` (the group modules call it with their `requests`).
pub fn register(registry: &mut codebot_bridge::server::Registry, prefs: &Arc<Prefs>, channels: &[&str]) {
    for method in channels {
        let prefs = Arc::clone(prefs);
        registry.register(method, move |call: Call| Arc::clone(&prefs).call(call));
    }
}
