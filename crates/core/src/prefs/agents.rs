//! The agent service as these channels use it (the `Pick` of `AgentService` in agent-host-settings.ts,
//! agent-admin-settings.ts, agent-defaults-settings.ts and agent-instructions-files.ts): the shared service of
//! `codebot_app_services`, read at each call. The channel work runs on a blocking thread, so the calls wait there.
use std::future::Future;

use codebot_app_services::{AppServices, ServiceError};
use serde_json::Value;

use super::fail::{Failure, Outcome};
use super::texts;

/// Waits for `future`: on a thread of a multi-thread runtime (a worker too), on a blocking thread of a current-thread
/// runtime, or on a runtime of its own outside one.
pub fn wait<F: Future>(future: F) -> F::Output {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| handle.block_on(future))
        }
        Ok(handle) => handle.block_on(future),
        Err(_) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime for the agent service call")
            .block_on(future),
    }
}

impl From<ServiceError> for Failure {
    fn from(error: ServiceError) -> Self {
        Self { message: error.message, reference: error.reference, invalid: false }
    }
}

/// `listAgents()`.
pub fn list_agents(services: &AppServices) -> Outcome<Vec<Value>> {
    Ok(wait(services.agents().list_agents())?)
}

/// `updateAgent(update)`: the updated `AgentSummary`.
pub fn update_agent(services: &AppServices, update: Value) -> Outcome<Value> {
    Ok(wait(services.agents().update_agent(update, None, false))?)
}

/// The id of an `AgentSummary`.
pub fn agent_id(agent: &Value) -> Option<&str> {
    agent.get("id").and_then(Value::as_str)
}

/// `listAgents().find((candidate) => candidate.id === agentId)`.
pub fn find_agent(agents: Vec<Value>, wanted: &str) -> Option<Value> {
    agents.into_iter().find(|agent| agent_id(agent) == Some(wanted))
}

/// `requireAgent(agentId)` of the settings services: `AgentNotFoundError` ("Agent not found.").
pub fn require_agent(services: &AppServices, wanted: &str) -> Outcome<Value> {
    find_agent(list_agents(services)?, wanted).ok_or_else(|| Failure::text(texts::AGENT_NOT_FOUND))
}

/// The ids of every agent (`knownAgentIds()`: `store.list().map((agent) => agent.id)`).
pub fn agent_ids(services: &AppServices) -> Outcome<Vec<String>> {
    Ok(list_agents(services)?.iter().filter_map(agent_id).map(str::to_owned).collect())
}

/// `agent[field] ?? fallback` for a field that holds a boolean.
pub fn flag_or(agent: &Value, field: &str, fallback: bool) -> bool {
    match agent.get(field) {
        None | Some(Value::Null) => fallback,
        Some(value) => value.as_bool().unwrap_or(fallback),
    }
}

/// `agent[field] ?? null`.
pub fn field_or_null(agent: &Value, field: &str) -> Value {
    agent.get(field).cloned().unwrap_or(Value::Null)
}

/// A test agent service: agents in memory, changes merged into them, calls recorded.
#[cfg(test)]
pub mod memory {
    use super::*;
    use codebot_app_services::AgentService;
    use serde_json::json;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

    #[derive(Default)]
    pub struct MemoryAgents {
        pub agents: Mutex<Vec<Value>>,
        pub calls: Arc<Mutex<Vec<Value>>>,
        /// Agent ids whose `updateAgent` fails with this error.
        pub refuse: Mutex<Vec<(String, ServiceError)>>,
    }

    impl MemoryAgents {
        pub fn with(agents: Vec<Value>) -> Arc<Self> {
            Arc::new(Self { agents: Mutex::new(agents), ..Self::default() })
        }

        pub fn calls(&self) -> Vec<Value> {
            self.calls.lock().unwrap().clone()
        }

        fn record(&self, call: Value) {
            self.calls.lock().unwrap().push(call);
        }

        fn update(&self, update: &Value) -> Result<Value, ServiceError> {
            self.record(json!({ "updateAgent": update }));
            let wanted = update["agentId"].as_str().unwrap_or_default();
            if let Some((_, error)) = self.refuse.lock().unwrap().iter().find(|(id, _)| id == wanted) {
                return Err(error.clone());
            }
            let mut agents = self.agents.lock().unwrap();
            let agent = agents
                .iter_mut()
                .find(|agent| agent_id(agent) == Some(wanted))
                .ok_or_else(|| ServiceError::new(texts::AGENT_NOT_FOUND))?;
            for (key, value) in update.as_object().into_iter().flatten() {
                if key != "agentId" {
                    agent[key] = value.clone();
                }
            }
            Ok(agent.clone())
        }
    }

