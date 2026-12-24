//! The ports of the runtime's browser router ([`codebot_runtime::tools::net::browser::router::BrowserRouter`]) on the
//! Rust host: the reads of the router's dependencies ([`HostBrowserTools`]) and the browser itself ([`AppBrowserPort`],
//! the app's [`codebot_app_services::AgentBrowser`], read at each call, so a browser installed later counts).
//!
//! Uploads check the files and pass their real paths to the browser (no staged copy, unlike `BrowserUploads`).
//! Not here yet: the person's own Chrome.
use super::env::ToolEnv;
use super::host_env::HostEnv;
use crate::host::AgentHost;
use async_trait::async_trait;
use codebot_app_services::{AgentBrowserCall, AgentCard, AgentCards, ServiceError, SiteMemories, StepParser};
use codebot_catalog::memory::{SITE_MEMORY_LIMIT, memory_sites_for_host};
use codebot_db::memory::AgentMemoryStore;
use codebot_runtime::thread_lifecycle::provider::memory_enabled;
use codebot_runtime::tools::ToolError;
use codebot_runtime::tools::net::BoxFuture;
use codebot_runtime::tools::net::browser::js::Js;
use codebot_runtime::tools::net::browser::router::{
    BrowserHostPort, BrowserToolsHost, CardVault, ChannelBrowser, DynamicToolHooks, KnownAgent, TurnDelivery,
};
use codebot_runtime::tools::net::browser::schema::{
    parse_browser_step, parse_browser_tool_call_json, repair_browser_tool_input_json,
};
use serde_json::{Value, json};
use std::sync::Arc;

/// `ATTACHMENT_LIMITS.fileBytes` and `.totalBytes`: the limits of a browser upload.
const UPLOAD_FILE_BYTES: u64 = 100 * 1024 * 1024;
const UPLOAD_TOTAL_BYTES: u64 = 250 * 1024 * 1024;

/// The reads of the router's dependencies, from the host's parts.
pub struct HostBrowserTools {
    host: Arc<AgentHost>,
}

impl HostBrowserTools {
    pub fn new(host: &Arc<AgentHost>) -> Self {
        Self { host: Arc::clone(host) }
    }

    fn env(&self) -> HostEnv {
        HostEnv::detached(&self.host)
    }
}

impl BrowserToolsHost for HostBrowserTools {
    fn browser_allowed(&self) -> bool {
        self.env().browser_allowed()
    }

    fn agent_for_thread(&self, thread_id: &str) -> Option<String> {
        self.env().agent_for_thread(thread_id).ok().flatten()
    }

    fn public_thread_id(&self, agent_id: &str, thread_id: &str) -> String {
        self.env().public_thread_id(agent_id, thread_id).unwrap_or_else(|_| thread_id.to_string())
    }

    fn known_agent(&self, agent_id: &str) -> Option<KnownAgent> {
        let agents = self.env().store_list().ok()?;
        let agent = agents.iter().find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id))?;
        Some(KnownAgent {
            name: agent.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
            workspace_path: agent.get("workspacePath").and_then(Value::as_str).unwrap_or_default().to_string(),
        })
    }

    fn is_execution_thread(&self, thread_id: &str) -> bool {
        self.env().is_execution_thread(thread_id).unwrap_or(false)
    }

    fn is_person_thread(&self, agent_id: &str, thread_id: &str) -> bool {
        self.env().is_person_thread(agent_id, thread_id).unwrap_or(false)
    }

    fn messaging_link_for_thread(&self, thread_id: &str) -> bool {
        self.env().link_for_thread(thread_id).ok().flatten().is_some()
    }

    fn channel_for_thread(&self, thread_id: &str) -> Option<String> {
        self.env().channel_for_thread(thread_id).ok().flatten()
    }

    fn channel_browser(&self, channel_id: &str) -> Option<ChannelBrowser> {
        let env = self.env();
        if !env.channel_exists(channel_id).unwrap_or(false) {
            return None;
        }
        let channel = env.channel_get(channel_id).ok()?;
        let browser = channel.get("browser").filter(|browser| !browser.is_null());
        Some(match browser.and_then(|browser| browser.get("kind")).and_then(Value::as_str) {
            None | Some("members") => ChannelBrowser::Members,
            Some("member") => match browser.and_then(|browser| browser.get("agentId")).and_then(Value::as_str) {
                Some(agent) => ChannelBrowser::Member(agent.to_string()),
                None => ChannelBrowser::None,
            },
            Some(_) => ChannelBrowser::None,
        })
    }

    fn channel_agent_name(&self, agent_id: &str) -> Option<String> {
        let agents = self.env().channel_agents().ok()?;
        agents
            .iter()
            .find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id))
            .and_then(|agent| agent.get("name").and_then(Value::as_str))
            .map(str::to_string)
    }

    fn remote_person(&self, member_id: &str) -> bool {
        self.env().remote_person(member_id).unwrap_or(false)
    }

    fn deliveries_by_turn(&self, agent_id: &str, turn_id: &str) -> Vec<TurnDelivery> {
        let contexts = self.env().find_deliveries_by_turn(agent_id, turn_id).unwrap_or_default();
        contexts
            .iter()
            .filter_map(|context| {
                let delivery = context.get("delivery")?;
                Some(TurnDelivery {
                    id: delivery.get("id")?.as_str()?.to_string(),
                    message_id: delivery.get("messageId").and_then(Value::as_str).unwrap_or_default().to_string(),
                    from_user: delivery.pointer("/sender/kind").and_then(Value::as_str) == Some("user"),
                })
            })
            .collect()
    }

    fn sender_member(&self, message_id: &str) -> Option<String> {
        let member = self.env().sender_member(message_id).ok().flatten()?;
        member.get("id").and_then(Value::as_str).map(str::to_string)
    }

    fn delivery_from_chrome(&self, delivery_id: &str) -> bool {
        self.env().delivery_from_chrome(delivery_id).unwrap_or(false)
    }

    fn has_vault_items(&self) -> bool {
        self.host.attention().vault().is_some()
    }

    fn reload_vault<'a>(&'a self) -> BoxFuture<'a, Result<(), ToolError>> {
        Box::pin(async move {
            if let Some(vault) = self.host.attention().vault() {
                vault.reload().await;
            }
            Ok(())
        })
    }
}

