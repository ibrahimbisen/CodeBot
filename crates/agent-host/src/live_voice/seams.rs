use super::engine::LiveVoiceRelay;
use super::host_hooks::LiveVoiceSeams;
use crate::host::AgentHost;
use crate::profile::generation::{GENERATION_TIMEOUT, generate_text_observed};
use crate::providers::account_store::DEFAULT_ACCOUNT;
use crate::providers::client::{ClientFailure, ClientHandle, RuntimeClient, RuntimeEvent};
use crate::providers::person_accounts::account_block;
use crate::texts::text;
use async_trait::async_trait;
use codebot_runtime::agent_client::{Capabilities, ClientMembers};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

pub struct CodexSeams;

fn agent_value(host: &AgentHost, agent_id: &str) -> Option<Value> {
    host.store().ok()?.get(agent_id).map(Value::Object)
}

fn codex_failure(host: &AgentHost, message: String) -> String {
    if host.providers().sign_in_required("codex") { text("error.voice.live.signIn") } else { message }
}

struct IoClient(Arc<ClientHandle>);

#[async_trait]
impl RuntimeClient for IoClient {
    fn provider(&self) -> &str {
        self.0.client.provider()
    }
    fn capabilities(&self) -> Capabilities {
        self.0.client.capabilities()
    }
    fn running(&self) -> bool {
        self.0.client.running()
    }
    fn start(&self) -> Result<(), String> {
        self.0.start()
    }
    async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        self.0.client.request(method, params, timeout).await
    }
    fn notify(&self, method: &str, params: Option<Value>) {
        self.0.client.notify(method, params);
    }
    fn respond(&self, id: &Value, result: Value) {
        self.0.client.respond(id, result);
    }
    fn respond_error(&self, id: &Value, code: i64, message: &str, data: Option<Value>) {
        self.0.client.respond_error(id, code, message, data);
    }
    async fn stop(&self) {
        self.0.client.stop().await;
    }
    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        self.0.take_events()
    }
    fn members(&self) -> ClientMembers {
        self.0.client.members()
    }
}

#[async_trait]
impl LiveVoiceSeams for CodexSeams {
    async fn relay(&self, host: &Arc<AgentHost>, agent: &Value) -> Result<LiveVoiceRelay, String> {
        let providers = Arc::clone(host.providers());
        if let Err(error) = providers.ensure_provider("codex").await {
            return Err(codex_failure(host, error.message()));
        }
        let Some(model) = crate::tools::web_search::side_codex_model(host) else {
            return Err(text("error.provider.noModel"));
        };
        let account = providers.live_voice_account_id(Some(agent));
        let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
        if let Some(reason) = account_block(agent_id, "codex", account.as_deref()) {
            return Err(reason);
        }
        let client =
            providers.create_profile_client("codex", account.as_deref()).map_err(|error| codex_failure(host, error.message()))?;
        Ok(LiveVoiceRelay {
            client: Arc::new(IoClient(client)),
            model: model.get("id").and_then(Value::as_str).unwrap_or_default().to_owned(),
            effort: model.get("defaultReasoningEffort").cloned().unwrap_or(Value::Null),
        })
    }

    async fn summarize(&self, host: &Arc<AgentHost>, agent_id: &str, prompt: &str) -> Result<String, String> {
        let providers = Arc::clone(host.providers());
        let ready = || !host.is_stopping() && providers.profile_clients().has_spare();
        if !ready() {
            return Err("No generation slot.".to_owned());
        }
        providers.ensure_provider("codex").await.map_err(|error| error.message())?;
        if !ready() {
            return Err("No generation slot.".to_owned());
        }
        let Some(model) = crate::tools::web_search::side_codex_model(host) else {
            return Err("No Codex model.".to_owned());
        };
        let agent = agent_value(host, agent_id);
        let account = providers.live_voice_account_id(agent.as_ref());
        if let Some(reason) = account_block(agent_id, "codex", account.as_deref()) {
            return Err(reason);
        }
        let client = providers.create_profile_client("codex", account.as_deref()).map_err(|error| error.message())?;
        let run = providers.profile_clients().begin("codex");
        let model_id = model.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
        let observe = crate::usage_collect::side_session_usage_observer(host, "voice-summary", agent_id, "codex", &model_id);
        generate_text_observed(&client, &model, prompt, &|| run.cancelled(), GENERATION_TIMEOUT, &observe)
            .await
            .map_err(|failure| failure.message().to_owned())
    }

    fn other_accounts(&self, host: &Arc<AgentHost>, agent_id: &str) -> bool {
        let providers = host.providers();
        let agent = agent_value(host, agent_id);
        let in_use = providers.live_voice_account_id(agent.as_ref()).unwrap_or_else(|| DEFAULT_ACCOUNT.to_owned());
        providers.other_codex_accounts(&in_use)
    }
}

pub fn install(host: &Arc<AgentHost>) {
    if let Some(service) = super::service(host) {
        service.set_seams(Arc::new(CodexSeams));
    }
}