    impl AgentService for MemoryAgents {
        fn list_agents<'life0, 'async_trait>(&'life0 self) -> Boxed<'async_trait, Result<Vec<Value>, ServiceError>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let agents = self.agents.lock().unwrap().clone();
            Box::pin(async move { Ok(agents) })
        }

        fn update_agent<'life0, 'life1, 'async_trait>(
            &'life0 self,
            input: Value,
            _initiating_agent_id: Option<&'life1 str>,
            _queue_while_busy: bool,
        ) -> Boxed<'async_trait, Result<Value, ServiceError>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            let result = self.update(&input);
            Box::pin(async move { result })
        }

        fn agent_defaults_changed<'life0, 'async_trait>(
            &'life0 self,
            previous: Value,
        ) -> Boxed<'async_trait, Result<(), ServiceError>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            self.record(json!({ "agentDefaultsChanged": previous }));
            Box::pin(async { Ok(()) })
        }

        fn notify_agents_changed<'life0, 'async_trait>(&'life0 self) -> Boxed<'async_trait, ()>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            self.record(json!("notifyAgentsChanged"));
            Box::pin(async {})
        }

        fn read_turn_step_details<'life0, 'life1, 'life2, 'async_trait>(
            &'life0 self,
            agent_id: &'life1 str,
            turn_id: &'life2 str,
        ) -> Boxed<'async_trait, Result<Value, ServiceError>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            Self: 'async_trait,
        {
            self.record(json!({ "readTurnStepDetails": [agent_id, turn_id] }));
            let details =
                json!({ "turnId": turn_id, "steps": [{ "stepId": "s1", "input": format!("{agent_id}:{turn_id}") }] });
            Box::pin(async move { Ok(details) })
        }

        fn notify_browser_profiles_changed<'life0, 'async_trait>(&'life0 self) -> Boxed<'async_trait, ()>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            self.record(json!("notifyBrowserProfilesChanged"));
            Box::pin(async {})
        }

        fn instructions_saving(&self, agent_id: &str, text: &str) -> Box<dyn FnOnce(bool) + Send> {
            self.record(json!({ "instructionsSaving": [agent_id, text] }));
            let calls = Arc::clone(&self.calls);
            Box::new(move |written| calls.lock().unwrap().push(json!({ "instructionsSaved": written })))
        }
    }

    /// The joined servers of a parity case (`recordingServers` of prefs-parity.test.ts, from the case's `remote`): the
    /// capabilities and browser computer sharing of each server and the answer or refusal of each route; requests and
    /// sharing changes join the agent calls.
    pub struct MemoryServers {
        pub remote: Value,
        pub calls: Arc<Mutex<Vec<Value>>>,
    }

    impl MemoryServers {
        fn server(&self, server_id: &str) -> Option<&Value> {
            self.remote["servers"].as_array()?.iter().find(|server| server["id"] == server_id)
        }
    }

    #[async_trait::async_trait]
    impl codebot_app_services::RemoteServers for MemoryServers {
        async fn list(&self) -> Vec<Value> {
            let servers = self.remote["servers"].as_array().cloned().unwrap_or_default();
            servers
                .iter()
                .map(|server| {
                    let compatibility = match &server["capabilities"] {
                        Value::Null => Value::Null,
                        capabilities => json!({ "capabilities": capabilities }),
                    };
                    json!({ "id": server["id"], "compatibility": compatibility })
                })
                .collect()
        }

        async fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
            self.server(server_id)
                .and_then(|server| server["capabilities"].as_array())
                .is_some_and(|capabilities| capabilities.iter().any(|known| known == capability))
        }

        async fn request(
            &self,
            server_id: &str,
            path: &str,
            init: codebot_app_services::RemoteRequestInit,
        ) -> Result<Value, ServiceError> {
            let mut sent = serde_json::Map::new();
            if let Some(method) = init.method {
                sent.insert("method".into(), json!(method));
            }
            if let Some(body) = init.body {
                sent.insert("body".into(), body);
            }
            if let Some(timeout) = init.timeout_ms {
                sent.insert("timeoutMs".into(), json!(timeout));
            }
            // A `GET` has no init (`init ?? null` of the recorder).
            let sent = if sent.is_empty() { Value::Null } else { Value::Object(sent) };
            self.calls.lock().unwrap().push(json!({ "request": [server_id, path, sent] }));
            if let Some(refusal) = self.remote["failures"].get(path) {
                let message = refusal["message"].as_str().unwrap_or_default();
                // `errorReference(RemoteRequestError)`: the host's reference, else `http/<status>/<code>`.
                let reference = refusal["reference"].as_str().map(str::to_owned).or_else(|| {
                    refusal["code"].as_str().map(|code| format!("http/{}/{code}", refusal["status"]))
                });
                return Err(match reference {
                    Some(reference) => ServiceError::with_reference(message, reference),
                    None => ServiceError::new(message),
                });
            }
            // A route without an answer gives `undefined`, which no decoder accepts (as `null`).
            Ok(self.remote["answers"].get(path).cloned().unwrap_or(Value::Null))
        }

        async fn set_picture(
            &self,
            server_id: &str,
            route: &str,
            params: &[(&str, &str)],
            image: Option<(String, Vec<u8>)>,
        ) -> Result<Value, ServiceError> {
            let mime = image.map(|(mime, _)| mime);
            self.calls.lock().unwrap().push(json!({ "setPicture": [server_id, route, params, mime] }));
            Ok(self.remote["answers"].get(route).cloned().unwrap_or(Value::Null))
        }

        async fn browser_computer_sharing(&self, server_id: &str) -> Option<Value> {
            let sharing = self.server(server_id)?.get("sharing")?.as_bool()?;
            Some(json!({ "sharing": sharing }))
        }

        async fn set_browser_computer_sharing(&self, server_id: &str, sharing: bool) -> Result<(), ServiceError> {
            self.calls.lock().unwrap().push(json!({ "setBrowserComputerSharing": [server_id, sharing] }));
            Ok(())
        }

        async fn read_agent_conversation_page(
            &self,
            agent_id: &str,
            anchor: Value,
            limit: u32,
            server_id: &str,
        ) -> Result<Value, ServiceError> {
            let call = json!({ "readAgentConversationPage": [agent_id, anchor, limit, server_id] });
            self.calls.lock().unwrap().push(call);
            Ok(self.remote["page"].clone())
        }

        async fn refresh_runtime_snapshots(&self) {
            self.calls.lock().unwrap().push(json!({ "refreshRuntimeSnapshots": [] }));
        }

        async fn notification_levels(&self, server_id: &str) -> Result<Value, ServiceError> {
            self.calls.lock().unwrap().push(json!({ "notificationLevels": [server_id] }));
            Ok(self.remote["levels"].clone())
        }

        async fn set_agent_notification_level(
            &self,
            server_id: &str,
            agent_id: &str,
            level: Option<&str>,
        ) -> Result<Value, ServiceError> {
            let input = json!({ "agentId": agent_id, "level": level });
            self.calls.lock().unwrap().push(json!({ "setAgentNotificationLevel": [server_id, input] }));
            Ok(self.remote["levels"].clone())
        }
    }

    /// The skills of the parity cases (`recordingSkills` of prefs-parity.test.ts): each call joins the agent calls.
    pub struct MemorySkills {
        pub calls: Arc<Mutex<Vec<Value>>>,
    }

    impl MemorySkills {
        fn record(&self, call: Value) {
            self.calls.lock().unwrap().push(call);
        }
    }

    fn installed(input: &Value) -> Value {
        json!({ "skillId": input["skillId"], "enabled": input.get("enabled").cloned().unwrap_or(json!(true)) })
    }

    #[async_trait::async_trait]
    impl codebot_app_services::SkillService for MemorySkills {
        async fn list_installed(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
            self.record(json!({ "listInstalled": agent_id }));
            Ok(vec![json!({ "skillId": "s1", "enabled": true })])
        }

        async fn install(&self, input: Value) -> Result<Value, ServiceError> {
            self.record(json!({ "install": input }));
            if input["skillId"] == "refused" {
                return Err(ServiceError::new("This skill was changed here."));
            }
            Ok(installed(&input))
        }

        async fn uninstall_input(&self, input: Value) -> Result<(), ServiceError> {
            self.record(json!({ "uninstall": input }));
            Ok(())
        }

        async fn set_enabled(&self, input: Value) -> Result<Value, ServiceError> {
            self.record(json!({ "setEnabled": input }));
            Ok(installed(&input))
        }

        async fn read_github(&self, link: &str) -> Result<Value, ServiceError> {
            self.record(json!({ "readGithub": link }));
            Ok(json!({ "link": link, "skills": [] }))
        }
    }
}