/// The failed result of a browser tool (`{ success: false, contentItems: [text] }`).
fn failure(text: &str) -> Value {
    json!({ "success": false, "contentItems": [{ "type": "inputText", "text": codebot_runtime::redaction::redact_text(text) }] })
}

struct VaultCardsOfCall(Arc<dyn CardVault>);

#[async_trait]
impl AgentCards for VaultCardsOfCall {
    fn card(&self, card_id: &str) -> Option<AgentCard> {
        let card = self.0.secret(card_id)?;
        let text = |key: &str| card[key].as_str().unwrap_or_default().to_string();
        let number = |key: &str| card[key].as_u64().and_then(|value| u32::try_from(value).ok()).unwrap_or_default();
        Some(AgentCard {
            number: text("number"),
            security_code: text("securityCode"),
            exp_month: number("expMonth"),
            exp_year: number("expYear"),
            name_on_card: text("nameOnCard"),
        })
    }

    fn approved(&self, card_id: &str, page: &str, frames: &[String]) -> bool {
        self.0.approved(card_id, page, frames)
    }

    async fn approve(&self, card_id: &str, page: &str, frames: &[String]) -> Result<bool, ServiceError> {
        self.0.approve(card_id, page, frames).await.map_err(|error| ServiceError::new(error.message()))
    }
}

pub(crate) fn site_memories(host: &AgentHost, agent_id: &str, hostname: &str) -> Vec<Value> {
    let agent = host.store().ok().and_then(|store| store.get(agent_id)).map(Value::Object);
    if !agent.is_some_and(|agent| memory_enabled(&agent)) {
        return Vec::new();
    }
    let sites = memory_sites_for_host(hostname);
    let found = host.with_db(|db| AgentMemoryStore::new(db).list_for_sites(agent_id, &sites, SITE_MEMORY_LIMIT));
    match found {
        Ok(Ok(memories)) => memories
            .into_iter()
            .filter_map(|memory| {
                let text = codebot_runtime::redaction::redact_secrets(&memory.text);
                Some(json!({ "id": memory.id, "site": memory.site?, "text": text }))
            })
            .collect(),
        _ => {
            tracing::warn!("Unable to read the memories of a website.");
            Vec::new()
        }
    }
}

/// The browser of the app (`BrowserHost`), through [`codebot_app_services::AppServices::browser`].
pub struct AppBrowserPort {
    host: Arc<AgentHost>,
}

impl AppBrowserPort {
    pub fn new(host: &Arc<AgentHost>) -> Self {
        Self { host: Arc::clone(host) }
    }

    fn site_memories(&self, params: &Value) -> Option<SiteMemories> {
        let agent_id = params.get("ownerAgentId").and_then(Value::as_str)?.to_string();
        let host = Arc::downgrade(&self.host);
        Some(Arc::new(move |hostname| host.upgrade().map(|host| site_memories(&host, &agent_id, hostname)).unwrap_or_default()))
    }

    /// The tool in the app's browser, with the arguments already repaired.
    async fn run_tool(&self, params: &Value, tool: String, arguments: Value, cards: Option<Arc<dyn CardVault>>) -> Result<Value, ToolError> {
        let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        // `parseBrowserToolCall` fails inside the operation: the TS host answers its error as a failed result.
        let parsed = match parse_browser_tool_call_json(&tool, &arguments) {
            Ok(parsed) => parsed,
            Err(message) => return Ok(failure(&message)),
        };
        let call = AgentBrowserCall {
            tool,
            args: parsed.get("args").cloned().unwrap_or(Value::Null),
            thread_id: text("threadId"),
            turn_id: text("turnId"),
            owner_agent_id: params.get("ownerAgentId").and_then(Value::as_str).map(str::to_string),
            parse_step: step_parser(),
            cards: cards.map(|cards| Arc::new(VaultCardsOfCall(cards)) as Arc<dyn AgentCards>),
            site_memories: self.site_memories(params),
        };
        let browser = self.host.services().browser();
        match browser.handle_dynamic_tool(call).await {
            Ok(result) => Ok(result),
            Err(error) => {
                if error.is_not_ready() {
                    tracing::warn!("A browser tool ran before the app's browser was installed.");
                }
                Err(ToolError::Failed(error.message))
            }
        }
    }
}

/// `parseBrowserStep` as JSON, for the `run_script` sandbox of the browser.
fn step_parser() -> StepParser {
    Arc::new(|value: &Value| parse_browser_step(&Js::from_json(value)).map(|step| step.to_json().unwrap_or(Value::Null)))
}

impl BrowserHostPort for AppBrowserPort {
    fn user_control_tab_for(&self, params: &Value) -> Option<String> {
        let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        let tool = text("tool");
        let arguments = repair_browser_tool_input_json(&tool, params.get("arguments").unwrap_or(&Value::Null));
        let owner = params.get("ownerAgentId").and_then(Value::as_str);
        self.host.services().browser().user_control_tab_for(&tool, &arguments, &text("threadId"), owner)
    }

    fn await_user_control_release<'a>(&'a self, tab_id: &'a str) -> BoxFuture<'a, Result<(), ToolError>> {
        Box::pin(async move {
            self.host.services().browser().await_user_control_release(tab_id).await;
            Ok(())
        })
    }

    fn handle_dynamic_tool<'a>(
        &'a self,
        params: &'a Value,
        hooks: DynamicToolHooks,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        Box::pin(async move {
            let tool = params.get("tool").and_then(Value::as_str).unwrap_or_default().to_string();
            let arguments = repair_browser_tool_input_json(&tool, params.get("arguments").unwrap_or(&Value::Null));
            self.run_tool(params, tool, arguments, hooks.card_vault).await
        })
    }

    fn end_control(&self, thread_id: &str, turn_id: &str) {
        self.host.services().browser().end_control(thread_id, turn_id);
    }

    fn upload_files<'a>(&'a self, agent_id: &'a str, params: &'a Value) -> BoxFuture<'a, Result<Value, ToolError>> {
        Box::pin(async move {
            let arguments = repair_browser_tool_input_json("upload_files", params.get("arguments").unwrap_or(&Value::Null));
            let paths: Vec<String> = arguments
                .get("paths")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            // `BrowserUploads`: any readable regular file of the agent; the browser gets the real paths.
            let host = Arc::clone(&self.host);
            let agent = agent_id.to_string();
            let opened = tokio::task::spawn_blocking(move || {
                let sources = super::attachments::open_sources_in(&host, &agent, &paths, true)?;
                let mut total = 0u64;
                let mut resolved = Vec::new();
                for source in &sources {
                    let size = source.file.metadata().map_err(|error| error.to_string())?.len();
                    if size > UPLOAD_FILE_BYTES {
                        return Err(format!("Each browser upload file must not exceed {UPLOAD_FILE_BYTES} bytes."));
                    }
                    total += size;
                    resolved.push(source.path.clone());
                }
                if total > UPLOAD_TOTAL_BYTES {
                    return Err(format!("Browser upload files must not exceed {UPLOAD_TOTAL_BYTES} bytes in total."));
                }
                Ok(resolved)
            })
            .await;
            let resolved = match opened {
                Ok(Ok(resolved)) => resolved,
                Ok(Err(message)) => return Ok(failure(&message)),
                Err(error) => return Ok(failure(&error.to_string())),
            };
            let mut arguments = arguments;
            arguments["paths"] = json!(resolved);
            self.run_tool(params, "upload_files".to_string(), arguments, None).await
        })
    }
}
